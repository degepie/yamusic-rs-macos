//! Движок воспроизведения: очередь, сессия волны, предзагрузка и аудиопоток.

mod engine;
mod queue;
mod remote;
mod station;
pub mod trailer;
mod wave_session;

use crate::api::{Account, Batch, Res, Track, WAVE};
use crate::audio::decode::Decoded;
use crate::audio::eq::EqParams;
use crate::audio::stream::Buf;
use std::collections::HashSet;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use engine::Engine;
use wave_session::Resume;

pub use crate::api::ynison::{Device, DeviceKind};

#[derive(Clone, PartialEq, Default, Debug)]
pub enum Status {
    #[default]
    LoggedOut,
    Connecting,
    Ready,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ListKind {
    Playlist,
    Album,
    Artist,
    Likes,
    Tracks,
}

/// Что сейчас играет.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Source {
    #[default]
    Wave,
    /// Волна по станции: `artist:ID`, `track:ID`, `album:ID`, `playlist:UID_KIND`.
    Seed { station: String, header: String, title: String },
    List { kind: ListKind, id: String, title: String },
}

impl Source {
    pub fn station(&self) -> Option<&str> {
        match self {
            Source::Wave => Some(WAVE),
            Source::Seed { station, .. } => Some(station),
            Source::List { .. } => None,
        }
    }
}

/// Что играть, когда список закончится.
#[derive(Clone, Debug)]
pub enum After {
    Loop,
    Wave(Source),
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Default)]
pub struct Shared {
    pub status: Status,
    pub uid: String,
    pub login: String,
    pub has_plus: bool,
    pub track: Option<Track>,
    pub source: Source,
    /// Ближайшие треки очереди; Arc — копия Shared не клонирует их.
    pub upcoming: Arc<[Track]>,
    pub playing: bool,
    /// Пауза по воле слушателя, а не ожидание следующего трека.
    pub paused: bool,
    pub likes_revision: i32,
    /// Текущий трек в «Не нравится».
    pub disliked: bool,
    pub loading: bool,
    pub position: f32,
    pub(super) track_generation: u64,
    pub(super) seek_request: u64,
    pub duration: f32,
    pub volume: f32,
    pub repeat: Repeat,
    pub shuffle: bool,
    pub error: Option<(String, Instant)>,
    /// Трек продолжен с того места, где его оставили в прошлый раз: плеер виден сразу, на паузе.
    pub resumed: bool,
    /// Формат играющего файла: «MP3 320», «AAC».
    pub format: String,
    /// Сколько прослушиваний принял сервер: по нему обновляется история.
    pub plays_sent: u64,
    /// Устройства для списка: заполняется, пока он открыт (`Cmd::Devices`), потом пусто.
    pub devices: Arc<[Device]>,
    /// Устройство, которым управляем: track, playing, position, upcoming и volume тогда его.
    pub remote: Option<RemoteDevice>,
    /// Что на нём играет: альбом, волна… `None` — ещё не ответило. Свой `source` при этом не меняется.
    pub remote_source: Option<Source>,
    pub remote_link: RemoteLink,
    /// Связь с колонкой, которой управляем, оборвалась (у устройств Ynison это `remote_link`).
    pub station_offline: bool,
    /// Музыкой здесь управляет телефон: на колонку её передавать нельзя, иначе получится
    /// «телефон → компьютер → колонка».
    pub phone_music: bool,
    /// Уровень, который телефон просит поставить системе (`Cmd::SystemVolume`), и номер просьбы.
    pub phone_volume: Option<(f32, u64)>,
    /// `volume` — громкость системы, одна на плеер, клавиши и телефон. В настройки её не пишем.
    pub shared_volume: bool,
}

impl Shared {
    /// Связь с устройством, которым управляем, оборвалась и восстанавливается.
    pub fn remote_retrying(&self) -> bool {
        match &self.remote {
            Some(r) if r.is_station() => self.station_offline,
            Some(_) => self.remote_link == RemoteLink::Retrying,
            None => false,
        }
    }
}

/// Колонки Яндекса в списке устройств отличаются от устройств Ynison этим началом id.
pub const STATION_PREFIX: &str = "station:";
/// Почему колонку сейчас нельзя выбрать и что с этим сделать.
pub const PHONE_MUSIC: &str = "Музыкой управляет телефон. Нажмите здесь паузу, потом Play, и колонку можно будет выбрать";

/// Устройство, которое сейчас играет по нашей команде.
#[derive(Clone, PartialEq, Debug)]
pub struct RemoteDevice {
    pub id: String,
    pub title: String,
}

impl RemoteDevice {
    pub fn is_station(&self) -> bool {
        self.id.starts_with(STATION_PREFIX)
    }
}

/// Соединение пульта. Постоянного соединения нет: `Off`, пока список устройств закрыт
/// и ничем не управляем.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum RemoteLink {
    #[default]
    Off,
    Connecting,
    Online,
    /// Связь оборвалась, идёт переподключение.
    Retrying,
}

/// Как положение ползунка громкости переводится в усиление.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Loudness {
    Square,
    /// 50 дБ на всю шкалу: каждый шаг ползунка на слух одинаковый (#44).
    Decibels,
}

pub enum Cmd {
    Login(String),
    Logout,
    PlayPause,
    /// Снять с паузы (если уже играет — ничего не делать).
    Resume,
    Next,
    Prev,
    Seek(f32),
    Volume(f32),
    /// Громкость системы: она заменяет громкость плеера, сам он играет в полную. `None` — у выхода её нет
    /// или приложение ею не управляет, тогда громкость у плеера своя.
    SystemVolume(Option<f32>),
    Loudness(Loudness),
    LikeTrack(Track, Option<LikeCompleted>),
    Dislike(Option<LikeCompleted>),
    /// Дизлайк трека из меню или снять его, если уже стоит; трек не пропускается.
    DislikeTrack(Track, Option<LikeCompleted>),
    Wave(Source),
    /// Заново начать «Мою волну» с настройками (seeds `setting…`).
    TuneWave(Vec<String>),
    PlayList { source: Source, tracks: Vec<Track>, start: usize, after: After },
    /// Перейти к треку из очереди (индекс в `upcoming`).
    Jump(usize),
    Repeat(Repeat),
    Shuffle(bool),
    /// «Играть следующим» (`next`) или «Добавить в конец очереди».
    Enqueue { tracks: Vec<Track>, next: bool },
    /// Переключатель «Треки 18+».
    AllowExplicit(bool),
    /// Сколько треки перетекают друг в друга; ноль — без кроссфейда.
    Crossfade(Duration),
    /// Приёмник: имя, под которым компьютер виден другим устройствам; `None` — выключен.
    Receiver(Option<String>),
    /// Токен колонок Яндекса (право `quasar:glagol`); `None` — не подключены или отключены.
    Speakers(Option<String>),
    /// Список устройств открыт или закрыт: открытым держит соединение с Ynison.
    Devices(bool),
    /// Играть на устройстве с этим id или (`None`) вернуть игру сюда.
    PlayOn(Option<String>),
    /// Приложение закрывается: записать в Ynison, где остановились, и ответить.
    Leave(Sender<()>),
}

#[derive(Clone, PartialEq, Eq)]
struct PrefetchKey {
    id: String,
    quality: u8,
}

impl PrefetchKey {
    fn current(id: &str) -> Self {
        Self { id: id.to_owned(), quality: crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed) }
    }

    fn matches(&self, id: &str) -> bool {
        self.id == id && self.quality == crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed)
    }
}

type Audio = (Arc<Buf>, Decoded, String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reaction {
    Like,
    Dislike,
}

impl Reaction {
    fn applied(self, saved: Option<Self>, remove: bool) -> Option<Self> {
        if remove { saved.filter(|old| *old != self) } else { Some(self) }
    }
}

// Крупнее всех команда с треком; сообщения редкие, лишняя куча ради них не нужна.
#[allow(clippy::large_enum_variant)]
enum Msg {
    Cmd(Cmd),
    Seek { seconds: f32, track_generation: u64, request: u64 },
    /// Номер входа, при котором запрошен, и ответ.
    Account(u64, Res<Account>),
    Likes(String, Res<Vec<String>>),
    Dislikes(String, Res<Vec<String>>),
    ReactionFinished { uid: String, id: String, seq: u64, kind: Reaction, remove: bool, result: Res<()> },
    Batch { res: Res<Batch>, replace: bool, gen: u64 },
    Audio { gen: u64, res: Res<Audio> },
    Prefetch { request: u64, key: PrefetchKey, res: Res<Audio> },
    Resume(u64, Res<Option<Resume>>),
    PlaySent,
    Remote { link: u64, event: remote::Event },
    /// От колонки, которой управляем.
    Station { link: u64, event: station::Event },
    /// Колонки аккаунта и отвечает ли каждая в этой сети.
    Stations(Res<Vec<(crate::api::glagol::Station, bool)>>),
    /// Метаданные треков очереди чужого устройства.
    RemoteTracks(Res<Vec<Track>>),
    /// Что играло на устройстве, с которого вернули игру сюда.
    Handback(u64, Res<Option<Resume>>),
    /// Очередь, присланная телефоном приёмнику, с метаданными от API.
    Received { request: u64, paused: bool, refresh: bool, res: Res<Option<Resume>> },
}

type Notify = Arc<dyn Fn() + Send + Sync>;
pub type LikeCompleted = Box<dyn FnOnce(&Track, bool, &Res<()>) + Send>;
type Job = Box<dyn FnOnce() + Send>;
pub type Likes = Arc<Mutex<HashSet<String>>>;

/// Счётчик изменений состояния: растёт при каждом уведомлении движка (команда, сообщение
/// фоновой задачи, конец трека, смена «играет»). Движение позиции во время игры его не трогает.
/// Медиапанели ждут на нём, а не опрашивают состояние по таймеру.
#[derive(Default)]
struct Changes {
    rev: Mutex<u64>,
    cv: Condvar,
}

#[derive(Clone)]
pub struct Player {
    tx: Sender<Msg>,
    shared: Arc<Mutex<Shared>>,
    likes: Likes,
    dislikes: Likes,
    changes: Arc<Changes>,
    pub eq: Arc<EqParams>,
}

impl Player {
    pub fn spawn(notify: Notify) -> Player {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared { volume: 0.6, ..Default::default() }));
        let likes: Likes = Default::default();
        let eq: Arc<EqParams> = Default::default();
        let dislikes: Likes = Default::default();
        let changes: Arc<Changes> = Default::default();
        let notify: Notify = {
            let changes = changes.clone();
            Arc::new(move || {
                *changes.rev.lock().unwrap() += 1;
                changes.cv.notify_all();
                notify();
            })
        };
        let p = Player { tx: tx.clone(), shared: shared.clone(), likes: likes.clone(), dislikes: dislikes.clone(), changes, eq: eq.clone() };
        thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut engine = Engine::new(tx, shared, likes, notify, eq);
                engine.dislikes = dislikes;
                engine.run(rx)
            })
            .expect("audio thread");
        p
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(Msg::Cmd(c));
    }

    /// Перед выходом: дождаться, пока Ynison запишет, где остановились, но не дольше 3 секунд.
    pub fn leave(&self) {
        let (done, wait) = mpsc::channel();
        self.send(Cmd::Leave(done));
        let _ = wait.recv_timeout(Duration::from_secs(3));
    }

    /// Сразу запоминаем выбранное время, иначе бегунок на миг вернётся к старой позиции.
    pub fn seek(&self, seconds: f32) -> Option<f32> {
        let mut s = self.shared.lock().unwrap();
        if !seconds.is_finite() || s.loading || s.track.is_none() || s.duration <= 0.0 {
            return None;
        }
        let seconds = seconds.clamp(0.0, s.duration);
        let request = s.seek_request.wrapping_add(1);
        self.tx.send(Msg::Seek { seconds, track_generation: s.track_generation, request }).ok()?;
        s.seek_request = request;
        s.position = seconds;
        Some(seconds)
    }

    pub fn state(&self) -> Shared {
        self.shared.lock().unwrap().clone()
    }

    /// Прочитать нужные поля без копии всего состояния (в нём очередь из 30 треков).
    /// Замыкание держит блокировку движка: только чтение, без ожиданий и вызовов плеера.
    pub fn with_state<R>(&self, f: impl FnOnce(&Shared) -> R) -> R {
        f(&self.shared.lock().unwrap())
    }

    /// Номер последнего изменения состояния (см. [`Player::wait_change`]).
    pub fn revision(&self) -> u64 {
        *self.changes.rev.lock().unwrap()
    }

    /// Ждать, пока номер изменения уйдёт от `seen`, но не дольше `timeout`. Возвращает текущий
    /// номер: равен `seen` — вышло время. Позиция во время игры номер не меняет, перемотка меняет.
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        let rev = self.changes.rev.lock().unwrap();
        let (rev, _) = self.changes.cv.wait_timeout_while(rev, timeout, |r| *r == seen).unwrap();
        *rev
    }

    pub fn is_liked(&self, id: &str) -> bool {
        self.likes.lock().unwrap().contains(id)
    }

    pub fn is_disliked(&self, id: &str) -> bool {
        self.dislikes.lock().unwrap().contains(id)
    }
}
