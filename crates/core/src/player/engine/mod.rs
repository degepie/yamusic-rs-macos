//! Движок плеера: главный цикл, команды и сообщения; выход, реакции, очередь и загрузка — в подмодулях.

mod control;
mod flow;
mod loading;
mod output;
mod progress;
mod reactions;
mod receiver;
mod station;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rodio::Sink;

use crate::api::glagol::Station;
use crate::api::{Api, Res, Track};
use crate::audio::decode::Decoded;
use crate::audio::eq::EqParams;
use crate::audio::fade::FadeOut;
use crate::audio::output::{OutputHandle, PendingOutput};
use crate::audio::stream::Buf;
use crate::config::log;

use super::queue::QueueState;
use super::remote::Link;
use super::wave_session::{fetch_resume, Feedback, Resume, WaveTracker};
use super::{Audio, Cmd, Job, Likes, Loudness, Msg, Notify, PrefetchKey, Reaction, Repeat, Shared, Source, Status};

use reactions::ReactionWrite;

/// Сколько ближайших треков очереди видит UI.
const UPCOMING: usize = 30;

/// Как часто записывать позицию играющего трека в Ynison. Смена трека, пауза, продолжение,
/// перемотка и выход публикуются сразу (`publish_soon`, `Cmd::Leave`), каждая запись — два новых
/// websocket; повтор нужен только длинным трекам и подкастам на случай падения.
const YNISON_EVERY: Duration = Duration::from_secs(300);

/// Пауза перед повтором входа после сетевой ошибки: 2, 5, 10, 20, 30 с, дальше раз в минуту.
fn account_retry_delay(attempt: u32) -> Duration {
    const STEPS: [u64; 5] = [2, 5, 10, 20, 30];
    Duration::from_secs(STEPS.get(attempt.saturating_sub(1) as usize).copied().unwrap_or(60))
}

enum End {
    Finished,
    Skip,
    Dislike,
    /// Волну запустили заново: пропуск, но очередь уже свежая.
    Restart,
}

pub(super) struct Engine {
    tx: Sender<Msg>,
    bg: Sender<Job>,
    shared: Arc<Mutex<Shared>>,
    likes: Likes,
    // Запоминаем подтверждённые реакции, чтобы запоздалый список с сервера их не заменил.
    reaction_writes: HashMap<String, ReactionWrite>,
    reaction_seq: u64,
    pub(super) dislikes: Likes,
    notify: Notify,
    eq: Arc<EqParams>,
    audio: Option<(OutputHandle, Sink)>,
    /// Выход, который открывается заранее (параллельно входу и Ynison); `ensure_audio` заберёт его вместо второго открытия.
    prewarm: Option<PendingOutput>,
    /// Открытое, но остановленное на долгой паузе устройство (`park_idle`); `ensure_audio` запустит его снова.
    parked: Option<OutputHandle>,
    /// С какого момента открытый выход стоит без дела.
    idle_since: Option<Instant>,
    fade_out: Arc<FadeOut>,
    /// Текущий источник: ждёт ли докачки и команда бросить ожидание.
    feed: Arc<crate::audio::ahead::Feed>,
    fading: Option<Sink>,
    crossfade: Duration,
    fade_in: Duration,
    #[cfg(windows)]
    out_name: Option<String>,
    #[cfg(windows)]
    out_checked: Instant,
    broke_at: Option<Instant>,
    held_pos: Option<f32>,
    stall: (f32, Instant),
    api: Option<Api>,
    uid: String,
    q: QueueState,
    wave: WaveTracker,
    current_buf: Option<Arc<Buf>>,
    /// Перемотка дальше докачанного: ждёт байтов, пока движок живёт дальше.
    seek_wait: Option<f32>,
    resume_at: Option<(String, f32)>,
    /// После входа ждём из Ynison, что играло: Play до ответа включит этот трек, а не новую волну.
    resume_pending: bool,
    /// Ответ Ynison пришёл раньше входа и ждёт его. Внешний `Some` — вход ещё идёт.
    early_resume: Option<Option<Res<Option<Resume>>>>,
    /// Спросили ещё до входа: сети могло не быть, и после ошибки стоит спросить ещё раз.
    resume_early: bool,
    /// Жив, пока ответ нужен: по нему брошенный запрос не открывает соединение, которое вытеснило бы новое.
    resume_alive: Arc<()>,
    /// Номер запроса «где остановились»: ответ с прежним номером не принимается.
    resume_request: u64,
    /// Запуск приложения: этапы до первого звука пишутся в лог, потом `None`.
    born: Option<Instant>,
    /// Места в выпусках, записанные за этот запуск: свежее, чем `streamProgress` в треках.
    progress: HashMap<String, f32>,
    progress_at: Instant,
    ynison_due: Option<Instant>,
    ynison_at: Instant,
    account_retry: Option<(Instant, u32)>,
    /// Растёт при каждом входе и выходе: ответ об аккаунте с прежним номером не принимается.
    login: u64,
    gen: u64,
    loaded: bool,
    paused: bool,
    volume: f32,
    /// Громкость системы (`Cmd::SystemVolume`).
    system_volume: Option<f32>,
    loudness: Loudness,
    prefetch: Option<(PrefetchKey, Audio)>,
    prefetching: Option<PrefetchKey>,
    prefetch_request: u64,
    errors_in_row: u32,
    /// Текущий трек так и не загрузился: Play начнёт загрузку заново.
    load_failed: bool,
    was_playing: bool,
    handled_seek: u64,
    /// Список устройств открыт (`Cmd::Devices`).
    devices_open: bool,
    /// Соединение пульта: есть, только пока открыт список или мы управляем устройством.
    link: Option<Link>,
    link_seq: u64,
    /// Наш id в Ynison как пульта.
    remote_id: String,
    snap: Option<control::Snap>,
    /// Устройство, которым управляем.
    remote: Option<control::Control>,
    /// Номер показанного трека устройства: по нему отсеиваются запоздалые перемотки.
    remote_gen: u64,
    /// Приёмник включён (`Cmd::Receiver`): постоянное соединение под настоящим id устройства.
    receiver: Option<receiver::Receiver>,
    /// Токен колонок Яндекса (`Cmd::Speakers`).
    speakers: Option<String>,
    /// Колонки аккаунта и отвечает ли каждая; обновляются при открытии списка устройств.
    stations: Vec<(Station, bool)>,
    stations_fetching: bool,
    /// Колонка выбрана, но ещё не показала наш трек: звук здесь идёт, как шёл.
    pending: Option<station::Pending>,
    station_seq: u64,
    /// Музыкой здесь управляет телефон: колонку выбрать нельзя.
    phone_music: bool,
    #[cfg(test)]
    stations_asked: u32,
    #[cfg(test)]
    station_sent: Option<Receiver<serde_json::Value>>,
    #[cfg(test)]
    handback_asked: Option<crate::api::ynison::Playing>,
    /// Номер запроса «продолжить здесь»: ответ с прежним номером не принимается.
    handback_request: u64,
    /// Ответ на этот запрос ещё ждут.
    handback_pending: bool,
    /// Сервер не принял токен: до нового входа соединение не открываем.
    link_refused: bool,
    /// Прежнее соединение закрывается: новое с тем же id открываем после него.
    link_closing: Option<mpsc::Receiver<()>>,
}

impl Engine {
    pub(super) fn new(tx: Sender<Msg>, shared: Arc<Mutex<Shared>>, likes: Likes, notify: Notify, eq: Arc<EqParams>) -> Self {
        // Фидбек и лайки — по порядку в отдельном потоке, чтобы не блокировать плеер.
        let (bg, bg_rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("bg".into())
            .spawn(move || {
                for job in bg_rx {
                    job();
                }
            })
            .expect("bg thread");
        Engine {
            tx,
            bg,
            shared,
            likes,
            reaction_writes: HashMap::new(),
            reaction_seq: 0,
            dislikes: Default::default(),
            notify,
            eq,
            audio: None,
            prewarm: None,
            parked: None,
            idle_since: None,
            #[cfg(windows)]
            out_name: None,
            #[cfg(windows)]
            out_checked: Instant::now(),
            broke_at: None,
            held_pos: None,
            stall: (0.0, Instant::now()),
            api: None,
            uid: String::new(),
            q: QueueState::default(),
            wave: WaveTracker::default(),
            current_buf: None,
            seek_wait: None,
            resume_at: None,
            resume_pending: false,
            early_resume: None,
            resume_early: false,
            resume_alive: Default::default(),
            resume_request: 0,
            born: Some(Instant::now()),
            progress: HashMap::new(),
            progress_at: Instant::now(),
            ynison_due: None,
            ynison_at: Instant::now(),
            account_retry: None,
            login: 0,
            gen: 0,
            loaded: false,
            paused: true,
            volume: 0.6,
            system_volume: None,
            loudness: Loudness::Square,
            prefetch: None,
            prefetching: None,
            prefetch_request: 0,
            errors_in_row: 0,
            load_failed: false,
            was_playing: false,
            handled_seek: 0,
            devices_open: false,
            link: None,
            link_seq: 0,
            remote_id: String::new(),
            snap: None,
            remote: None,
            remote_gen: 1 << 40,
            receiver: None,
            speakers: None,
            stations: Vec::new(),
            stations_fetching: false,
            pending: None,
            station_seq: 0,
            phone_music: false,
            #[cfg(test)]
            stations_asked: 0,
            #[cfg(test)]
            station_sent: None,
            #[cfg(test)]
            handback_asked: None,
            handback_request: 0,
            handback_pending: false,
            link_refused: false,
            link_closing: None,
            fade_out: Arc::default(),
            feed: Arc::default(),
            fading: None,
            crossfade: Duration::ZERO,
            fade_in: Duration::ZERO,
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Msg>) {
        // Android открывает выход позже, когда известна частота устройства (`set_device_rate`).
        #[cfg(not(target_os = "android"))]
        if !output::RELEASE_IDLE {
            self.prewarm = Some(PendingOutput::start(output::open_output));
        }
        loop {
            match rx.recv_timeout(self.tick_wait()) {
                Ok(msg) => {
                    // На пропавшем выходе перемотка и смена трека ждали бы колбэка вечно.
                    self.check_broken();
                    self.handle(msg);
                    self.sync();
                    (self.notify)();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
        }
    }

    /// Через сколько нужен следующий `tick`: 200 мс, пока что-то идёт или грузится, иначе 1 с, но не позже ближайшего срока.
    /// Всё остальное (команды, загрузки, ответы сети) приходит сообщением и будит цикл само.
    fn tick_wait(&self) -> Duration {
        let busy = !self.standing() || self.fading.is_some() || self.sh().loading || self.remote_busy();
        let mut wait = Duration::from_millis(if busy { 200 } else { 1000 });
        let now = Instant::now();
        let deadlines = [
            self.ynison_due,
            self.wave.retry_at,
            self.account_retry.filter(|_| self.api.is_some()).map(|(at, _)| at),
            self.remote_deadline(),
        ];
        for at in deadlines.into_iter().flatten() {
            wait = wait.min(at.saturating_duration_since(now));
        }
        wait.max(Duration::from_millis(20))
    }

    pub(super) fn sh(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap()
    }

    pub(super) fn error(&self, e: impl Into<String>) {
        let e = e.into();
        log(format!("error: {e}"));
        self.sh().error = Some((e, Instant::now()));
        (self.notify)();
    }

    pub(super) fn feedback(&mut self, kind: &'static str, track: Option<&Track>, played: Option<f64>) {
        self.wave.send_feedback(&self.q.source, self.api.clone(), &self.bg, Feedback { kind, track, played, defer: true });
    }

    pub(super) fn end_current(&mut self, fb: Option<&'static str>, defer: bool, reason: &'static str) {
        self.save_progress(reason == "finish");
        let pos = self.pos();
        let sent = self.play_sent();
        self.wave.end_current(&self.q.source, self.api.clone(), &self.uid, &self.bg, pos, fb, defer, reason, sent);
    }

    fn play_sent(&self) -> impl FnOnce() + Send + 'static {
        let tx = self.tx.clone();
        move || {
            let _ = tx.send(Msg::PlaySent);
        }
    }

    pub(super) fn clear_queue(&mut self) {
        self.wave.clear_queue(self.api.clone(), &self.bg);
        self.q.clear_queue();
        self.prefetch = None;
        self.prefetching = None;
    }

    fn cancel_resume(&mut self) {
        self.resume_pending = false;
        self.early_resume = None;
        self.resume_early = false;
        self.resume_alive = Default::default();
        self.resume_request += 1;
    }

    /// Спросить у Ynison, на чём остановились. Вход для этого не нужен, только токен.
    fn ask_resume(&mut self, api: &Api) {
        self.resume_pending = true;
        self.resume_request += 1;
        self.resume_alive = Default::default();
        let (request, api, tx, alive) = (self.resume_request, api.clone(), self.tx.clone(), Arc::downgrade(&self.resume_alive));
        thread::spawn(move || {
            let _ = tx.send(Msg::Resume(request, fetch_resume(&api, &|| alive.strong_count() == 0)));
        });
    }

    fn on_resume(&mut self, res: Res<Option<Resume>>) {
        let early = std::mem::take(&mut self.resume_early);
        if let (true, Err(e), Some(api)) = (early, &res, self.api.clone()) {
            log(format!("продолжение: {e}; спрашиваю ещё раз"));
            self.ask_resume(&api);
            return;
        }
        self.resume_pending = false;
        self.update_link();
        if self.remote.is_some() {
            return;
        }
        match res {
            // Play, нажатый до ответа, ничего другого не начал (`resume` ждал): трек играет сразу.
            Ok(Some(r)) if self.q.current.is_none() && !r.hidden() => self.apply_resume(r),
            Ok(_) => self.fetch_batch(),
            Err(e) => {
                log(format!("продолжение: {e}"));
                self.fetch_batch();
            }
        }
    }

    fn reset(&mut self) {
        self.stop_audio();
        self.release_idle();
        self.paused = true;
        self.resume_at = None;
        // Ответ прежнего аккаунта больше не нужен.
        self.cancel_resume();
        self.cancel_handback();
        self.gen += 1;
        self.wave.reset(self.api.clone(), &self.bg);
        self.q.reset();
        self.prefetch = None;
        self.prefetching = None;
        self.current_buf = None;
        let mut s = self.sh();
        s.track = None;
        s.source = Source::Wave;
        s.loading = false;
    }

    pub(super) fn set_source(&mut self, src: Source) {
        self.q.set_source(src.clone());
        self.sh().source = src;
    }

    /// Состояние движка → Shared для UI.
    pub(super) fn sync(&mut self) {
        let playing = self.loaded && !self.paused && self.sink().map(|s| !s.is_paused()).unwrap_or(false);
        let standing = self.standing();
        let pos = if self.loaded { self.pos() } else { 0.0 };
        let mut s = self.shared.lock().unwrap();
        s.playing = playing;
        s.paused = standing;
        if s.seek_request == self.handled_seek || s.track.is_none() {
            s.position = pos;
        }
        s.shared_volume = self.system_volume.is_some();
        s.volume = self.device_volume();
        s.repeat = self.q.repeat;
        s.shuffle = self.q.shuffle;
        // Очередь меняется в десятке мест, поэтому не счётчик ревизий, а сверка id: треки клонируются, только когда список другой.
        let same = s.upcoming.len() == self.q.queue.len().min(UPCOMING) && s.upcoming.iter().zip(&self.q.queue).all(|(a, b)| a.id == b.id);
        // В режиме пульта очередь в Shared — устройства, её ведёт `Control::show`.
        if !same && self.remote.is_none() {
            s.upcoming = self.q.upcoming(UPCOMING);
        }
        s.phone_music = self.phone_music;
        if let Some(ctl) = self.remote.as_mut() {
            let settled = s.seek_request == self.handled_seek || s.track.is_none();
            ctl.show_view(self.snap.as_ref(), settled, &mut self.remote_gen, &self.dislikes, &mut s);
        }
    }

    fn tick(&mut self) {
        #[cfg(windows)]
        self.check_output();
        self.check_broken();
        self.check_stall();
        self.park_idle();
        self.check_remote();
        self.receiver_tick();
        if let Some(sec) = self.seek_wait.filter(|s| self.seek_ready(*s)) {
            self.seek_wait = None;
            self.do_seek(sec);
            self.publish_seek();
            if !self.paused {
                self.receiver_sounding(true);
            }
        }
        let playing = self.loaded && !self.paused;
        if self.ynison_due.is_some_and(|at| Instant::now() >= at) || (playing && self.ynison_at.elapsed() >= YNISON_EVERY) {
            self.publish();
        }
        if playing && self.progress_at.elapsed() >= progress::PROGRESS_EVERY {
            self.save_progress(false);
        }
        if playing {
            let (pos, sent) = (self.pos(), self.play_sent());
            self.wave.report_partial(self.api.clone(), &self.uid, &self.bg, pos, sent);
        }
        if let Some(at) = self.wave.retry_at {
            if Instant::now() >= at {
                self.wave.retry_at = None;
                self.fetch_batch();
            }
        }
        if let (Some((at, n)), Some(api)) = (self.account_retry, self.api.clone()) {
            if Instant::now() >= at {
                self.account_retry = Some((Instant::now() + Duration::from_secs(3600), n));
                self.sh().status = Status::Connecting;
                let (tx, login) = (self.tx.clone(), self.login);
                thread::spawn(move || {
                    let _ = tx.send(Msg::Account(login, api.account()));
                });
            }
        }
        if self.fading.as_ref().is_some_and(|s| s.empty()) {
            self.fading = None;
        }
        if self.crossfade_due() {
            self.start_crossfade();
            self.sync();
            (self.notify)();
            return;
        }
        if self.loaded && !self.paused && self.sink().map(|s| s.empty()).unwrap_or(false) {
            self.finish_track();
            self.sync();
            (self.notify)();
            return;
        }
        self.sync();
        if self.loaded && !self.prefetch.as_ref().is_some_and(|(key, _)| self.q.queue.front().is_some_and(|t| key.matches(&t.id))) {
            self.prefetch_next();
        }
        let playing = self.sh().playing;
        if playing != self.was_playing {
            self.was_playing = playing;
            (self.notify)();
        }
    }

    pub(super) fn finish_track(&mut self) {
        if let Some(error) = self.current_buf.as_ref().and_then(|buf| buf.error()) {
            self.stop_audio();
            self.on_load_error(error);
            return;
        }
        self.errors_in_row = 0;
        self.receiver_finished();
        if self.q.repeat == Repeat::One && self.current_buf.is_some() {
            if let Some(l) = &mut self.wave.listen {
                l.repeated = true;
            }
            self.end_current(None, true, "finish");
            if self.replay() {
                if let Some(t) = self.q.current.clone() {
                    self.wave.begin_listen(&self.q.source, &self.uid, &t, self.loaded && !self.paused, false);
                }
                return;
            }
        }
        self.advance(End::Finished);
    }

    fn replay(&mut self) -> bool {
        let Some(buf) = self.current_buf.clone() else { return false };
        let Ok(src) = Decoded::open_buf(buf.reader(), false) else { return false };
        let src = self.source(src, Duration::ZERO);
        if let Some(sink) = self.track_sink() {
            sink.append(src);
            sink.play();
        }
        true
    }

    pub(super) fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(c) => {
                self.receiver_user_action(&c);
                self.note_origin(&c);
                // Человек включил другое: запоздалый ответ «продолжить здесь» это не заменит.
                if self.brings_music(&c) {
                    self.cancel_handback();
                }
                if let Some(c) = self.route_remote(c) {
                    self.cmd(c);
                }
            }
            Msg::Seek { seconds, track_generation, request } => {
                let gen = if self.remote.is_some() { self.remote_gen } else { self.gen };
                if gen == track_generation && self.sh().seek_request == request {
                    match self.remote {
                        Some(_) => {
                            self.route_remote(Cmd::Seek(seconds));
                        }
                        None => self.cmd(Cmd::Seek(seconds)),
                    }
                }
                self.handled_seek = request;
            }
            Msg::Account(login, _) if login != self.login => {}
            Msg::Account(_, res) => match res {
                Ok(acc) => {
                    self.startup("вход");
                    self.account_retry = None;
                    self.uid = acc.uid.clone();
                    {
                        let mut s = self.sh();
                        s.status = Status::Ready;
                        s.uid = acc.uid.clone();
                        s.login = acc.login;
                        s.has_plus = acc.has_plus;
                        s.error = None;
                    }
                    self.feedback("radioStarted", None, None);
                    let early = self.early_resume.take();
                    if let Some(api) = self.api.clone() {
                        let tx = self.tx.clone();
                        if early.is_none() {
                            self.ask_resume(&api);
                        }
                        // Продолжение читает Ynison под этим же id: соединение приёмника откроется после ответа.
                        self.update_link();
                        let uid = acc.uid;
                        thread::spawn(move || {
                            let ids = api.liked_ids(&uid);
                            let _ = tx.send(Msg::Likes(uid.clone(), ids));
                            let ids = api.disliked_ids(&uid);
                            let _ = tx.send(Msg::Dislikes(uid, ids));
                        });
                    }
                    if let Some(res) = early.flatten() {
                        self.on_resume(res);
                    }
                }
                // Отказ во входе всегда называет токен; всё остальное (5xx, страница вместо JSON) проходит само.
                Err(e) if !e.contains("токен") && self.api.is_some() => {
                    log(format!("account: {e}"));
                    // Вход может затянуться: на чём остановились, спросим после него.
                    self.cancel_resume();
                    let n = self.account_retry.map_or(0, |(_, n)| n) + 1;
                    self.account_retry = Some((Instant::now() + account_retry_delay(n), n));
                    self.sh().status = if n == 1 { Status::Failed(e) } else { Status::Connecting };
                }
                Err(e) => {
                    log(format!("account: {e}"));
                    self.cancel_resume();
                    self.account_retry = None;
                    self.api = None;
                    self.sh().status = Status::Failed(e);
                }
            },
            Msg::PlaySent => self.sh().plays_sent += 1,
            Msg::Remote { link, event } => self.on_remote_event(link, event),
            Msg::Station { link, event } => self.on_station_event(link, event),
            Msg::Stations(res) => self.on_stations(res),
            Msg::RemoteTracks(res) => self.on_remote_tracks(res),
            Msg::Handback(request, _) if request != self.handback_request => {}
            Msg::Handback(_, res) => self.on_handback(res),
            Msg::Received { request, paused, refresh, res } => self.on_received(request, paused, refresh, res),
            Msg::Resume(request, _) if request != self.resume_request => {}
            Msg::Resume(_, res) => {
                self.startup("ответ Ynison");
                match &mut self.early_resume {
                    Some(early) => *early = Some(res),
                    None => self.on_resume(res),
                }
            }
            Msg::Likes(uid, _) if uid != self.uid => {}
            Msg::Likes(_, res) => match res {
                Ok(ids) => self.merge_reactions(ids, Reaction::Like),
                Err(e) => log(format!("likes: {e}")),
            },
            Msg::Dislikes(uid, _) if uid != self.uid => {}
            Msg::Dislikes(_, res) => match res {
                Ok(ids) => self.merge_reactions(ids, Reaction::Dislike),
                Err(e) => log(format!("dislikes: {e}")),
            },
            Msg::ReactionFinished { uid, id, seq, kind, remove, result } => {
                if uid == self.uid {
                    self.finish_reaction(&id, seq, kind, remove, result);
                }
            }
            Msg::Batch { res, replace, gen } => {
                if gen != self.wave.batch_gen {
                    return;
                }
                self.wave.fetching = false;
                // Пока управляем устройством, подобранные волной треки здесь не нужны.
                if self.remote.is_some() {
                    return;
                }
                match res {
                    Ok(b) => self.on_batch(b, replace),
                    Err(e) => {
                        self.error(format!("Не удалось получить треки волны: {e}"));
                        self.wave.retry_at = Some(Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            Msg::Audio { gen, res } => {
                if gen == self.gen {
                    match res {
                        Ok(b) => self.play_loaded(b),
                        Err(e) => self.on_load_error(e),
                    }
                }
            }
            Msg::Prefetch { request, key, res } => {
                if request != self.prefetch_request || self.prefetching.as_ref() != Some(&key) {
                    return;
                }
                self.prefetching = None;
                let id = &key.id;
                let waiting = !self.loaded && self.q.current.as_ref().is_some_and(|t| t.id == *id);
                if !key.matches(id) {
                    if waiting {
                        self.start_download();
                    }
                    return;
                }
                match res {
                    Ok(b) if waiting => self.play_loaded(b),
                    Ok(b) => self.prefetch = Some((key, b)),
                    Err(e) => {
                        log(format!("prefetch {id}: {e}"));
                        if waiting {
                            self.start_download();
                        }
                    }
                }
            }
        }
    }

    /// Поставить локальный звук на паузу, сохранив позицию.
    pub(super) fn pause_local(&mut self) {
        self.save_progress(false);
        self.paused = true;
        if let Some(l) = &mut self.wave.listen {
            l.stop();
            l.pause = true;
        }
        self.fading = None;
        if let Some(sink) = self.sink() {
            sink.pause();
        }
        self.release_idle();
    }

    /// Команда движку. Команды извне до сюда доходят через `route_remote` (см. `handle`).
    pub(super) fn cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Login(token) => {
                self.login += 1;
                self.account_retry = None;
                self.pending = None;
                // Новый токен — новое соединение, и прежний отказ уже не в счёт.
                self.close_link();
                self.link_refused = false;
                self.reset_receiver();
                self.reset();
                self.reaction_writes.clear();
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes.lock().unwrap().clear();
                self.likes_changed();
                let api = Api::new(&token);
                self.api = Some(api.clone());
                // Прежнее соединение с тем же id ещё закрывается: тогда спросим после входа, как только оно уйдёт.
                if self.link_closing.is_none() {
                    self.early_resume = Some(None);
                    self.resume_early = true;
                    self.ask_resume(&api);
                }
                {
                    let mut s = self.sh();
                    s.status = Status::Connecting;
                    s.error = None;
                }
                let (tx, login) = (self.tx.clone(), self.login);
                thread::spawn(move || {
                    let _ = tx.send(Msg::Account(login, api.account()));
                });
            }
            Cmd::Logout => {
                self.login += 1;
                self.pending = None;
                self.devices_cmd(false);
                self.account_retry = None;
                self.reset();
                self.api = None;
                self.uid.clear();
                self.likes.lock().unwrap().clear();
                self.reaction_writes.clear();
                self.dislikes.lock().unwrap().clear();
                self.sh().disliked = false;
                self.likes_changed();
                {
                    let mut s = self.sh();
                    s.status = Status::LoggedOut;
                    s.login.clear();
                    s.uid.clear();
                }
                // Без входа приёмнику нечем подключаться: связь закрывается, и устройство уходит из списка.
                self.update_link();
            }
            Cmd::Resume => self.resume(),
            Cmd::Devices(open) => self.devices_cmd(open),
            Cmd::PlayOn(target) => self.play_on(target),
            Cmd::Leave(done) => {
                // Колонка, если она уже играет наше, играет дальше: соединение закрывается вместе с приложением.
                self.pending = None;
                // Сначала приёмник: ему нужны секунда-две на последнее сообщение и закрытие, весь выход укладывается в три секунды.
                if self.receiver_wanted() {
                    // Под этим id уже есть соединение: второе вытеснило бы его.
                    self.receiver_leave();
                }
                if let Some(job) = self.progress_job(false) {
                    job();
                }
                if !self.receiver_wanted() {
                    if let (Some(api), Some(now)) = (self.api.clone(), self.ynison_now()) {
                    if let Err(e) = crate::api::ynison::publish(api.token(), &crate::api::ynison::device_id(), &now) {
                            log(format!("ynison: {e}"));
                        }
                    }
                }
                let _ = done.send(());
            }
            Cmd::PlayPause if self.standing() => self.resume(),
            Cmd::PlayPause => {
                self.pause_local();
                self.publish_soon();
            }
            Cmd::Next => {
                self.errors_in_row = 0;
                if self.q.current.is_some() {
                    self.advance(End::Skip);
                }
            }
            Cmd::Prev => self.prev(),
            Cmd::Seek(sec) => {
                if let Some(l) = &mut self.wave.listen {
                    l.seek = true;
                }
                self.fading = None;
                self.seek_wait = None;
                if self.loaded {
                    if self.seek_ready(sec) {
                        self.do_seek(sec);
                    } else {
                        // Файл ещё не докачан до этого места: seek встал бы в ожидание и заморозил
                        // громкость и паузу. Молчим и перематываем, когда байты придут.
                        self.seek_wait = Some(sec);
                        if let Some(s) = self.sink() {
                            s.pause();
                        }
                        self.publish_seek();
                        return;
                    }
                }
                self.publish_seek();
            }
            Cmd::Volume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                self.apply_volume();
            }
            Cmd::SystemVolume(v) => {
                self.system_volume = v;
                self.apply_volume();
            }
            Cmd::Loudness(l) => {
                self.loudness = l;
                self.apply_volume();
            }
            Cmd::LikeTrack(t, saved) => self.toggle_like(t, saved),
            Cmd::Dislike(done) => {
                let Some(track) = self.q.current.clone() else { return };
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
                if !remove {
                    self.advance(End::Dislike);
                }
            }
            Cmd::DislikeTrack(track, done) => {
                let remove = self.dislikes.lock().unwrap().contains(&track.id);
                self.write_reaction(&track, Reaction::Dislike, remove, done);
            }
            Cmd::Wave(src) => self.start_wave(src, true),
            Cmd::TuneWave(settings) => {
                self.start_wave(Source::Wave, false);
                self.wave.session.clear();
                self.wave.clone_pending = false;
                self.wave.restore_last = None;
                self.wave.wave_restored = true;
                self.wave.tune = Some(settings);
                self.fetch_batch_with(true);
            }
            Cmd::PlayList { source, tracks, start, after } => {
                if tracks.is_empty() {
                    return;
                }
                if !crate::api::allow_explicit() && tracks.iter().all(|t| t.explicit) {
                    self.error("Здесь только треки 18+. Их можно включить в меню профиля");
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                self.clear_queue();
                self.q.prepare_play_list(tracks, start, after);
                self.set_source(source);
                self.advance(End::Skip);
            }
            Cmd::Jump(i) => {
                if i >= self.q.queue.len() {
                    return;
                }
                self.end_current(Some("skip"), true, "other_track");
                if self.q.jump(i) {
                    self.stop_audio();
                    self.play_from_queue();
                    self.refresh_wave();
                    self.wave.flush_feedback(self.api.clone(), &self.bg);
                }
            }
            Cmd::Repeat(r) => self.q.repeat = r,
            Cmd::Enqueue { tracks, next } => {
                self.q.enqueue(tracks, next);
                if next {
                    self.prefetch = None;
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
            Cmd::AllowExplicit(allow) => self.set_allow_explicit(allow),
            Cmd::Crossfade(over) => self.crossfade = over,
            Cmd::Receiver(name) => self.set_receiver(name),
            Cmd::Speakers(token) => self.set_speakers(token),
            Cmd::Shuffle(on) => {
                if self.q.set_shuffle(on) {
                    self.prefetch = None;
                    if self.loaded {
                        self.prefetch_next();
                    }
                }
            }
        }
    }
}
