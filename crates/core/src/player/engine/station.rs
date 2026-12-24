//! Колонки Яндекса как второй вид цели пульта: список в меню «Играть на устройстве», передача
//! музыки и управление по состоянию, которое колонка присылает сама. Вид в интерфейсе тот же, что
//! у устройств Ynison (`control.rs`): состояние колонки переводится в `RemoteState`, дальше работает
//! общий `Control::show`. Колонка сама качает музыку из Яндекса; мы только говорим ей, что играть.
//!
//! Защита от зацикливания «телефон → компьютер → колонка»:
//! * пока музыкой здесь управляет телефон, колонке она не передаётся (`phone_music`, проверка в `take_station`);
//!   телефон ушёл или человек сам нажал Play здесь — музыка снова своя;
//! * отдав музыку, роль активного устройства в Ynison освобождаем (`receiver_release`), а пока
//!   управляем колонкой, туда не публикуемся (`receiver_report` и `publish` молчат при `remote`);
//! * телефон выбрал компьютер — режим колонки закрывается (`pause_station_if_ours`);
//! * колонка включается только командой человека: `take_station`, `station_play_list`, `station_wave`;
//! * чужую музыку колонки только показываем (`Mode::ours`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::glagol::{Frame, Station};
use crate::api::ynison::{self, Device, DeviceKind, Playing, RemoteState};
use crate::api::{Res, Track};
use crate::config::log;
use crate::player::station::{self as link, Event, Link};
use crate::player::wave_session::entity_of;
use crate::player::{Cmd, RemoteDevice, Source, PHONE_MUSIC, STATION_PREFIX};
#[cfg(not(test))]
use crate::player::Msg;

use super::control::{Control, Snap};
use super::Engine;

pub(super) use crate::api::glagol as g;

/// Сколько ждать, пока колонка покажет наш трек.
const HANDOVER_WAIT: Duration = Duration::from_secs(15);
/// Колонка держит наш трек на паузе дольше этого после команды — просим её продолжить.
const NUDGE_AFTER: Duration = Duration::from_secs(3);
/// Перематывать колонку на наше место, только если оно дальше этого.
const SEEK_FROM_MS: u64 = 2000;
/// Кадр, пришедший так скоро после нашей команды и ей противоречащий, — ещё старое состояние.
const COMMAND_ECHO: Duration = Duration::from_secs(1);
/// Столько после нашего запуска смена списка на колонке считается нашей, а не чужой.
const OWN_WINDOW: Duration = Duration::from_secs(15);
/// Перемотка меньше этого от нашей позиции — совпадение.
const SEEK_TOLERANCE_MS: u64 = 2500;

/// Что мы послали колонке: по этому узнаём устаревший кадр.
pub(super) enum Sent {
    Pause,
    Resume,
    Seek(u64),
    Volume(f32),
    /// Другой трек (дальше, назад, новый список); внутри — трек, который играл.
    Switch(String),
}

impl Sent {
    fn contradicts(&self, f: &Frame) -> bool {
        match self {
            Sent::Pause => f.playing,
            Sent::Resume => !f.playing,
            Sent::Seek(ms) => f.progress_ms.abs_diff(*ms) > SEEK_TOLERANCE_MS,
            Sent::Volume(v) => (f.volume - v).abs() > 0.03,
            Sent::Switch(from) => &f.track_id == from,
        }
    }
}

/// Колонка, которой управляем.
pub(super) struct Mode {
    link: Link,
    name: String,
    /// Состояние колонки в виде состояния Ynison: его показывает общий `Control::show`.
    pub snap: Option<Snap>,
    frame: Option<Frame>,
    online: bool,
    /// Играет то, что включили мы (или список, который мы начали); иначе чужое, его только показываем.
    ours: bool,
    started: Instant,
    entity: (String, String),
    sent: Vec<(Instant, Sent)>,
}

impl Mode {
    fn new(link: Link, name: String, ours: bool) -> Self {
        Self { link, name, snap: None, frame: None, online: true, ours, started: Instant::now(), entity: Default::default(), sent: Vec::new() }
    }
}

/// Колонка выбрана, команда ей ушла, но наш звук ещё идёт: останавливаем его, только когда колонка покажет наш трек.
pub(super) struct Pending {
    link: Link,
    station: Station,
    /// Наш трек; `None` — у нас ничего нет, колонку только берём под управление.
    track: Option<String>,
    pub deadline: Instant,
    since: Instant,
    nudged: bool,
    /// Человек передумал: если колонка всё же заиграет наше, её ставят на паузу.
    cancelled: bool,
}

/// Состояние колонки для общего вида пульта: «очередь» из предыдущего, текущего и следующего трека.
fn synth(id: &str, name: &str, f: &Frame) -> Option<RemoteState> {
    let item = |id: &str, title: &str| json!({ "playable_id": id, "playable_type": "TRACK", "title": title });
    let mut list = Vec::new();
    let mut index = 0;
    if !f.track_id.is_empty() {
        if let Some(prev) = f.prev.as_deref().filter(|p| !p.is_empty()) {
            list.push(item(prev, ""));
            index = 1;
        }
        list.push(item(&f.track_id, &f.title));
        if let Some(next) = f.next.as_deref().filter(|n| !n.is_empty()) {
            list.push(item(next, ""));
        }
    }
    let state = json!({
        "player_state": {
            "status": { "paused": !f.playing, "progress_ms": f.progress_ms, "duration_ms": f.duration_ms, "playback_speed": 1.0 },
            "player_queue": { "entity_type": f.entity_type, "entity_id": f.entity_id, "current_playable_index": index, "playable_list": list },
        },
        "devices": [{
            "info": { "device_id": id, "title": name, "type": "SMART_SPEAKER" },
            "capabilities": { "can_be_player": true, "volume_granularity": 100 },
            "volume_info": { "volume": f.volume },
        }],
        "active_device_id_optional": id,
    });
    ynison::parse_state(&state, &[])
}

/// Команда «включить трек этого источника»; список без id или такой, что колонке не передать, — отдельный трек.
fn start_command(source: &Source, uid: &str, track: &str) -> Option<Value> {
    let (entity_type, entity_id) = entity_of(source, uid);
    (!entity_id.is_empty())
        .then(|| g::play(entity_type, &entity_id, Some(track)))
        .flatten()
        .or_else(|| g::play("VARIOUS", "", Some(track)))
}

/// Какие колонки отвечают в этой сети: каждая проверяется отдельным потоком, вместе не дольше одной проверки.
#[cfg(not(test))]
fn list_stations(token: &str) -> Res<Vec<(Station, bool)>> {
    let list = g::stations(token)?;
    Ok(std::thread::scope(|scope| {
        let checks: Vec<_> = list.iter().map(|s| scope.spawn(move || g::reachable(s))).collect();
        list.iter().cloned().zip(checks).map(|(s, check)| (s, check.join().unwrap_or(false))).collect()
    }))
}

impl Engine {
    pub(super) fn station_mode(&self) -> bool {
        self.remote.as_ref().is_some_and(|c| c.station.is_some())
    }

    fn mode(&self) -> Option<&Mode> {
        self.remote.as_ref()?.station.as_ref()
    }

    fn mode_mut(&mut self) -> Option<&mut Mode> {
        self.remote.as_mut()?.station.as_mut()
    }

    /// Музыка у нас своя: человек запустил её здесь, хотя бы кнопкой Play (в режиме пульта это команда устройству).
    pub(super) fn note_origin(&mut self, c: &Cmd) {
        let here = self.remote.is_none() && self.starts_here(c);
        // Волна закрывает пульт и играет здесь, на какое бы устройство он ни был направлен.
        if here || matches!(c, Cmd::Wave(_) | Cmd::TuneWave(_)) {
            self.phone_music = false;
        }
    }

    /// `Cmd::Speakers`: токен колонок. Без него соединения закрываются, колонка играет дальше.
    pub(super) fn set_speakers(&mut self, token: Option<String>) {
        self.speakers = token;
        if self.speakers.is_none() {
            self.stations.clear();
            self.pending = None;
            if self.station_mode() {
                self.exit_remote(None);
            }
            self.refresh_devices();
        } else if self.devices_open {
            self.fetch_stations();
        }
    }

    /// Колонки аккаунта и отвечает ли каждая: в отдельном потоке, итог — `Msg::Stations`.
    pub(super) fn fetch_stations(&mut self) {
        let Some(token) = self.speakers.clone() else { return };
        if self.stations_fetching {
            return;
        }
        self.stations_fetching = true;
        #[cfg(test)]
        {
            self.stations_asked += 1;
            let _ = token;
        }
        #[cfg(not(test))]
        {
            let tx = self.tx.clone();
            let spawned = std::thread::Builder::new().name("stations".into()).spawn(move || {
                let _ = tx.send(Msg::Stations(list_stations(&token)));
            });
            if spawned.is_err() {
                self.stations_fetching = false;
            }
        }
    }

    pub(super) fn on_stations(&mut self, res: Res<Vec<(Station, bool)>>) {
        self.stations_fetching = false;
        match res {
            // Закрыли колонки, пока шёл запрос: список уже не нужен.
            Ok(_) if self.speakers.is_none() => {}
            Ok(list) => {
                self.stations = list;
                self.refresh_devices();
            }
            Err(e) if e == g::DENIED => self.error("Яндекс не пустил к колонкам: подключите их заново"),
            // Остальные устройства в списке от этого не страдают.
            Err(e) => log(format!("колонки: список не получен: {e}")),
        }
    }

    /// Колонки в виде строк списка устройств: id с префиксом, чтобы не спутать с Ynison.
    pub(super) fn station_devices(&self) -> impl Iterator<Item = Device> + '_ {
        self.stations.iter().map(|(s, reachable)| Device {
            id: format!("{STATION_PREFIX}{}", s.id),
            title: s.name.clone(),
            kind: DeviceKind::Speaker,
            can_play: true,
            offline: !reachable,
            volume: 0.0,
            volume_steps: 100,
        })
    }

    /// Устройства для списка: общее состояние Ynison и колонки вместе, пока список открыт или чем-то управляем.
    pub(super) fn refresh_devices(&mut self) {
        let shown = self.devices_open || self.remote.is_some();
        let mut list: Vec<Device> = Vec::new();
        if shown {
            if let Some(snap) = &self.snap {
                list.extend(snap.st.devices.iter().cloned());
            }
            list.extend(self.station_devices());
        }
        let mut s = self.sh();
        if s.devices[..] != list[..] {
            s.devices = Arc::from(list);
        }
    }

    fn open_station_link(&mut self, token: String, station: Station) -> Link {
        self.station_seq += 1;
        let id = self.station_seq;
        #[cfg(test)]
        {
            // Настоящее соединение в тестах не открывается; ссылка на `open` не даёт ей считаться лишней.
            let _: fn(u64, String, Station, std::sync::mpsc::Sender<crate::player::Msg>) -> Link = link::open;
            let _ = (token, station);
            let (link, sent) = Link::detached(id);
            self.station_sent = Some(sent);
            link
        }
        #[cfg(not(test))]
        link::open(id, token, station, self.tx.clone())
    }

    /// Человек выбрал колонку («Играть на устройстве»).
    pub(super) fn take_station(&mut self, sid: String) {
        if self.remote.is_some() {
            self.error("Сначала верните игру на этот компьютер");
            return;
        }
        // Музыка с телефона колонке не передаётся: получилось бы «телефон → компьютер → колонка».
        if self.phone_music {
            self.error(PHONE_MUSIC);
            return;
        }
        let Some(token) = self.speakers.clone() else {
            self.error("Колонки Яндекса не подключены");
            return;
        };
        let Some((station, reachable)) = self.stations.iter().find(|(s, _)| s.id == sid).cloned() else {
            self.error("Колонка пропала из списка");
            return;
        };
        if !reachable {
            self.error(format!("«{}» сейчас недоступна", station.name));
            return;
        }
        let local = self.q.current.as_ref().map(|t| t.id.clone());
        let play = match &local {
            Some(id) => match start_command(&self.q.source, &self.uid, id) {
                Some(cmd) => Some(cmd),
                None => {
                    self.error("Колонке этот трек не передать");
                    return;
                }
            },
            None => None,
        };
        if let Some(p) = self.pending.as_mut().filter(|p| p.station.id == sid && p.track == local) {
            // Та же колонка и тот же трек: команда уже ушла, ждём её дальше.
            p.cancelled = false;
            return;
        }
        // Выбрали другую колонку: прежняя уже получила команду играть, останавливаем её.
        if let Some(p) = self.pending.take().filter(|p| p.station.id != sid && p.track.is_some()) {
            p.link.send(g::pause());
        }
        let link = self.open_station_link(token, station.clone());
        if let Some(cmd) = play {
            link.send(cmd);
        }
        self.pending = Some(Pending { link, station, track: local, deadline: Instant::now() + HANDOVER_WAIT, since: Instant::now(), nudged: false, cancelled: false });
    }

    /// Человек передумал, пока колонка не ответила: если она всё же заиграет наше, её остановят.
    pub(super) fn cancel_pending(&mut self) {
        if let Some(p) = self.pending.as_mut() {
            p.cancelled = true;
        }
    }

    /// Срок ожидания колонки вышел.
    pub(super) fn check_pending(&mut self) {
        if !self.pending.as_ref().is_some_and(|p| Instant::now() >= p.deadline) {
            return;
        }
        let Some(p) = self.pending.take() else { return };
        if !p.cancelled {
            self.error(format!("«{}» не ответила", p.station.name));
        }
    }

    pub(super) fn on_station_event(&mut self, link: u64, event: Event) {
        if self.pending.as_ref().is_some_and(|p| p.link.id == link) {
            self.on_pending_event(event);
        } else if self.mode().is_some_and(|m| m.link.id == link) {
            self.on_mode_event(event);
        }
    }

    fn on_pending_event(&mut self, event: Event) {
        match event {
            Event::State(frame) => {
                let Some(p) = self.pending.as_ref() else { return };
                let (track, name, cancelled) = (p.track.clone(), p.station.name.clone(), p.cancelled);
                if track.is_none() && frame.track_id.is_empty() {
                    self.pending = None;
                    self.error(format!("На «{name}» ничего не играет"));
                    return;
                }
                // Пока колонка показывает своё, наш звук идёт как шёл.
                if track.as_ref().is_some_and(|id| frame.track_id != *id) {
                    return;
                }
                let ours_now = track.as_ref().is_none_or(|id| self.q.current.as_ref().map(|t| &t.id) == Some(id));
                // Пока ждали, музыку сюда прислал телефон: дальше на колонку она не идёт.
                if cancelled || !ours_now || self.phone_music {
                    // Колонка заиграла то, что мы включили и от чего уже отказались: останавливаем её.
                    // Без нашего трека мы ничего не включали, её музыка не наша.
                    if let Some(p) = self.pending.take().filter(|p| p.track.is_some()) {
                        p.link.send(g::pause());
                    }
                    return;
                }
                // Сначала колонка показывает трек без звука и длительности, играет примерно через секунду:
                // до этого наш звук идёт, а перемотка пропала бы.
                if track.is_some() && !frame.playing {
                    if let Some(p) = self.pending.as_mut().filter(|p| !p.nudged && frame.duration_ms > 0 && p.since.elapsed() > NUDGE_AFTER) {
                        p.nudged = true;
                        p.link.send(g::resume());
                    }
                    return;
                }
                self.finish_pending(*frame);
            }
            Event::Offline => {}
            Event::Gone(why) => {
                self.pending = None;
                self.error(why);
            }
            Event::Rejected(why) => {
                self.pending = None;
                self.error(format!("Колонка не приняла команду: {why}"));
            }
        }
    }

    /// Колонка показала наш трек (или первый кадр при простом взятии управления): теперь остановить свой звук.
    fn finish_pending(&mut self, frame: Frame) {
        let Some(p) = self.pending.take() else { return };
        let handed = p.track.is_some();
        let position_ms = (self.local_position() * 1000.0) as u64;
        self.pause_local();
        self.cancel_receive();
        // Роль активного устройства в Ynison больше не наша: колонка играет, мы — пульт.
        self.receiver_release();
        let format = std::mem::take(&mut self.sh().format);
        let id = format!("{STATION_PREFIX}{}", p.station.id);
        let name = p.station.name;
        self.remote = Some(Control::new(id.clone(), name.clone(), format, Some(Mode::new(p.link, name.clone(), handed))));
        self.ynison_due = None;
        {
            let mut s = self.sh();
            s.remote = Some(RemoteDevice { id, title: name });
            s.station_offline = false;
        }
        // Ynison этому режиму не нужен: соединение открыто, только если оно нужно приёмнику или списку.
        self.update_link();
        self.apply_frame(frame);
        if handed && position_ms > SEEK_FROM_MS {
            self.station_push(g::seek(position_ms as f32 / 1000.0), Sent::Seek(position_ms));
            self.patch_station_progress(position_ms);
        }
        self.fetch_remote_tracks();
    }

    fn patch_station_progress(&mut self, ms: u64) {
        if let Some(snap) = self.mode_mut().and_then(|m| m.snap.as_mut()) {
            snap.st.progress_ms = ms;
            snap.at = Instant::now();
        }
    }

    fn on_mode_event(&mut self, event: Event) {
        match event {
            Event::State(frame) => {
                self.apply_frame(*frame);
                self.fetch_remote_tracks();
            }
            Event::Offline => {
                if let Some(m) = self.mode_mut() {
                    m.online = false;
                }
                self.shared.lock().unwrap().station_offline = true;
            }
            Event::Gone(why) => self.exit_remote(Some(why)),
            Event::Rejected(why) => self.error(format!("Колонка не приняла команду: {why}")),
        }
    }

    /// Новый кадр колонки → состояние для показа. Кадр, пришедший сразу после нашей команды и ей
    /// противоречащий, — это ещё старое состояние: показанное после команды он не затирает.
    fn apply_frame(&mut self, frame: Frame) {
        let Some(ctl) = self.remote.as_mut() else { return };
        let (id, Some(m)) = (ctl.id.as_str(), ctl.station.as_mut()) else { return };
        m.online = true;
        self.shared.lock().unwrap().station_offline = false;
        m.sent.retain(|(at, _)| at.elapsed() < COMMAND_ECHO);
        if m.sent.iter().any(|(_, sent)| sent.contradicts(&frame)) {
            return;
        }
        // Список сменился не по нашей команде (голос, телефон): колонка играет чужое, мы его только показываем.
        let entity = (frame.entity_type.clone(), frame.entity_id.clone());
        // После отдельного трека колонка сама включает похожее на него: это продолжение нашего запуска.
        let similar = m.entity.0 == "VARIOUS" && entity.0 == "RADIO" && entity.1.strip_prefix("track:") == Some(m.entity.1.as_str());
        if m.frame.is_some() && entity != m.entity && !similar && m.started.elapsed() > OWN_WINDOW {
            m.ours = false;
        }
        m.entity = entity;
        m.snap = synth(id, &m.name, &frame).map(|st| Snap { st, at: Instant::now() });
        m.frame = Some(frame);
    }

    /// Послать команду колонке; без живой связи — ошибка: устаревшие команды потом не шлём.
    pub(super) fn station_push(&mut self, cmd: Value, sent: Sent) -> bool {
        let Some(m) = self.mode_mut() else { return false };
        if !m.online {
            self.error("Нет связи с колонкой");
            return false;
        }
        m.link.send(cmd);
        m.sent.push((Instant::now(), sent));
        if m.sent.len() > 8 {
            m.sent.remove(0);
        }
        true
    }

    /// Человек запустил список: колонка играет его с выбранного трека.
    pub(super) fn station_play_list(&mut self, source: Source, tracks: Vec<Track>, start: usize) {
        if tracks.is_empty() || self.live().is_none() {
            return;
        }
        let track = &tracks[start.min(tracks.len() - 1)];
        let Some(cmd) = start_command(&source, &self.uid, &track.id) else {
            self.error("Колонке этот список не передать");
            return;
        };
        self.station_start(cmd);
    }

    /// Волна на колонке: станция играет на ней, подбор треков идёт у Яндекса.
    pub(super) fn station_wave(&mut self, source: Source) {
        if self.live().is_none() {
            return;
        }
        let (entity_type, entity_id) = entity_of(&source, &self.uid);
        match g::play(entity_type, &entity_id, None) {
            Some(cmd) => self.station_start(cmd),
            None => self.error("Колонке эту станцию не передать"),
        }
    }

    fn station_start(&mut self, cmd: Value) {
        let from = self.mode().and_then(|m| m.frame.as_ref()).map(|f| f.track_id.clone()).unwrap_or_default();
        if self.station_push(cmd, Sent::Switch(from)) {
            if let Some(m) = self.mode_mut() {
                m.ours = true;
                m.started = Instant::now();
            }
        }
    }

    /// Трек, тип и id волны на колонке; `None`, если на ней не волна. Список колонки сюда не годится:
    /// телефон присылает от него один трек, и тот играл бы по кругу.
    pub(super) fn station_playing(&self) -> Option<(String, String, String)> {
        let f = self.mode()?.frame.as_ref()?;
        (!f.entity_id.is_empty() && f.entity_type == "RADIO").then(|| (f.track_id.clone(), f.entity_type.clone(), f.entity_id.clone()))
    }

    /// Телефон выбрал компьютер: колонка получает паузу, если играет то, что включили мы. Чужую музыку не трогаем.
    pub(super) fn pause_station_if_ours(&mut self) {
        if let Some(m) = self.mode().filter(|m| m.ours && m.online) {
            m.link.send(g::pause());
        }
    }

    /// «Этот компьютер»: пауза на колонке, у нас продолжается её трек с её места. Наша очередь осталась:
    /// трек колонки есть в ней или в истории — переходим к нему здесь, иначе просим его у API.
    pub(super) fn station_hand_back(&mut self) {
        let shown = self.mode().and_then(|m| Some((m.frame.clone()?, m.snap.as_ref()?)));
        let Some((frame, position_ms)) = shown.map(|(f, snap)| (f, snap.st.position_ms(snap.at.elapsed()))) else {
            self.exit_remote(None);
            return;
        };
        if frame.playing {
            self.station_push(g::pause(), Sent::Pause);
        }
        self.exit_remote(None);
        let id = frame.track_id.clone();
        if id.is_empty() {
            return;
        }
        // Человек сам вернул музыку сюда: она своя.
        self.receiver_user_started();
        let seconds = position_ms as f32 / 1000.0;
        self.resume_at = Some((id.clone(), seconds));
        if self.q.current.as_ref().is_some_and(|t| t.id == id) {
            let was_loaded = self.loaded;
            self.resume();
            if was_loaded {
                self.cmd(Cmd::Seek(seconds));
            }
        } else if self.receiver_step_to(&id) {
            self.resume();
        } else {
            self.resume_at = None;
            // Всего списка колонка не присылает, а из пары треков он играл бы по кругу: берём один трек, дальше волна по нему.
            let playing = if frame.entity_type == "RADIO" {
                let track_ids = std::iter::once(id).chain(frame.next.clone().filter(|n| !n.is_empty())).collect();
                Playing { entity_type: frame.entity_type, entity_id: frame.entity_id, track_ids, index: 0, progress_ms: position_ms }
            } else {
                Playing { entity_type: "VARIOUS".into(), entity_id: String::new(), track_ids: vec![id], index: 0, progress_ms: position_ms }
            };
            self.ask_handback(playing);
        }
    }

    /// Закрыть соединение с колонкой, не трогая её музыку.
    pub(super) fn drop_station(&mut self) {
        if let Some(ctl) = self.remote.as_mut() {
            ctl.station = None;
        }
    }
}

#[cfg(test)]
impl Pending {
    pub(super) fn age(&mut self, by: Duration) {
        self.since -= by;
    }
}

#[cfg(test)]
impl Engine {
    /// Тест: колонка играет то, что включили мы?
    pub(super) fn station_ours(&self) -> Option<bool> {
        self.mode().map(|m| m.ours)
    }

    /// Тест: прошло `by` с последней команды колонке, её запуска и последнего кадра.
    pub(super) fn age_station(&mut self, by: Duration) {
        if let Some(m) = self.mode_mut() {
            m.started -= by;
            for (at, _) in &mut m.sent {
                *at -= by;
            }
            if let Some(snap) = m.snap.as_mut() {
                snap.at -= by;
            }
        }
    }
}
