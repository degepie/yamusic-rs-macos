//! Соединение пульта с Ynison: открыто, только пока открыт список устройств или мы управляем
//! чужим устройством. Поток читает с коротким таймаутом, чтобы между чтениями отправлять команды;
//! при обрыве переподключается с нарастающей паузой, а при закрытии `Link` сам завершается.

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
/// Сколько неудачных подключений подряд, прежде чем отказаться.
const GIVE_UP: u32 = 5;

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
    out: Sender<Value>,
}

impl Link {
    pub fn send(&self, msg: Value) {
        let _ = self.out.send(msg);
    }

    /// Вместо сокета: что ушло бы в соединение, читает тест.
    #[cfg(test)]
    pub fn detached(id: u64) -> (Link, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel();
        (Link { id, out }, rx)
    }
}

pub(super) fn open(id: u64, token: String, events: Sender<Msg>) -> Link {
    let (out, commands) = mpsc::channel();
    thread::Builder::new().name("remote".into()).spawn(move || run(id, &token, &commands, &events)).expect("remote thread");
    Link { id, out }
}

/// Чем закончился сеанс.
enum End {
    /// Link закрыт или движок исчез.
    Closed,
    Gone(String),
    Lost(String),
}

fn run(id: u64, token: &str, commands: &mpsc::Receiver<Value>, events: &Sender<Msg>) {
    let own = ynison::own_ids();
    let emit = |event| events.send(Msg::Remote { link: id, event }).is_ok();
    let (mut fails, mut backoff) = (0u32, Vec::new());
    loop {
        let reason = match ynison::connect_remote(token) {
            Ok((mut ws, first)) => {
                fails = 0;
                match session(&mut ws, &first, &own, commands, &emit, &mut backoff) {
                    End::Closed => return,
                    End::Gone(why) => {
                        emit(Event::Gone(why));
                        return;
                    }
                    End::Lost(why) => why,
                }
            }
            Err(e) => e,
        };
        log(format!("пульт: {reason}"));
        fails += 1;
        if fails > GIVE_UP {
            emit(Event::Gone("Нет связи с устройствами".into()));
            return;
        }
        if !emit(Event::Offline) || !wait(commands, ynison::reconnect_delay(fails, &backoff)) {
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
            if err.terminal {
                return Some(End::Gone(err.message));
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
    let (mut heard, mut pinged) = (Instant::now(), Instant::now());
    loop {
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
            return End::Lost("сервер не отвечает".into());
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
