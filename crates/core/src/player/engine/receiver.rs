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
/// Выход целиком не дольше трёх секунд: ответный кадр (до 0,5 с) и закрытие укладываются в это.
const LEAVE_WAIT: Duration = Duration::from_millis(1200);
/// Сколько после нашего запроса роли её появление считается нашим, а не командой телефона.
const CLAIM_WINDOW: Duration = Duration::from_secs(10);

/// Что было в прошлом кадре: с чем сравнивать следующий.
struct Seen {
    active: bool,
    queue_version: u64,
    status_version: u64,
    paused: bool,
    progress_ms: u64,
    duration_ms: u64,
    entity: (String, String),
    /// Треки списка: правка очереди без смены сущности («играть следующим») видна только по ним.
    ids: Vec<String>,
}

/// Порядок воспроизведения для `shuffle_optional`: текущий, остаток очереди, потом всё сыгранное.
/// Сервер рвёт связь, если это не точная перестановка `0..len` (повтор индекса, другая длина),
/// поэтому повторяющиеся треки получают каждый свой индекс, а при любом сбое поле не пишем.
fn play_order<'a>(ids: &[&str], current: usize, queue: impl Iterator<Item = &'a str>) -> Option<Vec<usize>> {
    if current >= ids.len() {
        return None;
    }
    let mut used = vec![false; ids.len()];
    used[current] = true;
    let mut order = vec![current];
    for id in queue {
        if let Some(i) = (0..ids.len()).find(|i| !used[*i] && ids[*i] == id) {
            used[i] = true;
            order.push(i);
        }
    }
    order.extend((0..ids.len()).filter(|i| !used[*i]));
    let mut seen = order.clone();
    seen.sort_unstable();
    (seen.len() == ids.len() && seen.iter().enumerate().all(|(i, v)| i == *v)).then_some(order)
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
            ids: st.items.iter().filter(|i| i.track).map(|i| i.id.clone()).collect(),
        }
    }
}

/// Команда телефона, включающая звук: когда пришла и как готовили очередь и файл (для журнала).
struct Timing {
    since: Instant,
    queue: &'static str,
    file: &'static str,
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
    /// Запрос включил «загрузку» в интерфейсе: при отмене её надо снять.
    loading: bool,
    /// Повтор и порядок присланной очереди: применяются, когда она начнётся.
    options: (Repeat, bool),
    /// До обрыва связи мы были активным устройством.
    was_active: bool,
    /// После обрыва сервер сбросил активное устройство, а мы играем присланное: вернуть роль.
    reclaim: bool,
    /// Мы сами просили стать активными: появление роли после этого — не команда телефона.
    claim: Option<Instant>,
    /// API не отдал присланную очередь: пока человек сам не включит музыку здесь, свою старую
    /// очередь в общее состояние не пишем.
    hold: bool,
    /// Человек сам включил музыку здесь и роль ещё не просили: только это даёт право забрать роль
    /// у приостановленного устройства. Сбрасывается запросом роли и паузой.
    started: bool,
    timing: Option<Timing>,
    /// Запрошенная очередь — один трек без списка: серверу потом уйдёт наша.
    lone: bool,
    /// Трек, тип и id источника на колонке, с которой телефон перевёл музыку сюда.
    pub(super) from_station: Option<(String, String, String)>,
    /// Порядок присланной очереди (id треков после текущего): применяется, когда она начнётся.
    order: Vec<String>,
    /// Когда мы последний раз отправили громкость: сервер вернёт её без автора.
    volume_sent: Option<Instant>,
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
            loading: false,
            options: (Repeat::Off, false),
            was_active: false,
            reclaim: false,
            claim: None,
            hold: false,
            started: false,
            timing: None,
            lone: false,
            from_station: None,
            order: Vec::new(),
            volume_sent: None,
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
        self.loading = false;
        self.was_active = false;
        self.reclaim = false;
        self.claim = None;
        self.hold = false;
        self.started = false;
        self.timing = None;
        self.volume_sent = None;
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

    #[cfg(test)]
    pub fn reclaim_for_test(&self) -> bool {
        self.reclaim
    }

    #[cfg(test)]
    pub fn window_over(&mut self) {
        self.settle_until = Some(Instant::now());
    }

    /// Связь оборвалась: первый кадр после неё — снова только база.
    pub fn offline(&mut self) {
        self.was_active = self.was_active || self.seen.as_ref().is_some_and(|s| s.active);
        self.seen = None;
        self.claim = None;
        self.intercepted = None;
    }

    /// Откуда взялся файл: готовый заранее или загрузка с нуля.
    pub fn file_from(&mut self, file: &'static str) {
        if let Some(t) = self.timing.as_mut() {
            t.file = file;
        }
    }

    fn settling(&self) -> bool {
        self.settle_until.is_some_and(|t| Instant::now() < t)
    }

    /// Запрос очереди отменён: снять «загрузку», если её включали мы.
    fn cancel(&mut self) -> bool {
        self.request += 1;
        self.pending = false;
        std::mem::take(&mut self.loading)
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

    /// Запрос очереди отменён (ушли на другое устройство, выключили приёмник, новый вход): снять «загрузку».
    pub(super) fn cancel_receive(&mut self) {
        if self.receiver.as_mut().is_some_and(|rx| rx.cancel()) {
            self.sh().loading = self.awaits_load();
        }
    }

    /// Новое соединение или новый вход: всё, что знали о сервере, устарело.
    pub(super) fn reset_receiver(&mut self) {
        self.cancel_receive();
        if let Some(rx) = self.receiver.as_mut() {
            rx.reset();
        }
    }

    /// Команда заменит музыку новой. Список, который движок отвергнет (пустой, целиком 18+), не считается.
    pub(super) fn brings_music(&self, c: &Cmd) -> bool {
        match c {
            Cmd::PlayList { tracks, .. } => tracks.iter().any(|t| crate::api::allow_explicit() || !t.explicit),
            Cmd::Jump(i) => *i < self.q.queue.len(),
            Cmd::Wave(_) | Cmd::TuneWave(_) => true,
            _ => false,
        }
    }

    /// Человек запускает музыку здесь: новое или то, что стояло на паузе.
    pub(super) fn starts_here(&self, c: &Cmd) -> bool {
        match c {
            Cmd::PlayPause | Cmd::Resume | Cmd::Next | Cmd::Prev => self.standing(),
            Cmd::PlayList { .. } | Cmd::Wave(_) | Cmd::TuneWave(_) | Cmd::Jump(_) => true,
            _ => false,
        }
    }

    /// Человек сам включил музыку здесь: старую очередь теперь можно сообщать серверу, а чужое
    /// приостановленное устройство — перехватить. Пауза и просто играющая здесь музыка этого не дают.
    pub(super) fn receiver_user_action(&mut self, c: &Cmd) {
        // Включил другое, пока грузится очередь с телефона: последнее действие — здесь, она уже не нужна.
        if self.remote.is_none() && self.brings_music(c) && self.receiver.as_ref().is_some_and(|rx| rx.pending) {
            self.cancel_receive();
            if let Some(rx) = self.receiver.as_mut() {
                rx.synced = None;
            }
        }
        if self.starts_here(c) {
            self.receiver_user_started();
        } else if matches!(c, Cmd::PlayPause) {
            if let Some(rx) = self.receiver.as_mut() {
                rx.started = false;
            }
        }
    }

    pub(super) fn receiver_user_started(&mut self) {
        if let Some(rx) = self.receiver.as_mut() {
            rx.hold = false;
            rx.started = true;
        }
    }

    /// Новое состояние по соединению приёмника.
    pub(super) fn on_receiver_frame(&mut self) {
        let me = self.remote_id.clone();
        let Some(snap) = &self.snap else { return };
        let (st, at) = (snap.st.clone(), snap.at);
        let playing_received = !self.standing();
        let Some(rx) = self.receiver.as_mut() else { return };
        let now = Instant::now();
        let active = st.active.as_deref() == Some(me.as_str());
        // «server-…» — сервер сам ставит паузу при отключении устройства: это не телефон.
        let foreign = |by: &str| !by.is_empty() && by != me && !by.starts_with("server-");
        rx.known = Some(Known { id: st.current().map(|i| i.id.clone()), paused: st.paused, progress_ms: st.progress_ms, at });
        let pct = st.own.iter().find(|o| o.id == me).map(|o| ((o.volume * 100.0).round() as u32, o.volume_by.clone()));
        if rx.seen.is_none() {
            // Первый кадр: что бы в нём ни было (даже «мы активны, играет»), это прошлая сессия.
            rx.seen = Some(Seen::of(&st, active));
            rx.settle_until = Some(now + SETTLE);
            rx.volume = pct.map(|(p, _)| p);
            let was_active = std::mem::take(&mut rx.was_active);
            if was_active && !active && rx.synced.is_some() && playing_received {
                if st.active.is_some() {
                    // Пока связи не было, игру забрало другое устройство: то, что играем мы, надо остановить.
                    self.receiver_lost(true);
                } else {
                    // Сервер сбросил активное устройство, когда мы отключились: роль вернём после окна.
                    rx.reclaim = true;
                }
            }
            return;
        }
        if rx.settling() {
            // Окно после подключения: база остаётся первым кадром, сравним с ней, когда окно кончится.
            return;
        }
        rx.settle_until = None;
        let Some(prev) = rx.seen.replace(Seen::of(&st, active)) else { return };

        let became = active && !prev.active;
        // Роль запросили мы сами (перехват): это не команда телефона.
        let claimed = became && rx.claim.take().is_some_and(|t| t.elapsed() <= CLAIM_WINDOW);
        let take = became && !claimed;
        let queue_new = foreign(&st.queue_by) && st.queue_version != prev.queue_version;
        let status_new = if foreign(&st.status_by) {
            st.status_version != prev.status_version
        } else if st.status_by.is_empty() {
            (st.paused != prev.paused || st.progress_ms != prev.progress_ms || st.duration_ms != prev.duration_ms) && !rx.is_echo(&st)
        } else {
            false
        };
        let progress_changed = st.progress_ms != prev.progress_ms;
        let entity_changed = prev.entity != (st.entity_type.clone(), st.entity_id.clone());
        // Телефон выбрал нас, прислал очередь или сам нажал Play: музыкой управляет он.
        let phone_plays = take || queue_new || (status_new && foreign(&st.status_by) && prev.paused && !st.paused);
        let ids_changed = rx.seen.as_ref().is_some_and(|n| n.ids != prev.ids);
        let echo = |by: &str| by.is_empty() && rx.volume_sent.is_some_and(|t| t.elapsed() <= ECHO_WINDOW);
        let volume = pct.filter(|(p, by)| by != &me && rx.volume != Some(*p) && !echo(by)).map(|(p, _)| p);
        if let Some(p) = volume {
            rx.volume = Some(p);
        }
        // Активным стало другое устройство или активного не стало (телефон снял нас): при живой связи
        // это одно и то же, играть дальше незачем. Роль возвращаем только после обрыва связи.
        let lost = prev.active && !active;

        if let Some(p) = volume {
            self.set_device_volume(p as f32 / 100.0);
        }
        if self.remote.is_some() {
            // Управляем другим устройством: приёмник молчит, пока нас не выберут с телефона.
            if !take {
                return;
            }
            // Телефон выбрал компьютер: музыка играет здесь, а колонку, если она играет наше, останавливаем.
            self.pause_station_if_ours();
            let playing = self.station_playing();
            if let Some(rx) = self.receiver.as_mut() {
                rx.from_station = playing;
            }
            self.exit_remote(None);
        }
        if take {
            // Колонка ещё не ответила, а телефон уже выбрал компьютер: если она заиграет, её остановят.
            self.cancel_pending();
        }
        if lost {
            self.receiver_lost(true);
        } else if active && (queue_new || status_new || take) {
            self.phone_music |= phone_plays;
            self.receiver_apply(&st, at, queue_new || take, (entity_changed, ids_changed), progress_changed);
        }
    }

    /// Мы больше не активны: другое устройство забрало игру или телефон снял роль — пауза и ни слова
    /// серверу: общее состояние теперь чужое.
    fn receiver_lost(&mut self, pause: bool) {
        self.phone_music = false;
        if let Some(rx) = self.receiver.as_mut() {
            rx.synced = None;
            rx.intercepted = None;
            rx.claim = None;
            // Команда телефона так и не прозвучала: отсчёт не должен дождаться чужого Play.
            rx.timing = None;
        }
        self.cancel_receive();
        if pause && !self.paused {
            self.pause_local();
        }
    }

    fn receiver_apply(&mut self, st: &RemoteState, at: Instant, new_queue: bool, (entity_changed, ids_changed): (bool, bool), progress_changed: bool) {
        let Some(item) = st.current().filter(|i| i.track) else { return };
        let rx = self.receiver.as_ref();
        let synced = rx.and_then(|rx| rx.synced.as_deref()) == Some(item.id.as_str());
        // Музыку переводят с колонки: на сервере от неё один трек без списка. Если он наш, наша очередь
        // остаётся и заменяет эту заглушку, чтобы её увидел и телефон.
        let lone = new_queue && st.playing().is_some_and(|p| p.lone_track());
        let current = self.q.current.as_ref().is_some_and(|t| t.id == item.id);
        let same = current && (synced || lone);
        // Этот трек уже запрошен у API: пока ждём, кадры о нём старой музыкой не управляют
        // (пауза и перемотка учтутся при ответе); новую очередь запрашиваем заново.
        if !same && !new_queue && rx.is_some_and(|rx| rx.pending && rx.synced.as_deref() == Some(item.id.as_str())) {
            return;
        }
        if !same {
            // Телефон переключил трек внутри того же списка, а трек у нас уже есть: идём локально, без API.
            let pure = !entity_changed && !ids_changed;
            let known = lone || (pure && self.receiver.as_ref().is_some_and(|rx| rx.synced.is_some()));
            // Отсчёт до переключения: загруженный заранее трек заиграет прямо в нём.
            if let Some(rx) = self.receiver.as_mut() {
                rx.timing = (!st.paused).then(|| Timing { since: Instant::now(), queue: "своя", file: "?" });
            }
            if !(known && self.receiver_step_to(&item.id)) {
                self.receiver_start(st, at, false);
                return;
            }
            self.cancel_receive();
            self.cancel_handback();
            if let Some(rx) = self.receiver.as_mut() {
                rx.synced = Some(item.id.clone());
            }
        }
        let options = (
            match st.repeat.as_str() {
                "ONE" => Repeat::One,
                "ALL" => Repeat::All,
                _ => Repeat::Off,
            },
            st.shuffled,
        );
        // Тот же трек, но телефон прислал другой список: очередь вокруг него обновляется, трек не прерывается.
        let radio = st.entity_type == "RADIO";
        if new_queue && entity_changed && radio {
            // Другая станция при том же треке: источник и хвост проще взять заново с этого места.
            self.receiver_start(st, at, false);
            return;
        }
        let refresh = new_queue && (entity_changed || ids_changed) && !radio && !lone;
        if refresh {
            self.receiver_start(st, at, true);
        }
        let position_ms = st.position_ms(at.elapsed());
        // Пауза с телефона нужна и после неудачной загрузки: иначе следующее «Назад» заиграет само.
        if st.paused != self.standing() || (st.paused && !self.paused) {
            if st.paused {
                if let Some(rx) = self.receiver.as_mut() {
                    rx.timing = None;
                }
                self.pause_local();
            } else {
                self.resume();
                if self.loaded {
                    log("приёмник: играет через 0 мс (очередь своя, файл загружен, перемотка нет)");
                }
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
        // Повтор и порядок задаёт новая очередь; при паузе и перемотке они не трогаются.
        if new_queue && !refresh && !lone {
            self.apply_options(options);
        }
        if lone {
            self.cancel_receive();
            self.receiver_owns_queue();
        }
    }

    /// Очередь на сервере заменить своей: `synced` пуст — отчёт пошлёт её целиком.
    fn receiver_owns_queue(&mut self) {
        if let Some(rx) = self.receiver.as_mut() {
            rx.synced = None;
            rx.hold = false;
        }
        self.publish_soon();
    }

    /// Звук включился после команды телефона: одна строка в журнал, без названий и id.
    pub(super) fn receiver_sounding(&mut self, sought: bool) {
        let Some(t) = self.receiver.as_mut().and_then(|rx| rx.timing.take()) else { return };
        log(format!(
            "приёмник: играет через {} мс (очередь {}, файл {}, перемотка {})",
            t.since.elapsed().as_millis(),
            t.queue,
            t.file,
            if sought { "да" } else { "нет" }
        ));
    }

    /// Перейти на трек, который уже есть в очереди или истории: так же, как «дальше» и «назад» на месте.
    pub(super) fn receiver_step_to(&mut self, id: &str) -> bool {
        if self.q.current.as_ref().is_some_and(|t| t.id == id) {
            return false;
        }
        if let Some(i) = self.q.queue.iter().position(|t| t.id == id) {
            self.cmd(Cmd::Jump(i));
            return true;
        }
        if self.q.history.iter().any(|t| t.id == id) {
            self.end_current(Some("skip"), false, "back_skip");
            self.stop_audio();
            if self.q.go_back_to(id) {
                self.start_current();
                return true;
            }
        }
        false
    }

    fn apply_options(&mut self, (repeat, shuffle): (Repeat, bool)) {
        if repeat != self.q.repeat {
            self.cmd(Cmd::Repeat(repeat));
        }
        if shuffle != self.q.shuffle {
            self.cmd(Cmd::Shuffle(shuffle));
        }
    }

    /// Порядок воспроизведения телефона как id треков, начиная с текущего; пусто, если без перемешивания.
    fn phone_order(st: &RemoteState) -> Vec<String> {
        if !st.shuffled {
            return Vec::new();
        }
        let mut order: Vec<usize> = st.order.clone();
        if let Some(at) = order.iter().position(|i| Some(*i) == st.index) {
            order.rotate_left(at);
        }
        order.iter().filter_map(|i| st.items.get(*i)).filter(|i| i.track).map(|i| i.id.clone()).collect()
    }

    /// Хвост очереди — в порядке телефона, а не заново перемешанный.
    fn arrange_tail(&mut self, order: &[String]) {
        if order.is_empty() || !self.q.shuffle {
            return;
        }
        let at = |t: &crate::api::Track| order.iter().position(|i| *i == t.id).unwrap_or(usize::MAX);
        let mut v: Vec<_> = self.q.queue.drain(..).collect();
        v.sort_by_key(at);
        self.q.queue.extend(v);
    }

    /// Телефон прислал очередь или другой трек: начать с этого места. `refresh` — трек уже играет,
    /// нужна только очередь вокруг него.
    fn receiver_start(&mut self, st: &RemoteState, at: Instant, refresh: bool) {
        let Some(mut playing) = st.playing() else { return };
        playing.progress_ms = st.position_ms(at.elapsed());
        let lone = playing.lone_track();
        if let Some((track, kind, id)) = self.receiver.as_mut().and_then(|rx| rx.from_station.take()) {
            // Колонка знает, какая волна или список на ней играли, а сервер — нет.
            if lone && playing.track_id() == Some(track.as_str()) {
                (playing.entity_type, playing.entity_id) = (kind, id);
            }
        }
        let paused = st.paused;
        // Телефон прислал своё, пока ждали «продолжить здесь»: тот ответ его не перебьёт.
        self.cancel_handback();
        let options = (
            match st.repeat.as_str() {
                "ONE" => Repeat::One,
                "ALL" => Repeat::All,
                _ => Repeat::Off,
            },
            st.shuffled,
        );
        let Some(rx) = self.receiver.as_mut() else { return };
        rx.request += 1;
        let request = rx.request;
        rx.pending = true;
        rx.options = options;
        rx.lone = lone;
        rx.order = Self::phone_order(st);
        if !refresh && !paused {
            rx.timing = Some(Timing { since: Instant::now(), queue: "запрос к API", file: "?" });
        }
        if !refresh {
            rx.synced = st.current().map(|i| i.id.clone());
            rx.loading = true;
        }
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
                let _ = tx.send(Msg::Received { request, paused, refresh, res });
            });
        }
        if !refresh {
            self.sh().loading = true;
        }
    }

    pub(super) fn on_received(&mut self, request: u64, paused: bool, refresh: bool, res: crate::api::Res<Option<Resume>>) {
        let Some(rx) = self.receiver.as_mut().filter(|rx| rx.request == request) else { return };
        rx.pending = false;
        rx.loading = false;
        let (options, lone) = (rx.options, rx.lone);
        let order = std::mem::take(&mut rx.order);
        if self.remote.is_some() {
            return;
        }
        match res {
            // Пока ждали ответ, нас могли отпустить: тогда играть уже нечего.
            Ok(Some(mut r)) if self.receiver_active() => {
                let id = r.tracks.get(r.index).map(|t| t.id.clone());
                if refresh {
                    if self.q.current.as_ref().map(|t| &t.id) == id.as_ref() {
                        self.phone_music = true;
                        self.replace_queue(r);
                        self.apply_options(options);
                        self.arrange_tail(&order);
                    }
                    return;
                }
                // До `switch_to`: он закрывает играющее, а такой список потом не включится.
                if r.blocked() {
                    self.refuse_explicit();
                    if let Some(rx) = self.receiver.as_mut() {
                        rx.synced = None;
                        rx.hold = true;
                    }
                    return;
                }
                // Пока ждали ответ, телефон мог нажать паузу или перемотать: берём свежее из кадра.
                let mut paused = paused;
                if let Some(snap) = self.snap.as_ref().filter(|s| s.st.active.as_deref() == Some(self.remote_id.as_str()) && s.st.current().map(|i| &i.id) == id.as_ref()) {
                    paused = snap.st.paused;
                    r.position = snap.st.position_ms(snap.at.elapsed()) as f32 / 1000.0;
                }
                self.switch_to(r, paused);
                // Очередь принята от телефона: дальше неё колонке не передать.
                self.phone_music = true;
                if let Some(rx) = self.receiver.as_mut() {
                    rx.synced = id;
                    rx.hold = false;
                }
                self.apply_options(options);
                self.arrange_tail(&order);
                if lone {
                    self.receiver_owns_queue();
                }
            }
            res => {
                if refresh {
                    return;
                }
                self.sh().loading = self.awaits_load();
                // Свою старую очередь вместо присланной серверу не отдаём, пока человек сам не включит музыку.
                if let Some(rx) = self.receiver.as_mut() {
                    rx.synced = None;
                    rx.hold = true;
                }
                match res {
                    Err(e) => self.error(format!("Не удалось включить присланное: {e}")),
                    Ok(None) => log("приёмник: в присланной очереди нет трека"),
                    Ok(Some(_)) => {}
                }
            }
        }
    }

    /// Очередь вокруг играющего трека заменена присланной; сам трек не прерывается.
    fn replace_queue(&mut self, r: Resume) {
        self.q.replace_list(r.tracks, r.index);
        self.set_source(r.source);
        // Волна заказала порцию под прежнюю очередь: её ответ уже не нужен.
        self.wave.batch_gen += 1;
        self.prefetch = None;
        // Пока файл не открыт, идущая предзагрузка — это он сам (`start_current` ждёт её): забыть её
        // значит остаться без трека.
        if self.loaded {
            self.prefetching = None;
            self.prefetch_next();
        }
    }

    /// Раз в тик: конец окна после подключения, громкость и позиция.
    pub(super) fn receiver_tick(&mut self) {
        if self.receiver.is_none() || !self.online() {
            return;
        }
        if self.receiver.as_ref().is_some_and(|rx| rx.settle_until.is_some_and(|t| Instant::now() >= t)) {
            // Выбор компьютера внутри окна не теряем: сравниваем последний кадр с первым.
            if let Some(rx) = self.receiver.as_mut() {
                rx.settle_until = None;
            }
            self.on_receiver_frame();
        }
        // После возврата роли второй set в этот же тик не нужен.
        if !self.receiver_reclaim() {
            self.receiver_report(false);
        }
        self.receiver_volume();
    }

    /// Музыку забирает колонка: роль активного устройства освобождаем, но связь не рвём, чтобы компьютер
    /// остался в списке телефона. Дальше, пока управляем колонкой, в Ynison ничего не публикуется.
    pub(super) fn receiver_release(&mut self) {
        if !self.online() || !self.receiver_active() {
            return;
        }
        let me = self.remote_id.clone();
        if let Some((duration_ms, position_ms)) = self.q.current.as_ref().map(|t| (t.duration_ms, (self.local_position() * 1000.0) as u64)) {
            self.push_quiet(ynison::report_status(&me, true, position_ms, duration_ms));
        }
        self.push_quiet(ynison::set_active(&me, None));
        self.receiver_lost(false);
    }

    /// Связь моргнула, сервер снял активное устройство, а мы играем присланное: вернуть роль и состояние.
    fn receiver_reclaim(&mut self) -> bool {
        let free = self.snap.as_ref().is_some_and(|s| s.st.active.is_none());
        let Some(rx) = self.receiver.as_mut().filter(|rx| rx.reclaim && !rx.settling()) else { return false };
        rx.reclaim = false;
        if !free {
            // За окно подключения роль взяло другое устройство: как при обычной потере роли.
            if self.snap.as_ref().is_some_and(|s| s.st.active.as_deref().is_some_and(|a| a != self.remote_id)) {
                self.receiver_lost(true);
            }
            return false;
        }
        if self.remote.is_some() {
            return false;
        }
        let me = self.remote_id.clone();
        let Some((id, duration_ms)) = self.q.current.as_ref().map(|t| (t.id.clone(), t.duration_ms)) else { return false };
        let Some(now) = self.ynison_now() else { return false };
        let (paused, position_ms) = (self.standing(), (self.local_position() * 1000.0) as u64);
        let out = [
            self.report_queue(&me, &now, true),
            ynison::set_active(&me, Some(&me)),
            ynison::report_status(&me, paused, position_ms, duration_ms),
        ];
        if let Some(rx) = self.receiver.as_mut() {
            rx.claim = Some(Instant::now());
            rx.synced = Some(id.clone());
            rx.remember(paused, position_ms, duration_ms, Some(id));
        }
        for msg in out {
            self.push_quiet(msg);
        }
        true
    }

    /// Громкость этого компьютера: её показываем и здесь, и на телефоне.
    pub(super) fn device_volume(&self) -> f32 {
        self.system_volume.unwrap_or(self.volume)
    }

    /// Громкость сменил телефон. Системную ставит интерфейс: он следит и за клавишами.
    fn set_device_volume(&mut self, v: f32) {
        if self.system_volume.is_none() {
            self.cmd(Cmd::Volume(v));
            return;
        }
        self.system_volume = Some(v);
        let mut s = self.sh();
        let n = s.phone_volume.map_or(0, |(_, n)| n) + 1;
        s.phone_volume = Some((v, n));
    }

    fn receiver_volume(&mut self) {
        let volume = self.device_volume();
        let pct = (volume * 100.0).round() as u32;
        let me = self.remote_id.clone();
        let Some(rx) = self.receiver.as_mut().filter(|rx| !rx.settling()) else { return };
        if rx.volume.is_none_or(|v| v == pct) || rx.volume_at.elapsed() < VOLUME_EVERY {
            return;
        }
        rx.volume = Some(pct);
        rx.volume_at = Instant::now();
        rx.volume_sent = Some(Instant::now());
        let me_device = Device { id: me.clone(), volume_steps: 100, ..Default::default() };
        self.push_quiet(ynison::set_volume(&me, &me_device, volume));
    }

    /// Очередь для сервера: как `report_state`, но с настоящими повтором и порядком.
    fn report_queue(&self, me: &str, now: &ynison::Now, paused: bool) -> serde_json::Value {
        let repeat = match self.q.repeat {
            Repeat::Off => "NONE",
            Repeat::One => "ONE",
            Repeat::All => "ALL",
        };
        // Порядок воспроизведения: текущий, остаток очереди, потом всё сыгранное.
        let order = if self.q.shuffle && self.q.list.is_some() {
            let ids: Vec<&str> = now.tracks.iter().map(|t| t.id.as_str()).collect();
            play_order(&ids, now.index, self.q.queue.iter().map(|t| t.id.as_str()))
        } else {
            None
        };
        ynison::with_queue_options(ynison::report_state(me, now, paused), repeat, order.as_deref())
    }

    /// Сообщить серверу, что играет здесь. `refresh` — сообщить, даже если сервер уже знает.
    /// Активны мы: смену трека, паузу и перемотку. Активного нет или чужое стоит на паузе: включённое
    /// здесь делает нас активными, иначе только запись очереди. Чужое играет: ничего, его состояние не затираем.
    pub(super) fn receiver_report(&mut self, refresh: bool) {
        if self.remote.is_some() || !self.online() {
            return;
        }
        let me = self.remote_id.clone();
        let Some((active_id, other_paused)) = self.snap.as_ref().map(|s| (s.st.active.clone(), s.st.paused)) else { return };
        let (active, idle) = (active_id.as_deref() == Some(me.as_str()), active_id.is_none());
        let free = idle || (!active && other_paused);
        let Some((id, duration_ms)) = self.q.current.as_ref().map(|t| (t.id.clone(), t.duration_ms)) else { return };
        let (paused, loaded) = (self.standing(), self.loaded);
        let position_ms = (self.local_position() * 1000.0) as u64;
        let Some(rx) = self.receiver.as_mut().filter(|rx| !rx.pending && !rx.settling()) else { return };
        if paused {
            rx.intercepted = None;
        }
        // Очередь на сервере — наша, только если там сейчас тот же трек.
        let synced = rx.synced.as_deref() == Some(id.as_str()) && rx.known.as_ref().is_some_and(|k| k.id.as_deref() == Some(id.as_str()));
        let hold = rx.hold;
        let started = rx.started;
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
        let mut claim = false;
        if active && !synced {
            if hold {
                return;
            }
            // Трек сменился не по команде телефона (конец трека, «дальше» на компьютере): очередь двигает активное устройство.
            let Some(now) = self.ynison_now() else { return };
            out.push(self.report_queue(&me, &now, paused));
        } else if active {
            out.push(ynison::report_status(&me, paused, position_ms, duration_ms));
        } else if free && !paused && loaded && !intercepted && (idle || started) {
            let Some(now) = self.ynison_now() else { return };
            if idle {
                out.push(ynison::intercept_if_idle(self.report_queue(&me, &now, false)));
            } else {
                // Чужое устройство стоит на паузе, человек включил музыку здесь: берём роль явно.
                out.push(self.report_queue(&me, &now, true));
                out.push(ynison::set_active(&me, Some(&me)));
            }
            out.push(ynison::report_status(&me, false, position_ms, duration_ms));
            claim = true;
        } else if idle && paused && refresh {
            // Остановились: очередь остаётся в Ynison, чтобы продолжить с этого места.
            let Some(now) = self.ynison_now() else { return };
            out.push(self.report_queue(&me, &now, true));
        } else {
            return;
        }
        let Some(rx) = self.receiver.as_mut() else { return };
        rx.checked = Instant::now();
        if active || !paused {
            rx.synced = Some(id.clone());
        }
        if claim {
            rx.started = false;
            rx.intercepted = Some(id.clone());
            rx.claim = Some(Instant::now());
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
        let Some(rx) = self.receiver.as_mut().filter(|rx| rx.synced.as_deref() == Some(id.as_str()) && !rx.pending && !rx.settling()) else { return };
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
                    self.push_quiet(self.report_queue(&me, &now, true));
                }
            }
        }
        self.shutdown_link();
    }

    /// Закрыть соединение приёмника и дождаться закрытия: поток сперва дождётся ответа на последнее сообщение.
    pub(super) fn shutdown_link(&mut self) {
        if self.link.as_ref().is_some_and(|l| l.receiver) {
            if let Some(link) = self.link.take() {
                link.shutdown(LEAVE_WAIT);
            }
            self.snap = None;
        }
    }

    /// `Cmd::Receiver`: включить приёмник под этим именем или (`None`) выключить. Выключение музыку не останавливает.
    pub(super) fn set_receiver(&mut self, name: Option<String>) {
        match (name, self.receiver.as_mut()) {
            (Some(name), Some(rx)) if rx.name == name => return,
            (Some(name), Some(rx)) => {
                // Имя сервер запоминает при подключении: переименование — это переподключение.
                rx.name = name;
                self.reset_receiver();
                self.close_link();
            }
            (Some(name), None) => {
                // Новая попытка после переключения: прежний отказ токена уже не в счёт.
                self.link_refused = false;
                self.receiver = Some(Receiver::new(name));
            }
            (None, None) => return,
            (None, Some(_)) => {
                self.cancel_receive();
                self.receiver = None;
                self.phone_music = false;
            }
        }
        // Соединение меняет вид: пульт при этом остался бы без состояния.
        if self.remote.is_some() && !self.station_mode() {
            self.exit_remote(None);
        }
        self.update_link();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_forgets_our_own_role_request() {
        let mut rx = Receiver::new("x".into());
        rx.claim = Some(Instant::now());
        rx.intercepted = Some("2".into());
        rx.offline();
        assert!(rx.claim.is_none() && rx.intercepted.is_none());
    }

    #[test]
    fn play_order_is_an_exact_permutation_even_with_repeated_tracks() {
        // «a» дважды в списке: каждому повтору свой индекс.
        let ids = ["a", "b", "a", "c"];
        let order = play_order(&ids, 1, ["a", "a", "c"].into_iter()).unwrap();
        assert_eq!(order, [1, 0, 2, 3]);
        // В очереди лишнее, которого нет в списке: пропускается, длина прежняя.
        assert_eq!(play_order(&ids, 0, ["x", "c", "c"].into_iter()).unwrap(), [0, 3, 1, 2]);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, [0, 1, 2, 3]);
        assert!(play_order(&ids, 9, std::iter::empty()).is_none());
    }
}
