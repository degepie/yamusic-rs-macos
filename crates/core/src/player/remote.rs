//! Соединение с Ynison: у пульта открыто, только пока открыт список устройств или мы управляем
//! чужим устройством; у приёмника — постоянно, под настоящим id устройства. Поток читает с коротким
//! таймаутом, чтобы между чтениями отправлять команды; при обрыве переподключается с нарастающей
//! паузой (приёмник — без предела), а при закрытии `Link` сам завершается.

use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message};

use crate::api::ynison::{self, Fail, RemoteState, ServerError, Socket};
use crate::config::log;

use super::Msg;

/// Как долго чтение ждёт кадр, прежде чем отдать очередь команд.
const POLL: Duration = Duration::from_millis(200);
/// Как часто пинговать сервер и сколько молчания считать обрывом.
const PING_EVERY: Duration = Duration::from_secs(20);
const DEAD_AFTER: Duration = Duration::from_secs(50);
/// Сколько неудачных подключений подряд, прежде чем отказаться (пульт; приёмник не сдаётся).
const GIVE_UP: u32 = 5;
/// Сеанс приёмника дольше этого считается здоровым: лестница пауз начинается заново.
const HEALTHY: Duration = Duration::from_secs(10);
/// Сервер переводит нас на другой узел и несколько минут отвечает «не обслуживается»: столько
/// попыток приёмник делает не реже раза в `REBALANCE_WAIT`, иначе компьютер надолго пропал бы из списка.
const REBALANCE_TRIES: u32 = 14;
const REBALANCE_WAIT: Duration = Duration::from_secs(30);
/// Пауза после вытеснения: то же устройство подключилось ещё раз, спорить с ним бессмысленно.
const DISPLACED_WAIT: Duration = Duration::from_secs(300);
/// Настенные часы прыгнули дальше этого между проверками — компьютер спал: соединение мертво.
/// `Instant` во сне стоит (macOS, Linux), поэтому сон видно только по `SystemTime`.
pub(super) const SLEEP_GAP: Duration = Duration::from_secs(30);
/// Сколько ждать ответ сервера на последнее сообщение, прежде чем закрыть соединение.
/// Сколько новое соединение ждёт закрытия прежнего с тем же id.
pub(super) const PREVIOUS_WAIT: Duration = Duration::from_millis(1500);
const FAREWELL_WAIT: Duration = Duration::from_millis(500);

/// Кем представиться серверу.
#[derive(Clone)]
pub(super) enum Role {
    /// Пульт: скрытое устройство под производным id.
    Remote,
    /// Приёмник: видимое устройство под настоящим id; громкость нужна для регистрации.
    Receiver { name: String, volume: f32 },
}

pub(super) enum Event {
    /// Новое общее состояние: первое после подключения и каждое следующее.
    State(Box<RemoteState>),
    /// Связь оборвалась, идут попытки подключиться снова.
    Offline,
    /// Подключиться не удалось или возвращаться бессмысленно: поток завершился.
    Gone(String),
    /// Сервер отклонил запрос, соединение живо.
    Rejected(String),
}

/// Сторона движка: команды уходят в сокет, закрытие `Link` останавливает поток.
pub(super) struct Link {
    pub id: u64,
    /// Это соединение приёмника (под настоящим id), а не пульта.
    pub receiver: bool,
    out: Sender<Value>,
    /// Закрывается, когда поток закончил (в том числе закрыл сокет).
    finished: mpsc::Receiver<()>,
}

impl Link {
    pub fn send(&self, msg: Value) {
        let _ = self.out.send(msg);
    }

    /// Закрыть соединение и подождать, пока поток отправит закрытие: при выходе из приложения
    /// устройство должно сразу уйти из списка, а не висеть, пока сервер дождётся таймаута.
    pub fn shutdown(self, wait: Duration) {
        let Link { out, finished, .. } = self;
        drop(out);
        let _ = finished.recv_timeout(wait);
    }

    /// Закрыть и отдать сигнал, по которому видно, что поток закончил: следующее соединение
    /// с тем же id ждёт его.
    pub fn close(self) -> mpsc::Receiver<()> {
        self.finished
    }

    /// Вместо сокета: что ушло бы в соединение, читает тест.
    #[cfg(test)]
    pub fn detached(id: u64) -> (Link, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel();
        let (_, finished) = mpsc::channel();
        (Link { id, receiver: false, out, finished }, rx)
    }
}

/// `previous` — прежнее соединение с тем же id, которое закрывается: новое подключаемся после него
/// (но не дольше `PREVIOUS_WAIT`), иначе сервер сочтёт его повторным.
pub(super) fn open(id: u64, token: String, role: Role, previous: Option<mpsc::Receiver<()>>, events: Sender<Msg>) -> Link {
    let (out, commands) = mpsc::channel();
    let (done, finished) = mpsc::channel::<()>();
    let receiver = matches!(role, Role::Receiver { .. });
    thread::Builder::new()
        .name("remote".into())
        .spawn(move || {
            let _done = done;
            if let Some(previous) = previous {
                let _ = previous.recv_timeout(PREVIOUS_WAIT);
            }
            run(id, &token, &role, &commands, &events);
        })
        .expect("remote thread");
    Link { id, receiver, out, finished }
}

/// Чем закончился сеанс.
enum End {
    /// Link закрыт или движок исчез.
    Closed,
    Gone(String),
    /// Обрыв: подключаемся по лестнице пауз.
    Lost(String),
    /// Ждать ровно столько (go-away, вытеснение), потом подключаться.
    Pause(String, Duration),
    /// Подключаться сразу: компьютер спал или сервер перебалансирует. Сразу — только если сеанс
    /// до этого был здоровым, иначе сервер, который сразу отправляет нас обратно, получил бы шквал.
    Fresh(String),
}

/// Что решили по итогу попытки: от этого зависит пауза.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Lost,
    Pause(Duration),
    Fresh,
}

/// Пауза перед следующей попыткой. `ran` — сколько продержался сеанс (`None` — подключиться не
/// удалось). `None` в ответе — пульт сдался. `fails` — подряд неудачных попыток.
fn pause_after(outcome: Outcome, ran: Option<Duration>, receiver: bool, fails: &mut u32, backoff: &[u64]) -> Option<Duration> {
    let healthy = ran.is_some_and(|r| r >= HEALTHY);
    let ladder = |fails: &mut u32| {
        *fails += 1;
        if receiver {
            Some(ynison::reconnect_delay_forever(*fails, backoff))
        } else if *fails > GIVE_UP {
            None
        } else {
            Some(ynison::reconnect_delay(*fails, backoff))
        }
    };
    match outcome {
        Outcome::Pause(pause) => {
            *fails = 0;
            Some(pause)
        }
        Outcome::Fresh if healthy => {
            *fails = 0;
            Some(Duration::ZERO)
        }
        Outcome::Fresh => {
            let pause = ladder(fails);
            if receiver && *fails <= REBALANCE_TRIES {
                pause.map(|p| p.min(REBALANCE_WAIT))
            } else {
                pause
            }
        }
        Outcome::Lost => {
            // Пульт и раньше считал каждый обрыв после удачного подключения первым.
            if ran.is_some() && (!receiver || healthy) {
                *fails = 0;
            }
            ladder(fails)
        }
    }
}

/// Прошло ли между двумя показаниями настенных часов столько, что компьютер спал.
pub(super) fn slept(before: SystemTime, now: SystemTime) -> bool {
    now.duration_since(before).is_ok_and(|gap| gap > SLEEP_GAP)
}

/// Link закрыт? Заодно выбрасывает устаревшие команды.
pub(super) fn closed(commands: &mpsc::Receiver<Value>) -> bool {
    loop {
        match commands.try_recv() {
            Ok(_) => {}
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
        }
    }
}

/// Что делать с ошибкой сервера. `None` — соединение живо, ошибка касалась только запроса.
fn verdict(err: &ServerError, receiver: bool, backoff: &mut Vec<u64>) -> Option<End> {
    if err.unauthorized || (!receiver && err.terminal) {
        return Some(End::Gone(err.message.clone()));
    }
    // Приёмник не сдаётся: сервер просит подождать — ждём ровно сколько просит.
    if receiver {
        if err.displaced {
            return Some(End::Pause(err.message.clone(), DISPLACED_WAIT));
        }
        if err.go_away_secs > 0 {
            return Some(End::Pause(err.message.clone(), Duration::from_secs(err.go_away_secs)));
        }
        if err.rebalance {
            return Some(End::Fresh(err.message.clone()));
        }
    }
    if !err.backoff_ms.is_empty() {
        *backoff = err.backoff_ms.clone();
    }
    None
}

fn run(id: u64, token: &str, role: &Role, commands: &mpsc::Receiver<Value>, events: &Sender<Msg>) {
    let own = ynison::own_ids();
    let receiver = matches!(role, Role::Receiver { .. });
    let emit = |event| events.send(Msg::Remote { link: id, event }).is_ok();
    let (mut fails, mut backoff) = (0u32, Vec::new());
    let name = if receiver { "приёмник" } else { "пульт" };
    loop {
        if closed(commands) {
            return;
        }
        let cancelled = || closed(commands);
        let connected = match role {
            Role::Remote => ynison::connect_remote(token, &cancelled),
            Role::Receiver { name, volume } => ynison::connect_receiver(token, name, *volume, &cancelled),
        };
        let (outcome, ran) = match connected {
            Ok((mut ws, first)) => {
                if closed(commands) {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return;
                }
                let began = Instant::now();
                match session(&mut ws, &first, &own, receiver, commands, &emit, &mut backoff) {
                    End::Closed => return,
                    End::Gone(why) => {
                        emit(Event::Gone(why));
                        return;
                    }
                    End::Lost(why) => {
                        log(format!("{name}: {why}"));
                        (Outcome::Lost, Some(began.elapsed()))
                    }
                    End::Pause(why, pause) => {
                        log(format!("{name}: {why}, пауза {} с", pause.as_secs()));
                        (Outcome::Pause(pause), Some(began.elapsed()))
                    }
                    End::Fresh(why) => {
                        log(format!("{name}: {why}"));
                        (Outcome::Fresh, Some(began.elapsed()))
                    }
                }
            }
            Err(Fail::Cancelled) => return,
            // Токен не принят (на любом из двух шагов): ждать нового входа, а не стучаться.
            Err(Fail::Denied(why)) => {
                emit(Event::Gone(why));
                return;
            }
            Err(Fail::Server(err)) => match verdict(&err, receiver, &mut backoff) {
                Some(End::Gone(why)) => {
                    emit(Event::Gone(why));
                    return;
                }
                Some(End::Pause(why, pause)) => {
                    log(format!("{name}: {why}, пауза {} с", pause.as_secs()));
                    (Outcome::Pause(pause), None)
                }
                Some(End::Fresh(why)) => {
                    log(format!("{name}: {why}"));
                    (Outcome::Fresh, None)
                }
                _ => {
                    log(format!("{name}: {}", err.message));
                    (Outcome::Lost, None)
                }
            },
            Err(Fail::Other(e)) => {
                log(format!("{name}: {e}"));
                (Outcome::Lost, None)
            }
        };
        let Some(pause) = pause_after(outcome, ran, receiver, &mut fails, &backoff) else {
            emit(Event::Gone("Нет связи с устройствами".into()));
            return;
        };
        if !emit(Event::Offline) || !wait(commands, pause) {
            return;
        }
    }
}

/// Пауза перед повтором. Команды, отданные за это время, устарели: после подключения их не шлём.
/// `false` — Link закрыт.
pub(super) fn wait(commands: &mpsc::Receiver<Value>, pause: Duration) -> bool {
    let until = Instant::now() + pause;
    loop {
        match commands.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

fn session(
    ws: &mut Socket,
    first: &Value,
    own: &[String; 2],
    receiver: bool,
    commands: &mpsc::Receiver<Value>,
    emit: &impl Fn(Event) -> bool,
    backoff: &mut Vec<u64>,
) -> End {
    if let Err(e) = set_poll(ws) {
        return End::Lost(format!("{e}"));
    }
    let own: Vec<&str> = own.iter().map(String::as_str).collect();
    let mut handle = |frame: &Value| -> Option<End> {
        if let Some(err) = ynison::server_error(frame) {
            if let Some(end) = verdict(&err, receiver, backoff) {
                return Some(end);
            }
            return (!emit(Event::Rejected(err.message))).then_some(End::Closed);
        }
        let state = ynison::parse_state(frame, &own)?;
        (!emit(Event::State(Box::new(state)))).then_some(End::Closed)
    };
    if let Some(end) = handle(first) {
        return end;
    }
    let (mut heard, mut pinged, mut clock) = (Instant::now(), Instant::now(), SystemTime::now());
    // Есть сообщения, на которые сервер ещё не ответил кадром.
    let mut unanswered = false;
    // Сон компьютера: прежнее соединение мертво, а прочитанное после пробуждения устарело.
    let slept_now = |clock: &mut SystemTime| {
        let now = SystemTime::now();
        let slept = slept(*clock, now);
        *clock = now;
        slept
    };
    loop {
        if slept_now(&mut clock) {
            return End::Fresh("компьютер просыпался".into());
        }
        loop {
            match commands.try_recv() {
                Ok(msg) => {
                    if let Err(e) = ws.send(Message::text(msg.to_string())) {
                        return End::Lost(format!("{e}"));
                    }
                    unanswered = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Последнее сообщение (где остановились) должно дойти: ждём ответ, потом закрываем.
                    if unanswered {
                        farewell(ws);
                    }
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return End::Closed;
                }
            }
        }
        let read = ws.read();
        // Проверка до разбора кадра: то, что пришло после сна, не исполняем.
        if slept_now(&mut clock) {
            return End::Fresh("компьютер просыпался".into());
        }
        match read {
            Ok(Message::Text(text)) => {
                heard = Instant::now();
                unanswered = false;
                if let Some(end) = serde_json::from_str(&text).ok().and_then(|frame| handle(&frame)) {
                    return end;
                }
            }
            Ok(Message::Close(_)) => return End::Lost("сервер закрыл соединение".into()),
            Ok(_) => heard = Instant::now(),
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return End::Lost(format!("{e}")),
        }
        if heard.elapsed() > DEAD_AFTER {
            let why = "сервер не отвечает".to_string();
            return if receiver { End::Fresh(why) } else { End::Lost(why) };
        }
        if pinged.elapsed() >= PING_EVERY {
            pinged = Instant::now();
            if let Err(e) = ws.send(Message::Ping(Default::default())) {
                return End::Lost(format!("{e}"));
            }
        }
    }
}

/// Дождаться любого кадра от сервера, но не дольше `FAREWELL_WAIT`.
fn farewell(ws: &mut Socket) {
    let until = Instant::now() + FAREWELL_WAIT;
    while Instant::now() < until {
        match ws.read() {
            Ok(Message::Text(_)) | Err(Error::ConnectionClosed | Error::AlreadyClosed) => return,
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// Короткий таймаут чтения на самом сокете: tungstenite доводит прерванное чтение кадра до конца.
fn set_poll(ws: &mut Socket) -> std::io::Result<()> {
    set_read_timeout(ws, POLL)
}

pub(super) fn set_read_timeout(ws: &mut Socket, timeout: Duration) -> std::io::Result<()> {
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(timeout)),
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(Some(timeout)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEALTHY_RUN: Option<Duration> = Some(Duration::from_secs(60));
    const SHORT_RUN: Option<Duration> = Some(Duration::from_secs(1));

    #[test]
    fn immediate_reconnect_only_after_a_healthy_session() {
        let mut fails = 0;
        assert_eq!(pause_after(Outcome::Fresh, HEALTHY_RUN, true, &mut fails, &[]), Some(Duration::ZERO));
        assert_eq!(fails, 0);
        // Сервер сразу отправляет обратно (300100001) или молчит: лестница, а не шквал подключений.
        let pauses: Vec<_> = (0..5).map(|_| pause_after(Outcome::Fresh, SHORT_RUN, true, &mut fails, &[]).unwrap().as_secs()).collect();
        assert_eq!(pauses, [0, 1, 5, 30, 30]);
        let later: Vec<_> = (5..15).map(|_| pause_after(Outcome::Fresh, None, true, &mut fails, &[]).unwrap().as_secs()).collect();
        assert_eq!((later[0], later[8], later[9]), (30, 30, 300), "перевод на другой узел ждём с частыми попытками, но не вечно");
        assert_eq!(pause_after(Outcome::Fresh, None, true, &mut 0, &[]), Some(Duration::ZERO), "первая ступень лестницы — 0");
    }

    #[test]
    fn waits_exactly_what_the_server_asks_and_resets_the_ladder() {
        let mut fails = 3;
        assert_eq!(pause_after(Outcome::Pause(Duration::from_secs(90)), SHORT_RUN, true, &mut fails, &[]), Some(Duration::from_secs(90)));
        assert_eq!(fails, 0);
    }

    #[test]
    fn remote_gives_up_receiver_never_does() {
        let (mut remote, mut receiver) = (0, 0);
        let remote_ends = (0..10).map(|_| pause_after(Outcome::Lost, None, false, &mut remote, &[])).filter(Option::is_none).count();
        assert_eq!(remote_ends, 5, "после пяти неудач пульт сдаётся");
        assert!((0..50).all(|_| pause_after(Outcome::Lost, None, true, &mut receiver, &[]).is_some()));
        assert_eq!(pause_after(Outcome::Lost, None, true, &mut receiver, &[]), Some(Duration::from_secs(300)));
        // Здоровый сеанс обнуляет лестницу приёмника.
        assert_eq!(pause_after(Outcome::Lost, HEALTHY_RUN, true, &mut receiver, &[]), Some(Duration::ZERO));
    }

    #[test]
    fn sleep_is_seen_by_wall_clock_only() {
        let t = SystemTime::now();
        assert!(!slept(t, t + Duration::from_secs(1)));
        assert!(slept(t, t + Duration::from_secs(120)));
        assert!(!slept(t + Duration::from_secs(120), t), "часы назад — не сон");
    }

    #[test]
    fn server_errors_decide_the_wait() {
        let mut backoff = Vec::new();
        let err = |details: Value| ynison::server_error(&serde_json::json!({ "error": { "details": details } })).unwrap();
        assert!(matches!(verdict(&err(serde_json::json!({ "ynison-go-away-for-seconds": "60" })), true, &mut backoff), Some(End::Pause(_, d)) if d == Duration::from_secs(60)));
        assert!(matches!(verdict(&err(serde_json::json!({ "ynison-go-away-for-seconds": "60" })), false, &mut backoff), Some(End::Gone(_))));
        assert!(matches!(verdict(&err(serde_json::json!({ "ynison-error-code": "400090001" })), true, &mut backoff), Some(End::Pause(_, d)) if d == DISPLACED_WAIT));
        assert!(matches!(verdict(&err(serde_json::json!({ "ynison-error-code": "300100001" })), true, &mut backoff), Some(End::Fresh(_))));
        assert!(verdict(&err(serde_json::json!({ "ynison-backoff-millis": "0:500" })), true, &mut backoff).is_none());
        assert_eq!(backoff, [0, 500]);
    }

    #[test]
    fn closed_link_is_noticed_even_with_stale_commands() {
        let (tx, rx) = mpsc::channel();
        tx.send(Value::Null).unwrap();
        assert!(!closed(&rx));
        drop(tx);
        assert!(closed(&rx));
    }
}
