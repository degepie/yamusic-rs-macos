//! Загрузка треков: скачивание, префетч следующего и запуск загруженного.

use std::thread;
use std::time::Instant;

use crate::api::{Api, Res, StreamUrl, Track};
use crate::audio::decode::Decoded;
use crate::audio::stream::Buf;
use crate::config::log;
use crate::player::{Audio, Cmd, Msg, PrefetchKey};

use super::output::RELEASE_IDLE;
use super::Engine;

pub(super) fn load_track(api: &Api, t: &Track, quality: u8) -> Res<Audio> {
    let link = api.stream_url(&t.id, quality)?;
    if !link.expects_flac() {
        return open_track(api, t, link);
    }
    open_track(api, t, link).or_else(|e| {
        log(format!("трек {}: FLAC не открылся ({e}), играет mp3", t.id));
        open_track(api, t, api.mp3_url(&t.id, quality)?)
    })
}

fn open_track(api: &Api, t: &Track, link: StreamUrl) -> Res<Audio> {
    let expect_flac = link.expects_flac();
    let (first, format) = (api.open_from(&link.url, 0)?, link.format.clone());
    let (again, id) = (api.clone(), t.id.clone());
    let buf = Buf::download(first, move |from| again.open_from(&again.stream_again(&id, &link)?, from))?;
    let dec = Decoded::open_buf(buf.reader(), expect_flac).map_err(|e| format!("не удалось декодировать: {e}"))?;
    Ok((buf, dec, format))
}

impl Engine {
    pub(super) fn start_current(&mut self) {
        self.gen += 1;
        self.loaded = false;
        self.load_failed = false;
        self.wave.listen = None;
        self.current_buf = None;
        let Some(t) = self.q.current.clone() else { return };
        self.wave.begin_listen(&self.q.source, &self.uid, &t, false, false);
        self.feedback("trackStarted", Some(&t), None);
        {
            let mut s = self.sh();
            s.track_generation = self.gen;
            s.disliked = self.dislikes.lock().unwrap().contains(&t.id);
            s.track = Some(t.clone());
            s.position = 0.0;
            s.duration = t.duration_ms as f32 / 1000.0;
            s.loading = true;
        }
        if self.prefetch.as_ref().is_some_and(|(key, _)| key.matches(&t.id)) {
            let (_, b) = self.prefetch.take().unwrap();
            if let Some(rx) = self.receiver.as_mut() {
                rx.file_from("заранее");
            }
            self.play_loaded(b);
            return;
        }
        if let Some(rx) = self.receiver.as_mut() {
            rx.file_from("с загрузкой");
        }
        if self.prefetching.as_ref().is_some_and(|key| key.matches(&t.id)) {
            return;
        }
        self.prefetching = None;
        self.prefetch = None;
        self.start_download();
    }

    pub(super) fn start_download(&mut self) {
        let (Some(api), Some(t)) = (self.api.clone(), self.q.current.clone()) else { return };
        let gen = self.gen;
        let tx = self.tx.clone();
        let quality = crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed);
        thread::spawn(move || {
            let res = load_track(&api, &t, quality);
            let _ = tx.send(Msg::Audio { gen, res });
        });
    }

    /// Пора готовить следующий трек: за 45 секунд до конца, а у активного приёмника — сразу, чтобы
    /// «дальше» с телефона включалось без ожидания.
    pub(super) fn prefetch_due(&self) -> bool {
        let eager = self.receiver_wanted() && self.receiver_active();
        eager || {
            let s = self.shared.lock().unwrap();
            s.duration > 0.0 && s.duration - s.position <= 45.0
        }
    }

    pub(super) fn prefetch_next(&mut self) {
        if self.remote.is_some() {
            return;
        }
        let near_end = self.prefetch_due();
        if !near_end {
            return;
        }
        let Some(next) = self.q.queue.front().cloned() else { return };
        let have = self.prefetch.as_ref().is_some_and(|(key, _)| key.matches(&next.id));
        if have || self.prefetching.as_ref().is_some_and(|key| key.matches(&next.id)) {
            return;
        }
        let Some(api) = self.api.clone() else { return };
        let key = PrefetchKey::current(&next.id);
        self.prefetch_request = self.prefetch_request.wrapping_add(1);
        let request = self.prefetch_request;
        self.prefetching = Some(key.clone());
        let tx = self.tx.clone();
        thread::spawn(move || {
            let res = load_track(&api, &next, key.quality);
            let _ = tx.send(Msg::Prefetch { request, key, res });
        });
    }

    pub(super) fn play_loaded(&mut self, (buf, src, format): Audio) {
        let Some(t) = self.q.current.clone() else { return };
        let paused = self.paused;
        // На паузе карту зря не занимаем и остановленную не будим: это сделает Play, с запомненного места.
        let later = (RELEASE_IDLE || self.parked.is_some()) && paused && self.audio.is_none();
        if !later && !self.ensure_audio() {
            self.error("Не найдено аудиоустройство");
            self.load_failed = true;
            self.sh().loading = false;
            return;
        }
        let fade_in = std::mem::take(&mut self.fade_in);
        let src = self.source(src, fade_in);
        let resume = self.resume_at.take().filter(|(id, pos)| *id == t.id && *pos > 1.0).map(|(_, pos)| pos).or_else(|| self.progress_of(&t));
        if let Some(sink) = self.track_sink() {
            sink.append(src);
            // С места: играть начнёт перемотка, иначе слышно начало трека.
            if paused || resume.is_some() {
                sink.pause()
            } else {
                sink.play()
            }
        }
        self.current_buf = Some(buf);
        match self.remote.as_mut() {
            Some(ctl) => ctl.format = format,
            None => self.sh().format = format,
        }
        self.loaded = true;
        self.held_pos = later.then_some(0.0);
        self.sh().loading = false;
        self.startup(if paused { "трек готов (пауза)" } else { "трек играет" });
        if !paused {
            self.born = None;
        }
        if let Some(l) = self.wave.listen.as_mut().filter(|_| !paused) {
            l.go();
        }
        self.wave.remember_wave(&self.q.source, &self.uid, &t, &self.bg);
        self.progress_at = Instant::now();
        if let Some(pos) = resume {
            self.cmd(Cmd::Seek(pos));
        }
        if !paused && self.seek_wait.is_none() {
            self.receiver_sounding(resume.is_some());
        }
        self.publish_soon();
        self.prefetch_next();
    }

    /// Текущий трек ещё загрузится сам. После неудачи (`load_failed`) его поднимет только Play.
    pub(super) fn awaits_load(&self) -> bool {
        !self.loaded && self.q.current.is_some() && !self.load_failed
    }

    /// Звука нет и сам он не появится: пауза или трек, который не загрузился. Своё `paused` неудача
    /// не меняет, чтобы «Дальше», «Назад» и дизлайк после неё играли или молчали, как было выбрано.
    pub(super) fn standing(&self) -> bool {
        self.paused || (self.load_failed && self.q.current.is_some())
    }

    pub(super) fn on_load_error(&mut self, e: String) {
        // Играет другое устройство: локальную очередь и его трек на экране не трогаем, загрузит Play после пульта.
        if self.remote.is_some() {
            log(format!("трек не загрузился: {e}"));
            self.wave.listen = None;
            self.load_failed = true;
            return;
        }
        self.errors_in_row += 1;
        let name = self.q.current.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        self.error(format!("«{name}» не загрузился: {e}"));
        self.wave.listen = None;
        if self.errors_in_row < 5 {
            self.q.current = None;
            self.stop_audio();
            self.play_from_queue();
        } else {
            self.sh().loading = false;
            self.load_failed = true;
            self.publish_soon();
            self.release_idle();
        }
    }
}
