//! Соединение с Ynison: у пульта открыто, только пока открыт список устройств или мы управляем
//! чужим устройством; у приёмника — постоянно, под настоящим id устройства. Поток читает с коротким
//! таймаутом, чтобы между чтениями отправлять команды; при обрыве переподключается с нарастающей
//! паузой (приёмник — без предела), а при закрытии `Link` сам завершается.

use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message};

use crate::api::ynison::{self, RemoteState, Socket};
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
/// Пауза после вытеснения: то же устройство подключилось ещё раз, спорить с ним бессмысленно.
const DISPLACED_WAIT: Duration = Duration::from_secs(300);
/// Цикл не крутился дольше этого — компьютер спал: соединение мертво, возвращаемся сразу.
const SLEEP_GAP: Duration = Duration::from_secs(30);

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

    /// Вместо сокета: что ушло бы в соединение, читает тест.
    #[cfg(test)]
    pub fn detached(id: u64) -> (Link, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel();
        let (_, finished) = mpsc::channel();
        (Link { id, receiver: false, out, finished }, rx)
    }
}

/// `delay` — сколько подождать перед первым подключением: прежнее соединение с тем же id должно
/// успеть закрыться, иначе сервер сочтёт новое повторным.
pub(super) fn open(id: u64, token: String, role: Role, delay: Duration, events: Sender<Msg>) -> Link {
    let (out, commands) = mpsc::channel();
    let (done, finished) = mpsc::channel::<()>();
    let receiver = matches!(role, Role::Receiver { .. });
    thread::Builder::new()
        .name("remote".into())
        .spawn(move || {
            let _done = done;
            if wait(&commands, delay) {
                run(id, &token, &role, &commands, &events);
            }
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
    /// Подключаться сразу, без пауз: компьютер спал или сервер перебалансирует.
    Fresh(String),
}

/// Что делать после неудачи.
enum Next {
    Ladder,
    Wait(Duration),
    Now,
}

fn run(id: u64, token: &str, role: &Role, commands: &mpsc::Receiver<Value>, events: &Sender<Msg>) {
    let own = ynison::own_ids();
    let receiver = matches!(role, Role::Receiver { .. });
    let emit = |event| events.send(Msg::Remote { link: id, event }).is_ok();
    let (mut fails, mut backoff) = (0u32, Vec::new());
    let name = if receiver { "приёмник" } else { "пульт" };
    loop {
        let connected = match role {
            Role::Remote => ynison::connect_remote(token),
            Role::Receiver { name, volume } => ynison::connect_receiver(token, name, *volume),
        };
        let next = match connected {
            Ok((mut ws, first)) => {
                let began = Instant::now();
                // Команды, отданные до подключения, устарели.
                while commands.try_recv().is_ok() {}
                match session(&mut ws, &first, &own, receiver, commands, &emit, &mut backoff) {
                    End::Closed => return,
                    End::Gone(why) => {
                        emit(Event::Gone(why));
                        return;
                    }
                    End::Lost(why) => {
                        log(format!("{name}: {why}"));
                        if !receiver || began.elapsed() >= HEALTHY {
                            fails = 0;
                        }
                        fails += 1;
                        Next::Ladder
                    }
                    End::Pause(why, pause) => {
                        log(format!("{name}: {why}, пауза {} с", pause.as_secs()));
                        fails = 0;
                        Next::Wait(pause)
                    }
                    End::Fresh(why) => {
                        log(format!("{name}: {why}"));
                        fails = 0;
                        Next::Now
                    }
                }
            }
            Err(e) => {
                log(format!("{name}: {e}"));
                fails += 1;
                Next::Ladder
            }
        };
        let pause = match next {
            Next::Ladder if receiver => ynison::reconnect_delay_forever(fails, &backoff),
            Next::Ladder if fails > GIVE_UP => {
                emit(Event::Gone("Нет связи с устройствами".into()));
                return;
            }
            Next::Ladder => ynison::reconnect_delay(fails, &backoff),
            Next::Wait(pause) => pause,
            Next::Now => Duration::ZERO,
        };
        if !emit(Event::Offline) || !wait(commands, pause) {
            return;
        }
    }
}

/// Пауза перед повтором. Команды, отданные за это время, устарели: после подключения их не шлём.
/// `false` — Link закрыт.
fn wait(commands: &mpsc::Receiver<Value>, pause: Duration) -> bool {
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
            if err.unauthorized || (!receiver && err.terminal) {
                return Some(End::Gone(err.message));
            }
            // Приёмник не сдаётся: сервер просит подождать — ждём ровно сколько просит.
            if receiver {
                if err.displaced {
                    return Some(End::Pause(err.message, DISPLACED_WAIT));
                }
                if err.go_away_secs > 0 {
                    return Some(End::Pause(err.message, Duration::from_secs(err.go_away_secs)));
                }
                if err.rebalance {
                    return Some(End::Fresh(err.message));
                }
            }
            if !err.backoff_ms.is_empty() {
                *backoff = err.backoff_ms;
            }
            return (!emit(Event::Rejected(err.message))).then_some(End::Closed);
        }
        let state = ynison::parse_state(frame, &own)?;
        (!emit(Event::State(Box::new(state)))).then_some(End::Closed)
    };
    if let Some(end) = handle(first) {
        return end;
    }
    let (mut heard, mut pinged, mut looped) = (Instant::now(), Instant::now(), Instant::now());
    loop {
        // Сон компьютера: часы шли, а мы нет; прежнее соединение уже мертво.
        if receiver && looped.elapsed() > SLEEP_GAP {
            return End::Fresh("компьютер просыпался".into());
        }
        looped = Instant::now();
        loop {
            match commands.try_recv() {
                Ok(msg) => {
                    if let Err(e) = ws.send(Message::text(msg.to_string())) {
                        return End::Lost(format!("{e}"));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return End::Closed;
                }
            }
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                heard = Instant::now();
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

/// Короткий таймаут чтения на самом сокете: tungstenite доводит прерванное чтение кадра до конца.
fn set_poll(ws: &mut Socket) -> std::io::Result<()> {
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(POLL)),
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(Some(POLL)),
        _ => Ok(()),
    }
}
