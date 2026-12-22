//! Пульт: список устройств и управление чужим плеером. Постоянного соединения нет: оно открыто,
//! пока открыт список или мы управляем устройством. В режиме пульта звук не открывается,
//! `/plays`, фидбек волны, прогресс и свои публикации не уходят, а команды идут устройству.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::ynison::{self, Playable, RemoteState};
use crate::api::{parse_track, Track};
use crate::config::log;
use crate::player::remote::{self, Event};
use crate::player::wave_session::{entity_of, resume_from};
use crate::player::{Cmd, Likes, Msg, RemoteDevice, RemoteLink, Shared, Source};

use super::{Engine, UPCOMING};

/// Сколько ждать, пока устройство станет активным после передачи ему очереди.
const TAKE_OVER_WAIT: Duration = Duration::from_secs(15);

/// Как у локального «назад»: дальше этой секунды трек сперва перематывается в начало.
const REWIND_AFTER_MS: u64 = 4000;

/// Последнее состояние с сервера и когда оно пришло.
pub(super) struct Snap {
    pub st: RemoteState,
    pub at: Instant,
}

/// Устройство, которым управляем.
pub(super) struct Control {
    id: String,
    title: String,
    /// Оно уже было активным: дальше пропажа или чужое включение — повод выйти.
    seen_active: bool,
    /// К этому сроку устройство должно стать активным.
    until: Option<Instant>,
    tracks: HashMap<String, Track>,
    /// Запрошенные у API: повторно не просим.
    asked: HashSet<String>,
    /// Поколение `tracks`: после ответа API очередь в Shared собирается заново.
    meta: u64,
    /// Какой трек показан и пришли ли для него метаданные.
    shown: Option<(String, bool)>,
    upcoming_meta: u64,
    /// Формат локального трека: Shared вернёт его при выходе.
    format: String,
}

/// Трек, пока API не ответил: название берём из очереди устройства.
fn placeholder(item: &ynison::Item) -> Track {
    parse_track(&json!({ "id": item.id, "title": item.title })).unwrap_or_else(|| parse_track(&json!({ "id": "0", "title": "" })).unwrap())
}

impl Control {
    #[cfg(test)]
    pub(super) fn title(&self) -> &str {
        &self.title
    }

    /// Срок ожидания передачи вышел.
    #[cfg(test)]
    pub(super) fn expire(&mut self) {
        self.until = Some(Instant::now());
    }

    /// Показать состояние устройства в Shared. Пока оно не стало активным, Shared остаётся как был.
    pub(super) fn show(&mut self, snap: &Snap, seek_settled: bool, gen: &mut u64, dislikes: &Likes, s: &mut Shared) {
        let st = &snap.st;
        if st.active.as_deref() != Some(self.id.as_str()) {
            return;
        }
        let Some(item) = st.current() else {
            s.track = None;
            self.shown = None;
            (s.playing, s.paused, s.loading, s.position, s.duration) = (false, true, false, 0.0, 0.0);
            return;
        };
        let real = self.tracks.get(&item.id);
        let key = (item.id.clone(), real.is_some());
        if self.shown.as_ref() != Some(&key) {
            if self.shown.as_ref().map(|(id, _)| id) != Some(&item.id) {
                *gen += 1;
                s.disliked = dislikes.lock().unwrap().contains(&item.id);
            }
            s.track = Some(real.cloned().unwrap_or_else(|| placeholder(item)));
            self.shown = Some(key);
        }
        s.track_generation = *gen;
        s.loading = false;
        s.playing = !st.paused;
        s.paused = st.paused;
        let duration = if st.duration_ms > 0 { st.duration_ms } else { s.track.as_ref().map_or(0, |t| t.duration_ms) };
        s.duration = duration as f32 / 1000.0;
        if seek_settled {
            s.position = st.position_ms(snap.at.elapsed()) as f32 / 1000.0;
        }
        if let Some(d) = st.device(&self.id) {
            s.volume = d.volume;
        }
        let rows = st.upcoming(UPCOMING);
        let same = self.upcoming_meta == self.meta
            && s.upcoming.len() == rows.len()
            && s.upcoming.iter().zip(&rows).all(|(a, i)| st.items.get(*i).is_some_and(|b| a.id == b.id));
        if !same {
            self.upcoming_meta = self.meta;
            s.upcoming = rows
                .iter()
                .filter_map(|i| st.items.get(*i))
                .map(|item| self.tracks.get(&item.id).cloned().unwrap_or_else(|| placeholder(item)))
                .collect();
        }
    }
}

impl Engine {
    pub(super) fn remote_busy(&self) -> bool {
        self.remote.is_some() && self.snap.as_ref().is_some_and(|s| !s.st.paused)
    }

    /// Ближайший срок пульта для `tick_wait`.
    pub(super) fn remote_deadline(&self) -> Option<Instant> {
        self.remote.as_ref()?.until
    }

    pub(super) fn check_remote(&mut self) {
        let Some(ctl) = self.remote.as_ref().filter(|c| c.until.is_some_and(|at| Instant::now() >= at)) else { return };
        let why = format!("«{}» не ответило", ctl.title);
        self.exit_remote(Some(why));
    }

    /// Закрыть соединение (чисто: поток отправит закрытие) и забыть то, что с него пришло. Следующее
    /// соединение с тем же id дождётся, пока это закроется.
    pub(super) fn close_link(&mut self) {
        if let Some(link) = self.link.take() {
            self.link_closing = Some(link.close());
        }
        self.snap = None;
        let mut s = self.sh();
        s.devices = Arc::default();
        s.remote_link = RemoteLink::Off;
    }

    /// Нужно ли соединение и какое. Приёмник: постоянное, под настоящим id, как только вход выполнен
    /// и продолжение прочитало Ynison (оно подключается под тем же id). Иначе пульт: пока открыт
    /// список или мы управляем устройством.
    pub(super) fn update_link(&mut self) {
        let receiving = self.receiver_wanted() && !self.link_refused && !self.resume_pending && !self.uid.is_empty();
        let want = receiving || self.devices_open || self.remote.is_some();
        let have = self.link.as_ref().map(|l| l.receiver);
        if have.is_some() && (!want || have != Some(receiving)) {
            self.close_link();
        }
        if !want || self.link.is_some() {
            return;
        }
        let Some(token) = self.api.as_ref().map(|api| api.token().to_string()) else { return };
        self.link_seq += 1;
        let role = match self.receiver.as_mut().filter(|_| receiving) {
            Some(rx) => {
                self.remote_id = ynison::device_id();
                remote::Role::Receiver { name: rx.name.clone(), volume: self.volume }
            }
            None => {
                self.remote_id = ynison::remote_id();
                remote::Role::Remote
            }
        };
        if receiving {
            self.reset_receiver();
        }
        let previous = self.link_closing.take();
        self.link = Some(remote::open(self.link_seq, token, role, previous, self.tx.clone()));
        self.sh().remote_link = RemoteLink::Connecting;
    }

    pub(super) fn devices_cmd(&mut self, open: bool) {
        self.devices_open = open;
        self.update_link();
        // Соединение приёмника уже знает устройства: список не ждёт нового кадра.
        let known = self.snap.as_ref().map(|snap| snap.st.devices.clone());
        let mut s = self.sh();
        match known {
            Some(devices) if open => s.devices = devices.into(),
            _ if !open && self.remote.is_none() => s.devices = Arc::default(),
            _ => {}
        }
    }

    pub(super) fn on_remote_event(&mut self, link: u64, event: Event) {
        if self.link.as_ref().map(|l| l.id) != Some(link) {
            return;
        }
        match event {
            Event::State(st) => {
                {
                    let mut s = self.sh();
                    s.remote_link = RemoteLink::Online;
                    // У приёмника соединение постоянное: список устройств заполняется, только пока он нужен.
                    if (self.devices_open || self.remote.is_some()) && s.devices[..] != st.devices[..] {
                        s.devices = st.devices.clone().into();
                    }
                }
                self.snap = Some(Snap { st: *st, at: Instant::now() });
                if self.link.as_ref().is_some_and(|l| l.receiver) {
                    self.on_receiver_frame();
                }
                if self.remote.is_some() {
                    self.check_target();
                    self.fetch_remote_tracks();
                }
            }
            Event::Offline => {
                self.sh().remote_link = RemoteLink::Retrying;
                if let Some(rx) = self.receiver.as_mut() {
                    rx.offline();
                }
            }
            // Приёмник работает в фоне: отказ на его сообщение — в лог, а не окном.
            Event::Rejected(why) if self.link.as_ref().is_some_and(|l| l.receiver) => log(format!("приёмник: сервер отклонил: {why}")),
            Event::Rejected(why) => self.error(format!("Устройство не приняло команду: {why}")),
            Event::Gone(why) => {
                if self.link.as_ref().is_some_and(|l| l.receiver) {
                    // Токен не принят: до нового входа заново не стучимся.
                    self.link_refused = true;
                }
                // Список закрывается вместе с соединением: заново его откроет `Devices(true)`.
                self.devices_open = false;
                self.close_link();
                if self.remote.is_some() {
                    self.exit_remote(Some(why));
                } else {
                    self.error(why);
                }
            }
        }
    }

    /// Устройство на месте и по-прежнему наше?
    fn check_target(&mut self) {
        let (Some(ctl), Some(snap)) = (self.remote.as_mut(), self.snap.as_ref()) else { return };
        let st = &snap.st;
        let why = match st.device(&ctl.id) {
            None => Some(format!("«{}» пропало из списка", ctl.title)),
            Some(d) if d.offline => Some(format!("«{}» недоступно", ctl.title)),
            Some(_) if st.active.as_deref() == Some(ctl.id.as_str()) => {
                ctl.seen_active = true;
                ctl.until = None;
                None
            }
            Some(_) if ctl.seen_active => Some(format!("«{}» больше не играет", ctl.title)),
            Some(_) => None,
        };
        if let Some(why) = why {
            self.exit_remote(Some(why));
        }
    }

    /// Метаданные текущего и ближайших треков устройства: в очереди у него только id и название.
    fn fetch_remote_tracks(&mut self) {
        let (Some(ctl), Some(snap), Some(api)) = (self.remote.as_mut(), self.snap.as_ref(), self.api.clone()) else { return };
        let st = &snap.st;
        let ids: Vec<String> = st
            .index
            .into_iter()
            .chain(st.upcoming(UPCOMING))
            .filter_map(|i| st.items.get(i))
            .filter(|item| item.track && !item.id.is_empty() && !ctl.tracks.contains_key(&item.id) && !ctl.asked.contains(&item.id))
            .map(|item| item.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        ctl.asked.extend(ids.iter().cloned());
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Msg::RemoteTracks(api.tracks(&ids)));
        });
    }

    pub(super) fn on_remote_tracks(&mut self, res: crate::api::Res<Vec<Track>>) {
        let Some(ctl) = self.remote.as_mut() else { return };
        match res {
            Ok(tracks) => {
                ctl.tracks.extend(tracks.into_iter().map(|t| (t.id.clone(), t)));
                ctl.meta += 1;
            }
            Err(e) => log(format!("пульт, треки: {e}")),
        }
    }

    /// Послать сообщение устройству. Без живой связи — ошибка: устаревшие команды потом не шлём.
    fn push(&self, msg: Value) -> bool {
        match &self.link {
            Some(link) if self.sh().remote_link == RemoteLink::Online => {
                link.send(msg);
                true
            }
            _ => {
                self.error("Нет связи с устройствами");
                false
            }
        }
    }

    /// Состояние устройства, если оно уже играет по нашей команде; до этого команды некуда слать.
    fn live(&self) -> Option<&Snap> {
        let ctl = self.remote.as_ref()?;
        self.snap.as_ref().filter(|s| s.st.active.as_deref() == Some(ctl.id.as_str()))
    }

    /// Не ждать ответа сервера: позиция и пауза в Shared сразу такие, как после команды.
    fn patch(&mut self, f: impl FnOnce(&mut RemoteState)) {
        if let Some(snap) = &mut self.snap {
            snap.st.progress_ms = snap.st.position_ms(snap.at.elapsed());
            snap.at = Instant::now();
            f(&mut snap.st);
        }
    }

    /// Поставить на паузу или продолжить; `None` — переключить.
    fn remote_pause(&mut self, paused: Option<bool>) {
        let Some(snap) = self.live() else { return };
        let paused = paused.unwrap_or(!snap.st.paused);
        if snap.st.paused == paused {
            return;
        }
        let msg = ynison::set_paused(&self.remote_id, &snap.st, paused, snap.at.elapsed());
        if self.push(msg) {
            self.patch(|st| st.paused = paused);
        }
    }

    fn remote_seek(&mut self, seconds: f32) {
        let Some(snap) = self.live() else { return };
        let ms = (seconds.max(0.0) * 1000.0) as u64;
        let ms = if snap.st.duration_ms > 0 { ms.min(snap.st.duration_ms) } else { ms };
        let msg = ynison::seek(&self.remote_id, &snap.st, ms);
        if self.push(msg) {
            self.patch(|st| st.progress_ms = ms);
        }
    }

    fn remote_step(&mut self, delta: i32) {
        let Some(snap) = self.live() else { return };
        match ynison::step(&self.remote_id, &snap.st, delta) {
            Some(msg) => {
                self.push(msg);
            }
            None => self.error(if delta > 0 { "Дальше в очереди ничего нет" } else { "Это первый трек очереди" }),
        }
    }

    fn remote_prev(&mut self) {
        let Some(snap) = self.live() else { return };
        if snap.st.position_ms(snap.at.elapsed()) > REWIND_AFTER_MS || snap.st.neighbour(-1).is_none() {
            self.remote_seek(0.0);
        } else {
            self.remote_step(-1);
        }
    }

    fn remote_volume(&mut self, volume: f32) {
        let (Some(snap), Some(ctl)) = (self.live(), self.remote.as_ref()) else { return };
        let Some(device) = snap.st.device(&ctl.id).filter(|d| d.can_set_volume()) else {
            self.error("Громкость этого устройства отсюда не меняется");
            return;
        };
        let msg = ynison::set_volume(&self.remote_id, device, volume);
        let id = device.id.clone();
        if self.push(msg) {
            let v = volume.clamp(0.0, 1.0);
            self.patch(|st| {
                if let Some(d) = st.devices.iter_mut().find(|d| d.id == id) {
                    d.volume = v;
                }
            });
        }
    }

    /// Строка «Дальше в очереди» (индекс в `upcoming` из Shared).
    fn remote_jump(&mut self, i: usize) {
        let Some(snap) = self.live() else { return };
        let Some(&row) = snap.st.upcoming(UPCOMING).get(i) else { return };
        let msg = ynison::change_track(&self.remote_id, &snap.st, row);
        self.push(msg);
    }

    fn remote_play_list(&mut self, source: Source, tracks: Vec<Track>, start: usize) {
        if tracks.is_empty() || self.live().is_none() {
            return;
        }
        let start = start.min(tracks.len() - 1);
        let (entity_type, entity_id) = entity_of(&source, &self.uid);
        let now = ynison::Now {
            entity_type,
            entity_id,
            from: self.wave.play_context(&source, &self.uid).from,
            tracks: tracks
                .iter()
                .map(|t| Playable { id: t.id.clone(), album_id: t.album_id.clone().unwrap_or_default(), title: t.title.clone() })
                .collect(),
            index: start,
            progress_ms: 0,
            duration_ms: tracks[start].duration_ms,
            session: String::new(),
        };
        self.push(ynison::report_state(&self.remote_id, &now, false));
    }

    /// Команды в режиме пульта. Возвращает команду, которую нужно выполнить здесь, а не на устройстве.
    /// Только для команд извне: внутри движка `cmd` зовут сами, и это всегда локальная игра.
    pub(super) fn route_remote(&mut self, c: Cmd) -> Option<Cmd> {
        if self.remote.is_none() {
            return Some(c);
        }
        match c {
            Cmd::PlayPause => self.remote_pause(None),
            Cmd::Resume => self.remote_pause(Some(false)),
            Cmd::Next => self.remote_step(1),
            Cmd::Prev => self.remote_prev(),
            Cmd::Seek(seconds) => self.remote_seek(seconds),
            Cmd::Volume(v) => self.remote_volume(v),
            Cmd::Jump(i) => self.remote_jump(i),
            Cmd::PlayList { source, tracks, start, .. } => self.remote_play_list(source, tracks, start),
            Cmd::Dislike(done) => {
                let track = self.sh().track.clone()?;
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, crate::player::Reaction::Dislike, remove, done);
                if !remove {
                    self.remote_step(1);
                }
            }
            // Волну устройству не передать: подбор треков идёт здесь, по сессии этого приложения.
            Cmd::Wave(_) | Cmd::TuneWave(_) => {
                self.remote_pause(Some(true));
                self.exit_remote(None);
                self.paused = false;
                return Some(c);
            }
            Cmd::Login(_) | Cmd::Logout => {
                self.exit_remote(None);
                return Some(c);
            }
            Cmd::AllowExplicit(allow) => crate::api::ALLOW_EXPLICIT.store(allow, std::sync::atomic::Ordering::Relaxed),
            // Порядок и очередь устройства отсюда не меняются: настройка осталась бы только здесь, а в пульте она выключена.
            Cmd::Shuffle(_) | Cmd::Repeat(_) | Cmd::Enqueue { .. } => {}
            Cmd::Leave(done) => {
                // Устройство играет дальше, наше состояние не публикуем; связь приёмника закрываем.
                self.shutdown_link();
                let _ = done.send(());
            }
            c => return Some(c),
        }
        None
    }

    /// Играть на устройстве или (`None`) вернуть игру сюда.
    pub(super) fn play_on(&mut self, target: Option<String>) {
        match target {
            Some(id) => self.take_control(id),
            None => self.hand_back(),
        }
    }

    fn take_control(&mut self, id: String) {
        if self.remote.as_ref().is_some_and(|c| c.id == id) {
            return;
        }
        let Some(snap) = &self.snap else {
            self.error("Список устройств ещё не получен");
            return;
        };
        let Some(device) = snap.st.device(&id) else {
            self.error("Устройство пропало из списка");
            return;
        };
        if device.offline || !device.can_play {
            self.error(format!("«{}» сейчас недоступно", device.title));
            return;
        }
        let title = device.title.clone();
        let st = &snap.st;
        let me = self.remote_id.as_str();
        let playing_there = st.active.as_deref() == Some(id.as_str()) && !st.paused && st.current().is_some();
        // Уже играет — только берём управление, его очередь не трогаем. Иначе отдаём очередь отсюда;
        // если здесь ничего нет или мы уже управляем другим, играть продолжит то, что в общем состоянии.
        let local = if playing_there || self.remote.is_some() { None } else { self.ynison_now() };
        let msgs: Vec<Value> = if playing_there {
            Vec::new()
        } else if let Some(now) = &local {
            ynison::take_over(me, &id, now).into()
        } else if st.current().is_some() {
            vec![ynison::set_active(me, Some(&id)), ynison::set_paused(me, st, false, snap.at.elapsed())]
        } else {
            self.error("Нечего играть на устройстве");
            return;
        };
        for msg in msgs {
            if !self.push(msg) {
                return;
            }
        }
        let old = self.remote.take();
        if old.is_none() {
            self.pause_local();
        }
        self.cancel_receive();
        let format = match &old {
            Some(old) => old.format.clone(),
            None => std::mem::take(&mut self.sh().format),
        };
        let mut ctl = Control {
            id: id.clone(),
            title: title.clone(),
            seen_active: playing_there,
            until: (!playing_there).then(|| Instant::now() + TAKE_OVER_WAIT),
            tracks: HashMap::new(),
            asked: HashSet::new(),
            meta: 0,
            shown: None,
            upcoming_meta: 0,
            format,
        };
        if let Some(old) = old {
            (ctl.tracks, ctl.asked, ctl.meta) = (old.tracks, old.asked, old.meta);
        }
        self.remote = Some(ctl);
        self.ynison_due = None;
        self.sh().remote = Some(RemoteDevice { id, title });
        self.fetch_remote_tracks();
    }

    /// Остановить устройство и продолжить здесь с того же трека и места.
    fn hand_back(&mut self) {
        let (Some(snap), Some(_)) = (&self.snap, &self.remote) else { return };
        let st = &snap.st;
        let playing = st.playing().map(|mut p| {
            p.progress_ms = st.position_ms(snap.at.elapsed());
            p
        });
        self.remote_pause(Some(true));
        self.exit_remote(None);
        let (Some(playing), Some(api)) = (playing, self.api.clone()) else { return };
        self.sh().loading = true;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Msg::Handback(resume_from(&api, playing)));
        });
    }

    pub(super) fn on_handback(&mut self, res: crate::api::Res<Option<crate::player::wave_session::Resume>>) {
        if self.remote.is_some() {
            return;
        }
        match res {
            Ok(Some(r)) => {
                // Продолжили здесь по просьбе человека: это тоже запуск музыки.
                self.receiver_user_started();
                self.switch_to(r, false);
            }
            res => {
                self.sh().loading = !self.loaded && self.q.current.is_some();
                match res {
                    Err(e) => self.error(format!("Не удалось продолжить здесь: {e}")),
                    _ => self.error("На устройстве уже ничего не играет"),
                }
            }
        }
    }

    /// Игра начинается здесь: прежний локальный трек закрыт, присланная очередь становится нашей.
    /// `paused` — сразу играть или стоять на паузе, как на устройстве, с которого пришла очередь.
    pub(super) fn switch_to(&mut self, r: crate::player::wave_session::Resume, paused: bool) {
        self.end_current(None, true, "other_track");
        self.clear_queue();
        self.q.list = None;
        self.q.push_current_to_history();
        self.stop_audio();
        self.paused = paused;
        self.apply_resume(r);
        self.sh().resumed = false;
    }

    /// Выйти из режима пульта: Shared снова про локальный плеер, здесь остаёмся на паузе.
    pub(super) fn exit_remote(&mut self, why: Option<String>) {
        let Some(ctl) = self.remote.take() else { return };
        {
            let (loaded, pos) = (self.loaded, if self.loaded { self.pos() } else { 0.0 });
            let mut s = self.shared.lock().unwrap();
            s.remote = None;
            s.format = ctl.format;
            s.track_generation = self.gen;
            s.upcoming = Arc::default();
            s.loading = !loaded && self.q.current.is_some();
            s.position = pos;
            match &self.q.current {
                Some(t) => {
                    s.disliked = self.dislikes.lock().unwrap().contains(&t.id);
                    s.duration = t.duration_ms as f32 / 1000.0;
                    s.track = Some(t.clone());
                }
                None => {
                    s.track = None;
                    s.disliked = false;
                    s.duration = 0.0;
                }
            }
        }
        self.update_link();
        if let Some(why) = why {
            self.error(why);
        }
    }
}
