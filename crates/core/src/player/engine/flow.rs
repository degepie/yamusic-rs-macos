//! Очередь и волна: переходы между треками, подгрузка волны, позиция в Ynison и продолжение.

use std::time::{Duration, Instant};

use crate::api::Batch;
use crate::config::log;
use crate::player::wave_session::Resume;
use crate::player::{After, Cmd, Msg, Reaction, Source, Status};

use super::{Engine, End};
use super::output::NO_OUTPUT;

impl Engine {
    pub(super) fn start_wave(&mut self, src: Source, fetch: bool) {
        self.end_current(Some("skip"), true, "other_track");
        self.clear_queue();
        self.q.list = None;
        // Незагрузившийся трек больше не нужен: Resume после команды не должен брать его снова, а порция
        // волны должна начать играть, даже если придёт не с первой попытки.
        if std::mem::take(&mut self.load_failed) {
            self.q.current = None;
            let mut s = self.sh();
            s.track = None;
            s.loading = true;
        }
        self.set_source(src);
        self.feedback("radioStarted", None, None);
        if fetch {
            self.fetch_batch_with(true);
        }
    }

    pub(super) fn fetch_batch(&mut self) {
        self.fetch_batch_with(false);
    }

    pub(super) fn fetch_batch_with(&mut self, replace: bool) {
        if self.wave.fetching || self.q.list.is_some() || self.remote.is_some() {
            return;
        }
        let Some(station) = self.q.source.station().map(String::from) else { return };
        let Some(api) = self.api.clone() else { return };
        self.wave.fetching = true;
        self.wave.retry_at = None;
        let (session, queue, feedbacks) =
            self.wave.next_batch_request(&station, &self.uid, replace, &self.q.history, self.q.current.as_ref());
        let tx = self.tx.clone();
        let gen = self.wave.batch_gen;
        let _ = self.bg.send(Box::new(move || {
            let res = api.wave_session(&station, session, &queue, &feedbacks);
            let _ = tx.send(Msg::Batch { res, replace, gen });
        }));
    }

    pub(super) fn on_batch(&mut self, b: Batch, replace: bool) {
        self.wave.batch_id = b.batch_id;
        self.wave.clone_pending = false;
        self.wave.restore_last = None;
        if !b.session.is_empty() {
            let changed = b.session != self.wave.session;
            self.wave.session = b.session;
            if std::mem::take(&mut self.wave.radio_started_pending) {
                self.feedback("radioStarted", None, None);
            }
            if changed {
                self.wave.save_wave(&self.q.source, &self.uid, self.q.current.as_ref(), &self.bg);
            }
        }
        self.merge_reactions(b.liked, Reaction::Like);
        if replace {
            self.prefetch = None;
        }
        self.q.merge_batch_tracks(&b.tracks, replace);
        if replace {
            self.advance(End::Restart);
        } else if self.q.current.is_none() {
            self.play_from_queue();
        } else if self.loaded {
            self.prefetch_next();
        }
    }

    pub(super) fn advance(&mut self, end: End) {
        if self.loaded {
            self.errors_in_row = 0;
        }
        let (kind, reason) = match end {
            End::Finished => ("trackFinished", "finish"),
            End::Skip => ("skip", "skip"),
            End::Dislike => ("dislike", "dislike"),
            End::Restart => ("skip", "other_track"),
        };
        self.end_current(Some(kind), true, reason);
        self.q.push_current_to_history();
        self.stop_audio();
        self.play_from_queue();
        if matches!(end, End::Skip | End::Dislike) {
            self.refresh_wave();
        }
    }

    pub(super) fn refresh_wave(&mut self) {
        if !self.q.is_wave() || self.wave.session.is_empty() {
            return;
        }
        self.q.retain_wave_refresh();
        if let Some((key, _)) = &self.prefetch {
            if !self.q.queue.iter().any(|t| key.matches(&t.id)) {
                self.prefetch = None;
            }
        }
        self.fetch_batch();
    }

    pub(super) fn set_allow_explicit(&mut self, allow: bool) {
        crate::api::ALLOW_EXPLICIT.store(allow, std::sync::atomic::Ordering::Relaxed);
        let wave = self.q.is_wave();
        let skip_current = !allow && self.q.current.as_ref().is_some_and(|t| t.explicit);
        self.q.apply_explicit_filter(allow, wave, skip_current);
        self.prefetch = None;
        if skip_current {
            self.end_current(Some("skip"), true, "skip");
            self.q.push_current_to_history();
            self.stop_audio();
        }
        if wave {
            self.wave.flush_feedback(self.api.clone(), &self.bg);
            self.wave.session.clear();
            self.wave.fetching = false;
            self.wave.batch_gen += 1;
        }
        if skip_current {
            self.play_from_queue();
        }
        if wave {
            self.fetch_batch();
        }
    }

    pub(super) fn resume(&mut self) {
        self.startup(if self.loaded { "Play, трек готов" } else { "Play, трек ещё грузится" });
        if self.loaded {
            self.born = None;
        }
        self.paused = false;
        self.publish_soon();
        if self.load_failed && self.q.current.is_some() {
            self.errors_in_row = 0;
            self.start_current();
            return;
        }
        if let Some(pos) = self.held_pos.filter(|_| self.loaded && self.audio.is_none()) {
            if !self.restore_at(self.restore_from(pos)) {
                self.paused = true;
                self.error(NO_OUTPUT);
                return;
            }
        }
        let loaded = self.loaded;
        if let Some(l) = self.wave.listen.as_mut().filter(|_| loaded) {
            l.go();
        }
        if self.q.current.is_none() {
            if self.q.list.is_some() {
                self.play_from_queue();
                return;
            }
            // Ответа Ynison ещё нет: трек, на котором остановились, включится, когда он придёт.
            if self.sh().status == Status::Ready && !self.resume_pending {
                self.fetch_batch();
            }
        }
        if let Some(sink) = self.sink().filter(|_| self.seek_wait.is_none()) {
            sink.play();
        }
    }

    pub(super) fn play_from_queue(&mut self) {
        let (next, wave_after) = self.q.pop_next();
        if let Some(src) = wave_after {
            self.wave.flush_feedback(self.api.clone(), &self.bg);
            self.set_source(src);
            self.wave.session.clear();
            self.feedback("radioStarted", None, None);
        }
        match next {
            Some(t) => {
                self.q.current = Some(t);
                self.start_current();
            }
            None => {
                self.q.current = None;
                self.current_buf = None;
                if self.q.list.is_some() {
                    self.paused = true;
                }
                self.release_idle();
                self.gen += 1;
                let mut s = self.sh();
                s.track = None;
                s.loading = self.q.is_wave();
            }
        }
        if self.q.queue.is_empty() {
            self.fetch_batch();
        }
    }

    /// В начало трека; если выход отпущен на паузе — в начало откроется при Play.
    fn rewind(&mut self) {
        // Как обычная перемотка: она же отменяет ожидание докачки, иначе трек потом прыгнет на старое место.
        self.cmd(Cmd::Seek(0.0));
    }

    pub(super) fn prev(&mut self) {
        if self.loaded && self.pos() > 4.0 {
            self.rewind();
            return;
        }
        if let Some(p) = self.q.pop_prev() {
            self.end_current(Some("skip"), false, "back_skip");
            self.stop_audio();
            self.q.current = Some(p);
            self.start_current();
        } else if self.loaded {
            self.rewind();
        }
    }

    pub(super) fn publish_soon(&mut self) {
        self.publish_in(Duration::ZERO);
    }

    /// Перемотка: частые изменения (ползунок) склеиваются в один отчёт.
    pub(super) fn publish_seek(&mut self) {
        self.publish_in(Duration::from_millis(250));
    }

    /// Активный приёмник сообщает сразу: телефон рисует подтверждение по нашему отчёту. Иначе —
    /// через секунду после последнего изменения, чтобы не писать на каждый шаг.
    fn publish_in(&mut self, fast: Duration) {
        let due = if self.receiver_wanted() && self.receiver_active() {
            let at = Instant::now() + fast;
            self.ynison_due.map_or(at, |old| old.min(at))
        } else {
            Instant::now() + Duration::from_secs(1)
        };
        self.ynison_due = Some(due);
    }

    pub(super) fn publish(&mut self) {
        self.ynison_due = None;
        self.ynison_at = Instant::now();
        // Играет другое устройство: общее состояние не затираем.
        if self.remote.is_some() {
            return;
        }
        // Приёмник держит соединение под нашим id: пишем в него, второго не открываем.
        if self.receiver_wanted() {
            self.receiver_report(true);
            return;
        }
        let (Some(api), Some(now)) = (self.api.clone(), self.ynison_now()) else { return };
        let _ = self.bg.send(Box::new(move || {
            if let Err(e) = crate::api::ynison::publish(api.token(), &crate::api::ynison::device_id(), &now) {
                log(format!("ynison: {e}"));
            }
        }));
    }

    pub(super) fn ynison_now(&self) -> Option<crate::api::ynison::Now> {
        self.q.current.as_ref()?;
        self.wave.ynison_now(&self.q, &self.uid, self.local_position())
    }

    pub(super) fn apply_resume(&mut self, r: Resume) {
        let Some(track) = r.tracks.get(r.index).cloned() else { return };
        self.resume_at = Some((track.id.clone(), r.position));
        if r.source.station().is_some() {
            if r.source != self.q.source {
                self.set_source(r.source);
                self.feedback("radioStarted", None, None);
            }
            self.q.queue.push_back(track);
            self.play_from_queue();
            // Хвост волны от телефона — первым; свою порцию дозаказываем после него.
            self.q.queue.extend(r.tracks.into_iter().skip(r.index + 1));
            self.fetch_batch();
        } else {
            self.cmd(Cmd::PlayList { source: r.source, tracks: r.tracks, start: r.index, after: After::Loop });
        }
        self.sh().resumed = true;
    }
}
