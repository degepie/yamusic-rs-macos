//! Приёмник: компьютер виден в списке устройств Яндекс Музыки, телефон выбирает его, и мы играем
//! присланную очередь. Соединение одно (`Link.receiver`), под настоящим id устройства; через него же
//! работают пульт и запись «что играет здесь». Музыка сама не включается: первый кадр после
//! подключения только запоминается, а команды исполняются, лишь когда активны мы и автор версии не мы.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::api::ynison::{self, Device, RemoteState};
#[cfg(test)]
use crate::api::ynison::Playing;
use crate::config::log;
use crate::player::wave_session::Resume;
use crate::player::{Cmd, RemoteLink, Repeat};
#[cfg(not(test))]
use crate::player::Msg;

use super::Engine;

/// После (пере)подключения сервер присылает сохранённое состояние: два секунды его только запоминаем.
const SETTLE: Duration = Duration::from_secs(2);
/// Расхождение позиции, после которого чужой статус считается перемоткой.
const SEEK_DRIFT_MS: i64 = 2500;
/// Статус, совпавший с известным серверным в пределах этого, не отправляем.
const DEDUP_MS: i64 = 2000;
/// Как часто сверять позицию с сервером, пока играем.
const REPORT_EVERY: Duration = Duration::from_secs(5);
/// Не чаще: ползунок громкости шлёт десятки значений в секунду.
const VOLUME_EVERY: Duration = Duration::from_millis(300);
/// Сервер пересылает наши статусы с обнулённой версией: так узнаём своё эхо.
const ECHO_WINDOW: Duration = Duration::from_secs(2);
const LEAVE_WAIT: Duration = Duration::from_millis(1500);

/// Что было в прошлом кадре: с чем сравнивать следующий.
struct Seen {
    active: bool,
    queue_version: u64,
    status_version: u64,
    paused: bool,
    progress_ms: u64,
    duration_ms: u64,
    entity: (String, String),
}

impl Seen {
    fn of(st: &RemoteState, active: bool) -> Self {
        Self {
            active,
            queue_version: st.queue_version,
            status_version: st.status_version,
            paused: st.paused,
            progress_ms: st.progress_ms,
            duration_ms: st.duration_ms,
            entity: (st.entity_type.clone(), st.entity_id.clone()),
        }
    }
}

/// Что сервер считает нашим состоянием: от него считаем, нужно ли что-то сообщать.
struct Known {
    id: Option<String>,
    paused: bool,
    progress_ms: u64,
    at: Instant,
}

impl Known {
    fn position_ms(&self) -> u64 {
        self.progress_ms + if self.paused { 0 } else { self.at.elapsed().as_millis() as u64 }
    }
}

/// Отправленный нами статус.
struct Sent {
    at: Instant,
    paused: bool,
    progress_ms: u64,
    duration_ms: u64,
}

pub(super) struct Receiver {
    pub name: String,
    seen: Option<Seen>,
    settle_until: Option<Instant>,
    known: Option<Known>,
    /// Трек, очередь которого с сервером совпадает: его прислал телефон или мы сообщили сами.
    synced: Option<String>,
    /// Номер запроса очереди у API: запоздавший ответ отбрасывается.
    request: u64,
    pending: bool,
    /// Последняя громкость (0–100), которую мы отправили, применили или увидели.
    volume: Option<u32>,
    volume_at: Instant,
    /// Для какого трека мы уже пробовали стать активными: повторять незачем.
    intercepted: Option<String>,
    checked: Instant,
    sent: VecDeque<Sent>,
    /// Что попросили у API: в тестах сеть не трогаем, ответ подставляет тест.
    #[cfg(test)]
    pub requested: Option<(Playing, bool)>,
}

impl Receiver {
    pub fn new(name: String) -> Self {
        Self {
            name,
            seen: None,
            settle_until: None,
            known: None,
            synced: None,
            request: 0,
            pending: false,
            volume: None,
            volume_at: Instant::now(),
            intercepted: None,
            checked: Instant::now(),
            sent: VecDeque::new(),
            #[cfg(test)]
            requested: None,
        }
    }

    /// Новое соединение (или новый вход): всё, что знали о сервере, устарело.
    pub fn reset(&mut self) {
        self.seen = None;
        self.settle_until = None;
        self.known = None;
        self.synced = None;
        self.request += 1;
        self.pending = false;
        self.volume = None;
        self.intercepted = None;
        self.sent.clear();
    }

    /// Тест: прошли две секунды после подключения и прошла пауза между отправками.
    #[cfg(test)]
    pub fn settled(&mut self) {
        self.settle_until = None;
        self.volume_at -= Duration::from_secs(10);
        self.checked -= Duration::from_secs(10);
    }

    #[cfg(test)]
    pub fn requested_for_test(&self) -> Option<&(Playing, bool)> {
        self.requested.as_ref()
    }

    #[cfg(test)]
    pub fn request_for_test(&self) -> u64 {
        self.request
    }

    #[cfg(test)]
    pub fn mark_synced_for_test(&mut self, id: &str) {
        self.synced = Some(id.into());
    }

    /// Связь оборвалась: первый кадр после неё — снова только база.
    pub fn offline(&mut self) {
        self.seen = None;
    }

    fn remember(&mut self, paused: bool, progress_ms: u64, duration_ms: u64, id: Option<String>) {
        let at = Instant::now();
        self.known = Some(Known { id, paused, progress_ms, at });
        self.sent.push_back(Sent { at, paused, progress_ms, duration_ms });
        while self.sent.len() > 8 {
            self.sent.pop_front();
        }
    }

    /// Кадр со статусом без автора — наше же сообщение, пересланное сервером?
    fn is_echo(&self, st: &RemoteState) -> bool {
        self.sent.iter().any(|s| {
            s.at.elapsed() <= ECHO_WINDOW && s.paused == st.paused && s.duration_ms == st.duration_ms && s.progress_ms.abs_diff(st.progress_ms) <= 1000
        })
    }
}

impl Engine {
    pub(super) fn receiver_wanted(&self) -> bool {
        self.receiver.is_some() && self.api.is_some()
    }

    /// Мы активное устройство по последнему кадру соединения приёмника.
    pub(super) fn receiver_active(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.receiver) && self.snap.as_ref().is_some_and(|s| s.st.active.as_deref() == Some(self.remote_id.as_str()))
    }

    fn online(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.receiver) && self.sh().remote_link == RemoteLink::Online
    }

    /// Позиция локального трека, секунды: от выхода или, пока он не открыт, из Ynison.
    pub(super) fn local_position(&self) -> f32 {
        let Some(current) = &self.q.current else { return 0.0 };
        if self.loaded {
            self.pos()
        } else {
            self.resume_at.as_ref().filter(|(id, _)| id == &current.id).map_or(0.0, |(_, seconds)| *seconds)
        }
    }

    /// Новое состояние по соединению приёмника.
    pub(super) fn on_receiver_frame(&mut self) {
        let me = self.remote_id.clone();
        let Some(snap) = &self.snap else { return };
        let (st, at) = (snap.st.clone(), snap.at);
        let Some(rx) = self.receiver.as_mut() else { return };
        let now = Instant::now();
        let active = st.active.as_deref() == Some(me.as_str());
        let foreign = |by: &str| !by.is_empty() && by != me;
        let prev = rx.seen.replace(Seen::of(&st, active));
        rx.known = Some(Known { id: st.current().map(|i| i.id.clone()), paused: st.paused, progress_ms: st.progress_ms, at });
        let pct = st.own.iter().find(|o| o.id == me).map(|o| ((o.volume * 100.0).round() as u32, o.volume_by.clone()));
        let Some(prev) = prev else {
            // Первый кадр: что бы в нём ни было (даже «мы активны, играет»), это прошлая сессия.
            rx.settle_until = Some(now + SETTLE);
            rx.volume = pct.map(|(p, _)| p);
            return;
        };
        if rx.settle_until.is_some_and(|t| now < t) {
            return;
        }

        let became = active && !prev.active;
        let lost = !active && prev.active;
        let take = became && (foreign(&st.queue_by) || foreign(&st.status_by));
        let queue_new = foreign(&st.queue_by) && (st.queue_version != prev.queue_version || became);
        let status_new = if foreign(&st.status_by) {
            st.status_version != prev.status_version
        } else if st.status_by.is_empty() {
            (st.paused != prev.paused || st.progress_ms != prev.progress_ms || st.duration_ms != prev.duration_ms) && !rx.is_echo(&st)
        } else {
            false
        };
        let progress_changed = st.progress_ms != prev.progress_ms;
        let entity_changed = prev.entity != (st.entity_type.clone(), st.entity_id.clone());
        let volume = pct.filter(|(p, by)| by != &me && rx.volume != Some(*p)).map(|(p, _)| p);
        if let Some(p) = volume {
            rx.volume = Some(p);
        }

        if let Some(p) = volume {
            self.cmd(Cmd::Volume(p as f32 / 100.0));
        }
        if self.remote.is_some() {
            // Управляем другим устройством: приёмник молчит, пока нас не выберут с телефона.
            if !take {
                return;
            }
            self.exit_remote(None);
        }
        if lost {
            self.receiver_lost();
        } else if active && (queue_new || status_new || take) {
            self.receiver_apply(&st, at, queue_new || take, entity_changed, progress_changed);
        }
    }

    /// Активным стало другое устройство. Играли по присланной очереди — пауза и ни слова серверу:
    /// общее состояние теперь чужое. Играли своё — не трогаем.
    fn receiver_lost(&mut self) {
        if let Some(rx) = self.receiver.as_mut() {
            rx.synced = None;
            rx.intercepted = None;
            rx.pending = false;
            rx.request += 1;
        }
        if !self.paused {
            self.pause_local();
        }
    }

    fn receiver_apply(&mut self, st: &RemoteState, at: Instant, new_queue: bool, entity_changed: bool, progress_changed: bool) {
        let Some(item) = st.current().filter(|i| i.track) else { return };
        let synced = self.receiver.as_ref().and_then(|rx| rx.synced.as_deref()) == Some(item.id.as_str());
        let same = synced && self.q.current.as_ref().is_some_and(|t| t.id == item.id);
        if !same || (new_queue && entity_changed) {
            self.receiver_start(st, at);
            return;
        }
        let position_ms = st.position_ms(at.elapsed());
        if st.paused != self.paused {
            if st.paused {
                self.pause_local();
            } else {
                self.resume();
            }
        }
        if progress_changed && (position_ms as i64 - (self.local_position() * 1000.0) as i64).abs() > SEEK_DRIFT_MS {
            let seconds = position_ms as f32 / 1000.0;
            if self.loaded {
                self.cmd(Cmd::Seek(seconds));
            } else {
                self.resume_at = Some((item.id.clone(), seconds));
            }
        }
        let repeat = match st.repeat.as_str() {
            "ONE" => Repeat::One,
            "ALL" => Repeat::All,
            _ => Repeat::Off,
        };
        if repeat != self.q.repeat {
            self.cmd(Cmd::Repeat(repeat));
        }
        if st.shuffled != self.q.shuffle {
            self.cmd(Cmd::Shuffle(st.shuffled));
        }
    }

    /// Телефон прислал очередь или другой трек: начать с этого места.
    fn receiver_start(&mut self, st: &RemoteState, at: Instant) {
        let Some(mut playing) = st.playing() else { return };
        playing.progress_ms = st.position_ms(at.elapsed());
        let paused = st.paused;
        let Some(rx) = self.receiver.as_mut() else { return };
        rx.request += 1;
        let request = rx.request;
        rx.pending = true;
        rx.synced = st.current().map(|i| i.id.clone());
        #[cfg(test)]
        {
            rx.requested = Some((playing, paused));
            let _ = request;
        }
        #[cfg(not(test))]
        if let Some(api) = self.api.clone() {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let res = crate::player::wave_session::resume_from(&api, playing);
                let _ = tx.send(Msg::Received { request, paused, res });
            });
        }
        self.sh().loading = true;
    }

    pub(super) fn on_received(&mut self, request: u64, paused: bool, res: crate::api::Res<Option<Resume>>) {
        let Some(rx) = self.receiver.as_mut().filter(|rx| rx.request == request) else { return };
        rx.pending = false;
        if self.remote.is_some() {
            return;
        }
        match res {
            // Пока ждали ответ, нас могли отпустить: тогда играть уже нечего.
            Ok(Some(r)) if self.receiver_active() => {
                let id = r.tracks.get(r.index).map(|t| t.id.clone());
                self.switch_to(r, paused);
                if let Some(rx) = self.receiver.as_mut() {
                    rx.synced = id;
                }
            }
            res => {
                self.sh().loading = !self.loaded && self.q.current.is_some();
                match res {
                    Err(e) => self.error(format!("Не удалось включить присланное: {e}")),
                    Ok(None) => log("приёмник: в присланной очереди нет трека"),
                    Ok(Some(_)) => {}
                }
            }
        }
    }

    /// Раз в тик: громкость и позиция.
    pub(super) fn receiver_tick(&mut self) {
        if self.receiver.is_none() || !self.online() {
            return;
        }
        self.receiver_volume();
        self.receiver_report(false);
    }

    fn receiver_volume(&mut self) {
        let pct = (self.volume * 100.0).round() as u32;
        let (me, volume) = (self.remote_id.clone(), self.volume);
        let Some(rx) = self.receiver.as_mut() else { return };
        if rx.volume.is_none_or(|v| v == pct) || rx.volume_at.elapsed() < VOLUME_EVERY {
            return;
        }
        rx.volume = Some(pct);
        rx.volume_at = Instant::now();
        let me_device = Device { id: me.clone(), volume_steps: 100, ..Default::default() };
        self.push_quiet(ynison::set_volume(&me, &me_device, volume));
    }

    /// Сообщить серверу, что играет здесь. `refresh` — сообщить, даже если сервер уже знает.
    /// Активны мы: смену трека, паузу и перемотку. Активного нет: включённое здесь делает нас
    /// активными, иначе только запись очереди. Играет другое устройство: ничего, его состояние не затираем.
    pub(super) fn receiver_report(&mut self, refresh: bool) {
        if self.remote.is_some() || !self.online() {
            return;
        }
        let me = self.remote_id.clone();
        let Some(active_id) = self.snap.as_ref().map(|s| s.st.active.clone()) else { return };
        let (active, idle) = (active_id.as_deref() == Some(me.as_str()), active_id.is_none());
        let Some((id, duration_ms)) = self.q.current.as_ref().map(|t| (t.id.clone(), t.duration_ms)) else { return };
        let (paused, loaded) = (self.paused, self.loaded);
        let position_ms = (self.local_position() * 1000.0) as u64;
        let Some(rx) = self.receiver.as_mut().filter(|rx| !rx.pending) else { return };
        if paused {
            rx.intercepted = None;
        }
        let synced = rx.synced.as_deref() == Some(id.as_str());
        let periodic = refresh || rx.checked.elapsed() >= REPORT_EVERY;
        let near = rx.known.as_ref().is_some_and(|k| {
            k.id.as_deref() == Some(id.as_str()) && k.paused == paused && (k.position_ms() as i64 - position_ms as i64).abs() <= DEDUP_MS
        });
        let intercepted = rx.intercepted.as_deref() == Some(id.as_str());
        if active && synced {
            if !periodic {
                return;
            }
            rx.checked = Instant::now();
            if near && !refresh {
                return;
            }
        }
        let mut out = Vec::new();
        if active && !synced {
            // Трек сменился не по команде телефона (конец трека, «дальше» на компьютере): очередь двигает активное устройство.
            let Some(now) = self.ynison_now() else { return };
            out.push(ynison::report_state(&me, &now, paused));
        } else if active {
            out.push(ynison::report_status(&me, paused, position_ms, duration_ms));
        } else if idle && !paused && loaded && !intercepted {
            let Some(now) = self.ynison_now() else { return };
            out.push(ynison::intercept_if_idle(ynison::report_state(&me, &now, false)));
            out.push(ynison::report_status(&me, false, position_ms, duration_ms));
        } else if idle && paused && refresh {
            // Остановились: очередь остаётся в Ynison, чтобы продолжить с этого места.
            let Some(now) = self.ynison_now() else { return };
            out.push(ynison::report_state(&me, &now, true));
        } else {
            return;
        }
        let Some(rx) = self.receiver.as_mut() else { return };
        rx.checked = Instant::now();
        if active || !paused {
            rx.synced = Some(id.clone());
        }
        if idle && !paused {
            rx.intercepted = Some(id.clone());
        }
        rx.remember(paused, position_ms, duration_ms, Some(id));
        for msg in out {
            self.push_quiet(msg);
        }
    }

    /// Трек доигран сам: сначала сообщаем, что он дошёл до конца, иначе приложение «зависает» на нём.
    pub(super) fn receiver_finished(&mut self) {
        if !self.online() || self.remote.is_some() || !self.receiver_active() {
            return;
        }
        let Some((id, duration_ms)) = self.q.current.as_ref().map(|t| (t.id.clone(), t.duration_ms)) else { return };
        let me = self.remote_id.clone();
        let Some(rx) = self.receiver.as_mut().filter(|rx| rx.synced.as_deref() == Some(id.as_str()) && !rx.pending) else { return };
        rx.remember(false, duration_ms, duration_ms, Some(id));
        self.push_quiet(ynison::report_status(&me, false, duration_ms, duration_ms));
    }

    /// Послать сообщение, не жалуясь на ошибку: приёмник работает в фоне, связь вернётся сама.
    fn push_quiet(&self, msg: serde_json::Value) {
        if let Some(link) = &self.link {
            link.send(msg);
        }
    }

    /// Выход из приложения: записать, где остановились, и закрыть связь, чтобы устройство ушло из списка.
    pub(super) fn receiver_leave(&mut self) {
        if self.online() && self.remote.is_none() {
            let me = self.remote_id.clone();
            let position_ms = (self.local_position() * 1000.0) as u64;
            if let Some((duration_ms, true)) = self.q.current.as_ref().map(|t| (t.duration_ms, self.receiver_active())) {
                self.push_quiet(ynison::report_status(&me, true, position_ms, duration_ms));
            } else if self.snap.as_ref().is_some_and(|s| s.st.active.is_none()) {
                if let Some(now) = self.ynison_now() {
                    self.push_quiet(ynison::report_state(&me, &now, true));
                }
            }
        }
        self.shutdown_link();
    }

    /// Закрыть соединение приёмника и дождаться закрытия.
    pub(super) fn shutdown_link(&mut self) {
        if self.link.as_ref().is_some_and(|l| l.receiver) {
            if let Some(link) = self.link.take() {
                link.shutdown(LEAVE_WAIT);
            }
            self.snap = None;
        }
    }

    /// `Cmd::Receiver`: включить приёмник под этим именем или (`None`) выключить.
    pub(super) fn set_receiver(&mut self, name: Option<String>) {
        let was_active = self.receiver_active();
        match (name, self.receiver.as_mut()) {
            (Some(name), Some(rx)) if rx.name == name => return,
            (Some(name), Some(rx)) => {
                // Имя сервер запоминает при подключении: переименование — это переподключение.
                rx.name = name;
                rx.reset();
                self.close_link(LEAVE_WAIT);
            }
            (Some(name), None) => self.receiver = Some(Receiver::new(name)),
            (None, None) => return,
            (None, Some(_)) => {
                self.receiver = None;
                if was_active && !self.paused && self.remote.is_none() {
                    self.pause_local();
                }
            }
        }
        // Соединение меняет вид: пульт при этом остался бы без состояния.
        if self.remote.is_some() {
            self.exit_remote(None);
        }
        self.update_link();
    }
}
