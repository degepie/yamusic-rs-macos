//! Соединение с колонкой: открыто, только пока мы ею управляем. Поток читает состояние, отправляет
//! команды и сам переподключается; при закрытии `Link` завершается.
// Каркас: снять вместе с подключением к движку.
#![allow(dead_code)]

use std::sync::mpsc::{self, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tungstenite::{Error, Message};

use crate::api::glagol::{self, Fail, Frame, Station};
use crate::api::ynison::Socket;
use crate::config::log;

use super::remote::{closed, set_read_timeout, slept, wait};
use super::wave_session::uuid4;
use super::Msg;

/// Как долго чтение ждёт кадр, прежде чем отдать очередь команд.
const POLL: Duration = Duration::from_millis(100);
/// Колонка шлёт кадр не реже раза в ~5 с; молчание дольше этого — обрыв.
const DEAD_AFTER: Duration = Duration::from_secs(20);
/// Сколько раз пробуем первое подключение, прежде чем сдаться.
const FIRST_TRIES: u32 = 3;
/// Паузы между попытками первого подключения.
const FIRST_PAUSES: [Duration; 2] = if cfg!(test) { [Duration::from_millis(10); 2] } else { [Duration::from_secs(1), Duration::from_secs(2)] };
/// Паузы между попытками после обрыва; последняя повторяется.
const RETRY_PAUSES: [u64; 4] = [1, 2, 5, 10];
/// Сеанс короче этого — не сеанс: колонка приняла и сразу закрыла, следующая попытка ждёт по лестнице.
const HEALTHY: Duration = Duration::from_secs(10);
/// Сколько после обрыва пытаемся вернуться, прежде чем сдаться.
const RETRY_WINDOW: Duration = Duration::from_secs(60);

pub(super) enum Event {
    /// Состояние колонки: первое сразу после подключения, дальше примерно раз в секунду.
    State(Box<Frame>),
    /// Связь оборвалась, идут попытки подключиться снова.
    Offline,
    /// Подключиться не удалось, поток завершился. Текст — для человека.
    Gone(String),
    /// Колонка не выполнила команду, соединение живо.
    Rejected(String),
}

/// Сторона движка: команды уходят на колонку, закрытие `Link` останавливает поток.
pub(super) struct Link {
    pub id: u64,
    out: Sender<Value>,
}

impl Link {
    /// Команда из `api::glagol` (`play`, `pause`, …).
    pub fn send(&self, command: Value) {
        let _ = self.out.send(command);
    }

    /// Вместо сокета: что ушло бы на колонку, читает тест.
    #[cfg(test)]
    pub fn detached(id: u64) -> (Link, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel();
        (Link { id, out }, rx)
    }
}

pub(super) fn open(id: u64, token: String, station: Station, events: Sender<Msg>) -> Link {
    let (out, commands) = mpsc::channel();
    thread::Builder::new()
        .name("station".into())
        .spawn(move || run(id, &token, &station, &commands, &events))
        .expect("station thread");
    Link { id, out }
}

/// Чем закончился сеанс.
enum End {
    /// Link закрыт или движок исчез.
    Closed,
    /// Обрыв: подключаемся снова.
    Lost(String),
    /// Компьютер спал: соединение мертво, а прочитанное после пробуждения устарело.
    Slept,
}

/// Текст для человека, когда колонку не видно в сети.
fn unreachable_text(name: &str, macos: bool) -> String {
    let hint = if macos { " и что плееру разрешён доступ к локальной сети в Настройках" } else { "" };
    format!("Компьютер не видит «{name}» в сети. Проверьте, что они в одной сети{hint}")
}

const DENIED_TEXT: &str = "Яндекс не пустил к колонке: подключите колонки заново";

fn run(id: u64, token: &str, station: &Station, commands: &mpsc::Receiver<Value>, events: &Sender<Msg>) {
    let emit = |event| events.send(Msg::Station { link: id, event }).is_ok();
    // Команды, посланные до первого подключения, ждут его и уходят сразу после него.
    let mut pending: Vec<Value> = Vec::new();
    let (mut connected_once, mut offline_sent) = (false, false);
    let (mut fails, mut lost_at) = (0u32, None::<Instant>);
    loop {
        if !connected_once && gather(commands, &mut pending) {
            return;
        }
        match glagol::connect(token, station) {
            Ok((mut ws, jwt)) => {
                let initial = if connected_once {
                    // Всё, что накопилось, пока шло подключение, устарело.
                    if closed(commands) {
                        let _ = ws.close(None);
                        let _ = ws.flush();
                        return;
                    }
                    Vec::new()
                } else {
                    std::mem::take(&mut pending)
                };
                connected_once = true;
                offline_sent = false;
                let started = Instant::now();
                match session(&mut ws, &jwt, initial, commands, &emit) {
                    End::Closed => return,
                    End::Lost(why) => log(format!("колонка: {why}")),
                    End::Slept => log("колонка: компьютер просыпался"),
                }
                if started.elapsed() >= HEALTHY {
                    (fails, lost_at) = (0, Some(Instant::now()));
                    offline_sent = true;
                    if !emit(Event::Offline) {
                        return;
                    }
                    // После нормального сеанса первую попытку делаем сразу.
                    continue;
                }
            }
            Err(Fail::Denied) => {
                emit(Event::Gone(DENIED_TEXT.into()));
                return;
            }
            Err(Fail::Other(why)) => log(format!("колонка: {why}")),
        }
        fails += 1;
        let pause = if connected_once {
            let since = *lost_at.get_or_insert_with(Instant::now);
            if since.elapsed() > RETRY_WINDOW {
                emit(Event::Gone(format!("Связь с «{}» потеряна", station.name)));
                return;
            }
            Duration::from_secs(RETRY_PAUSES[(fails as usize - 1).min(RETRY_PAUSES.len() - 1)])
        } else {
            if fails >= FIRST_TRIES {
                emit(Event::Gone(unreachable_text(&station.name, cfg!(target_os = "macos"))));
                return;
            }
            FIRST_PAUSES[fails as usize - 1]
        };
        if connected_once {
            if !offline_sent {
                offline_sent = true;
                if !emit(Event::Offline) {
                    return;
                }
            }
            // Команды за время ожидания устарели: после подключения их не шлём.
            if !wait(commands, pause) {
                return;
            }
        } else if wait_keeping(commands, &mut pending, pause) {
            return;
        }
    }
}

/// Забрать присланные команды в `pending`. `true` — Link закрыт.
fn gather(commands: &mpsc::Receiver<Value>, pending: &mut Vec<Value>) -> bool {
    loop {
        match commands.try_recv() {
            Ok(cmd) => pending.push(cmd),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
        }
    }
}

/// Пауза до первого подключения, пока команды копятся. `true` — Link закрыт.
fn wait_keeping(commands: &mpsc::Receiver<Value>, pending: &mut Vec<Value>, pause: Duration) -> bool {
    let until = Instant::now() + pause;
    loop {
        if gather(commands, pending) {
            return true;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// Подряд идущие громкость или перемотка — устаревшие, шлём последнюю: ползунок за секунду даёт
/// десятки команд, а колонка выполняет их по одной.
fn coalesce(batch: Vec<Value>) -> Vec<Value> {
    let kind = |c: &Value| c.get("command").and_then(Value::as_str).filter(|k| matches!(*k, "setVolume" | "rewind")).map(str::to_string);
    let mut out: Vec<Value> = Vec::with_capacity(batch.len());
    for cmd in batch {
        if kind(&cmd).is_some() && out.last().is_some_and(|last| kind(last) == kind(&cmd)) {
            out.pop();
        }
        out.push(cmd);
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn send(ws: &mut Socket, jwt: &str, id: &str, command: Value) -> Result<(), String> {
    ws.send(Message::text(glagol::message(jwt, id, command, now_ms()).to_string())).map_err(|e| e.to_string())
}

fn session(ws: &mut Socket, jwt: &str, initial: Vec<Value>, commands: &mpsc::Receiver<Value>, emit: &impl Fn(Event) -> bool) -> End {
    if let Err(e) = set_read_timeout(ws, POLL) {
        return End::Lost(format!("{e}"));
    }
    // На пинг колонка отвечает полным кадром: это и есть первое состояние.
    let ping_id = uuid4();
    if let Err(e) = send(ws, jwt, &ping_id, glagol::ping()) {
        return End::Lost(e);
    }
    for cmd in coalesce(initial) {
        if let Err(e) = send(ws, jwt, &uuid4(), cmd) {
            return End::Lost(e);
        }
    }
    let (mut heard, mut clock) = (Instant::now(), SystemTime::now());
    let slept_now = |clock: &mut SystemTime| {
        let now = SystemTime::now();
        let gap = slept(*clock, now);
        *clock = now;
        gap
    };
    loop {
        if slept_now(&mut clock) {
            return End::Slept;
        }
        let (mut batch, mut shut) = (Vec::new(), false);
        loop {
            match commands.try_recv() {
                Ok(cmd) => batch.push(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shut = true;
                    break;
                }
            }
        }
        for cmd in coalesce(batch) {
            if let Err(e) = send(ws, jwt, &uuid4(), cmd) {
                return End::Lost(e);
            }
        }
        if shut {
            let _ = ws.close(None);
            let _ = ws.flush();
            return End::Closed;
        }
        let read = ws.read();
        // Проверка до разбора кадра: то, что пришло после сна, не исполняем.
        if slept_now(&mut clock) {
            return End::Slept;
        }
        match read {
            Ok(Message::Text(text)) => {
                heard = Instant::now();
                if let Ok(frame) = serde_json::from_str::<Value>(&text) {
                    if !handle(&frame, &ping_id, emit) {
                        return End::Closed;
                    }
                }
            }
            Ok(Message::Close(_)) => return End::Lost("колонка закрыла соединение".into()),
            Ok(_) => heard = Instant::now(),
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return End::Lost(format!("{e}")),
        }
        if heard.elapsed() > DEAD_AFTER {
            return End::Lost("колонка молчит".into());
        }
    }
}

/// Что сделать с кадром. `false` — движок исчез.
fn handle(frame: &Value, ping_id: &str, emit: &impl Fn(Event) -> bool) -> bool {
    match glagol::reply(frame) {
        // В ответе на команду состояние ещё старое: берём его только из ответа на пинг.
        Some((id, status)) => {
            let ok = status.is_none_or(|s| s == "SUCCESS");
            if id == ping_id {
                return !ok || glagol::parse_frame(frame).is_none_or(|f| emit(Event::State(Box::new(f))));
            }
            if ok {
                return true;
            }
            log(format!("колонка: команда не выполнена ({})", status.unwrap_or_default()));
            emit(Event::Rejected("Колонка не выполнила команду".into()))
        }
        None => glagol::parse_frame(frame).is_none_or(|f| emit(Event::State(Box::new(f)))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn volume_and_seek_runs_collapse_to_the_last() {
        let batch = vec![glagol::volume(0.1), glagol::volume(0.2), glagol::volume(0.3), glagol::seek(5.0), glagol::seek(9.0)];
        assert_eq!(coalesce(batch), vec![glagol::volume(0.3), glagol::seek(9.0)]);
    }

    #[test]
    fn other_commands_and_interleaving_are_kept() {
        let batch = vec![glagol::volume(0.1), glagol::pause(), glagol::volume(0.2), glagol::seek(1.0), glagol::volume(0.5), glagol::next(), glagol::next()];
        let expected = vec![glagol::volume(0.1), glagol::pause(), glagol::volume(0.2), glagol::seek(1.0), glagol::volume(0.5), glagol::next(), glagol::next()];
        assert_eq!(coalesce(batch), expected, "громкость и перемотка склеиваются только с такой же подряд");
        assert!(coalesce(Vec::new()).is_empty());
    }

    #[test]
    fn human_texts() {
        let plain = unreachable_text("Мини", false);
        assert_eq!(plain, "Компьютер не видит «Мини» в сети. Проверьте, что они в одной сети");
        assert!(unreachable_text("Мини", true).starts_with(&plain));
        assert!(unreachable_text("Мини", true).ends_with("доступ к локальной сети в Настройках"));
        assert!(DENIED_TEXT.contains("подключите колонки заново"));
    }

    #[test]
    fn commands_before_the_first_connection_are_kept() {
        let (tx, rx) = mpsc::channel();
        let mut pending = Vec::new();
        tx.send(glagol::pause()).unwrap();
        tx.send(glagol::next()).unwrap();
        assert!(!gather(&rx, &mut pending));
        tx.send(glagol::resume()).unwrap();
        assert!(!wait_keeping(&rx, &mut pending, Duration::from_millis(20)));
        assert_eq!(pending, vec![glagol::pause(), glagol::next(), glagol::resume()]);
        drop(tx);
        assert!(wait_keeping(&rx, &mut pending, Duration::from_millis(20)), "Link закрыт");
    }

    #[test]
    fn replies_set_state_only_from_ping_and_reject_failures() {
        let frame = |extra: Value| {
            let mut f = json!({ "state": { "playing": true, "volume": 0.5 } });
            f.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            f
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let emit = |e: Event| {
            seen.borrow_mut().push(match e {
                Event::State(_) => "state".to_string(),
                Event::Rejected(t) => format!("rejected {t}"),
                _ => "other".into(),
            });
            true
        };
        assert!(handle(&frame(json!({})), "p", &emit));
        assert!(handle(&frame(json!({ "requestId": "p", "status": "SUCCESS" })), "p", &emit));
        assert!(handle(&frame(json!({ "requestId": "c", "status": "SUCCESS" })), "p", &emit), "ответ на команду — старое состояние");
        assert!(handle(&frame(json!({ "requestId": "c", "status": "BAD" })), "p", &emit));
        assert!(handle(&frame(json!({ "requestId": "p", "status": "BAD" })), "p", &emit), "пинг не отклоняем");
        assert_eq!(*seen.borrow(), ["state", "state", "rejected Колонка не выполнила команду"]);
        assert!(!handle(&frame(json!({})), "p", &|_| false), "движок исчез");
    }

    #[test]
    fn unreachable_station_is_gone_after_three_tries() {
        let (events, rx) = mpsc::channel();
        let link = open(7, "y0_secret".into(), Station::for_test("id", "Мини"), events);
        link.send(glagol::pause());
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Msg::Station { link: 7, event: Event::Gone(text) }) => assert!(text.starts_with("Компьютер не видит «Мини» в сети"), "{text}"),
            _ => panic!("нужно Gone"),
        }
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "после Gone событий нет");
    }
}
