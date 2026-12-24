//! Ynison: сервис Яндекса, в котором официальные клиенты держат, что сейчас играет: очередь,
//! трек и позицию. По нему приложение продолжает с того места, где остановились здесь или в
//! другом клиенте.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::Res;

const REDIRECT: &str = "wss://ynison.music.yandex.ru/redirector.YnisonRedirectService/GetRedirectToYnison";

/// Предел на подключение и на каждое чтение и запись: Ynison вызывают из общего фонового потока.
const TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Почему не удалось подключиться: от этого зависит, что делать дальше.
#[derive(Debug)]
pub(crate) enum Fail {
    /// Рукопожатие вернуло 401/403 или редиректор сказал, что токен не принят: ждать нового входа.
    Denied(String),
    /// Редиректор ответил ошибкой с паузами или просьбой не приходить.
    Server(ServerError),
    /// Link закрыли, пока подключались: регистрироваться не нужно.
    Cancelled,
    Other(String),
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Other(e)
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> Self {
        match f {
            Fail::Denied(e) | Fail::Other(e) => e,
            Fail::Server(e) => e.message,
            Fail::Cancelled => "ynison: подключение отменено".into(),
        }
    }
}

impl From<&str> for Fail {
    fn from(e: &str) -> Self {
        Fail::Other(e.to_string())
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from(match self {
            Fail::Denied(e) | Fail::Other(e) => Fail::Other(e.clone()),
            Fail::Server(e) => Fail::Other(e.message.clone()),
            Fail::Cancelled => Fail::Cancelled,
        }))
    }
}

/// Что последним играло в любом клиенте.
#[derive(Clone, Debug, Default)]
pub struct Playing {
    /// `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST` или `VARIOUS`.
    pub entity_type: String,
    /// Станция (`user:onyourwave`, `artist:123`) или id списка.
    pub entity_id: String,
    pub track_ids: Vec<String>,
    pub index: usize,
    pub progress_ms: u64,
}

impl Playing {
    /// Одинокий трек без списка: так очередь выглядит после колонки, даже если на ней играла волна.
    pub fn lone_track(&self) -> bool {
        self.entity_type == "VARIOUS" && self.track_ids.len() == 1
    }

    pub fn track_id(&self) -> Option<&str> {
        self.track_ids.get(self.index).map(String::as_str)
    }
}

/// Постоянный id этого устройства для Ynison.
pub fn device_id() -> String {
    let path = crate::config::dir().join("ynison-device");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if !id.trim().is_empty() {
            return id.trim().to_string();
        }
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let id = format!("{:032x}", nanos ^ ((std::process::id() as u128) << 64));
    let _ = std::fs::write(&path, &id);
    id
}

/// Состояние плеера с сервера. Подключаемся «тенью»: в списке устройств нас не видно, и чужое
/// состояние мы не перезаписываем. `cancelled` — ответ больше не нужен.
pub fn playing(token: &str, device_id: &str, cancelled: &dyn Fn() -> bool) -> Res<Playing> {
    let (mut ws, state) = connect(token, device_id, &hello(device_id, false), cancelled)?;
    let _ = ws.close(None);
    parse(&state).ok_or_else(|| "ynison: пустое состояние".into())
}

/// Трек в очереди, которую видят другие клиенты.
pub struct Playable {
    pub id: String,
    pub album_id: String,
    pub title: String,
}

/// Что играет здесь.
pub struct Now {
    /// `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST` или `VARIOUS`.
    pub entity_type: &'static str,
    pub entity_id: String,
    pub from: String,
    pub tracks: Vec<Playable>,
    pub index: usize,
    pub progress_ms: u64,
    pub duration_ms: u64,
    /// Сессия волны; пустая у списков.
    pub session: String,
}

/// Записать, что играет здесь: оригинал и следующий запуск продолжат с этого места.
pub fn publish(token: &str, device_id: &str, now: &Now) -> Res<()> {
    let (mut ws, _) = connect(token, device_id, &hello(device_id, false), &|| false)?;
    let ts = stamp();
    let update = envelope(device_id, "update_player_state", player_state(device_id, now, true, ts), ts);
    ws.send(Message::text(update.to_string())).map_err(|e| format!("ynison: {e}"))?;
    // Сервер отвечает новым общим состоянием; без ответа обновление могло не дойти.
    let reply = read_json(&mut ws)?;
    let _ = ws.close(None);
    match reply.get("error") {
        Some(e) => Err(format!("ynison отклонил состояние: {e}")),
        None => Ok(()),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Время сообщения в мс; каждое следующее строго больше: по версиям сервер решает, какое новее.
fn stamp() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = now_ms();
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

fn version(device_id: &str, ts: u64) -> Value {
    json!({ "device_id": device_id, "version": ts, "timestamp_ms": ts })
}

/// Обёртка запроса: `key` — одно из полей `PutYnisonStateRequest`.
fn envelope(device_id: &str, key: &str, body: Value, ts: u64) -> Value {
    let mut request = serde_json::Map::new();
    request.insert(key.into(), body);
    request.insert("rid".into(), format!("{device_id}-{ts}").into());
    request.insert("player_action_timestamp_ms".into(), ts.into());
    request.insert("activity_interception_type".into(), "DO_NOT_INTERCEPT_BY_DEFAULT".into());
    Value::Object(request)
}

/// Позиция не больше длительности: иначе сервер отвечает ошибкой 400030001 и обрывает связь.
/// Неизвестная длительность (0) — позиция 0.
fn status(device_id: &str, paused: bool, progress_ms: u64, duration_ms: u64, speed: f64, ts: u64) -> Value {
    let progress_ms = progress_ms.min(duration_ms);
    json!({
        "duration_ms": duration_ms,
        "paused": paused,
        "playback_speed": speed,
        "progress_ms": progress_ms,
        "version": version(device_id, ts),
    })
}

/// Очередь, как её видят другие клиенты.
fn queue_json(now: &Now, version: &Value) -> Value {
    let radio = now.entity_type == "RADIO";
    let list: Vec<Value> = now
        .tracks
        .iter()
        .map(|t| {
            let mut v = json!({
                "playable_id": t.id,
                "album_id_optional": t.album_id,
                "playable_type": "TRACK",
                "from": now.from,
                "title": t.title,
            });
            if radio {
                v["track_info"] = json!({ "track_source_key": 0 });
            }
            v
        })
        .collect();
    let mut queue = json!({
        "current_playable_index": now.index,
        "entity_id": now.entity_id,
        "entity_type": now.entity_type,
        "playable_list": list,
        "options": { "repeat_mode": "NONE" },
        "entity_context": "BASED_ON_ENTITY_BY_DEFAULT",
        "version": version,
        "from_optional": now.from,
    });
    if radio && !now.session.is_empty() {
        let next: Vec<Value> = list.iter().skip(now.index + 1).cloned().collect();
        queue["adding_options_optional"] = json!({ "radio_options": { "session_id": now.session } });
        queue["queue"] = json!({
            "wave_queue": {
                "recommended_playable_list": next,
                "live_playable_index": now.index,
                "entity_options": {
                    "wave_entity_optional": { "session_id": now.session, "seeds": [] },
                    "track_sources": [{ "key": 0, "wave_source": { "source_type": "ONLINE_BY_DEFAULT" } }],
                },
            },
        });
    }
    queue
}

fn player_state(device_id: &str, now: &Now, paused: bool, ts: u64) -> Value {
    json!({
        "player_state": {
            "player_queue": queue_json(now, &version(device_id, ts)),
            "status": status(device_id, paused, now.progress_ms, now.duration_ms, 1.0, ts),
        },
    })
}

/// Соединение пульта: он не играет сам, но управляет другими и их видит. Один device_id — одно
/// соединение, поэтому id свой, чтобы `publish` и `playing` его не выбивали.
pub(crate) fn connect_remote(token: &str, cancelled: &dyn Fn() -> bool) -> Result<(Socket, Value), Fail> {
    let id = remote_id();
    connect(token, &id, &hello(&id, true), cancelled)
}

/// Соединение приёмника: под настоящим `device_id`, видимое в списке колонок и умеющее играть.
/// Один id — одно соединение, поэтому остальной код Ynison при живой связи этим id не пользуется.
pub(crate) fn connect_receiver(token: &str, name: &str, volume: f32, cancelled: &dyn Fn() -> bool) -> Result<(Socket, Value), Fail> {
    let id = device_id();
    connect(token, &id, &hello_receiver(&id, name, volume), cancelled)
}

/// Соединение с Ynison и текущее состояние, которое сервер присылает первым. `cancelled`
/// проверяется перед регистрацией: закрытый Link не должен появиться в списке устройств.
fn connect(token: &str, device_id: &str, hello: &Value, cancelled: &dyn Fn() -> bool) -> Result<(Socket, Value), Fail> {
    let info = json!({ "app_name": "Chrome", "type": 1 }).to_string();
    let mut protocol = json!({ "Ynison-Device-Id": device_id, "Ynison-Device-Info": info });
    let mut redirect = open(REDIRECT, token, &protocol)?;
    let to = read_json(&mut redirect)?;
    let _ = redirect.close(None);
    // Редиректор тоже отвечает ошибкой: с просьбой подождать или с отказом токена.
    if let Some(err) = server_error(&to) {
        return Err(if err.unauthorized { Fail::Denied(err.message) } else { Fail::Server(err) });
    }
    let host = to.get("host").and_then(Value::as_str).ok_or("ynison: нет host")?;
    protocol["Ynison-Redirect-Ticket"] = to.get("redirect_ticket").cloned().unwrap_or_default();
    protocol["Ynison-Session-Id"] = to.get("session_id").cloned().unwrap_or_default();
    if cancelled() {
        return Err(Fail::Cancelled);
    }

    let mut ws = open(&format!("wss://{host}/ynison_state.YnisonStateService/PutYnisonState"), token, &protocol)?;
    // Закрыли, пока открывался сокет: с hello в списке устройств появляться незачем.
    if cancelled() {
        let _ = ws.close(None);
        return Err(Fail::Cancelled);
    }
    ws.send(Message::text(hello.to_string())).map_err(|e| format!("ynison: {e}"))?;
    let state = read_json(&mut ws)?;
    Ok((ws, state))
}

/// Отказ рукопожатия по токену: `Authorization` не принят.
fn denied(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Http(r) if matches!(r.status().as_u16(), 401 | 403))
}

fn open(url: &str, token: &str, protocol: &Value) -> Result<Socket, Fail> {
    let header = |v: String| HeaderValue::from_str(&v).map_err(|e| format!("ynison: {e}"));
    let mut req = url.into_client_request().map_err(|e| format!("ynison: {e}"))?;
    let h = req.headers_mut();
    h.insert("Sec-WebSocket-Protocol", header(format!("Bearer, v2, {protocol}"))?);
    h.insert("Origin", HeaderValue::from_static("https://music.yandex.ru"));
    h.insert("Authorization", header(format!("OAuth {token}"))?);
    let uri = req.uri();
    let host = uri.host().ok_or("ynison: нет хоста")?;
    let addr = (host, uri.port_u16().unwrap_or(443))
        .to_socket_addrs()
        .map_err(|e| format!("ynison: {e}"))?
        .next()
        .ok_or("ynison: адрес не найден")?;
    let tcp = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|e| format!("ynison: {e}"))?;
    tcp.set_read_timeout(Some(TIMEOUT)).map_err(|e| format!("ynison: {e}"))?;
    tcp.set_write_timeout(Some(TIMEOUT)).map_err(|e| format!("ynison: {e}"))?;
    match tungstenite::client_tls_with_config(req, tcp, None, Some(tungstenite::Connector::Rustls(crate::net::tls()))) {
        Ok((ws, _)) => Ok(ws),
        Err(e) if matches!(&e, tungstenite::HandshakeError::Failure(f) if denied(f)) => Err(Fail::Denied(format!("ynison: {e}"))),
        Err(e) => Err(Fail::Other(format!("ynison: {e}"))),
    }
}

fn read_json(ws: &mut Socket) -> Res<Value> {
    loop {
        match ws.read().map_err(|e| format!("ynison: {e}"))? {
            Message::Text(t) => return serde_json::from_str(&t).map_err(|e| format!("ynison: {e}")),
            Message::Close(f) => return Err(format!("ynison закрыл соединение: {f:?}")),
            _ => {}
        }
    }
}

/// Первое сообщение: пустая очередь с нулевой версией, поэтому сервер оставляет свою.
/// Устройство «тень»: в чужих списках его нет. `remote` — пульт: уже не тень (тень не может менять
/// активное устройство, сервер обрывает связь), но играть не умеет, поэтому в списках его не показывают.
fn hello(device_id: &str, remote: bool) -> Value {
    let version = json!({ "device_id": device_id, "version": 0, "timestamp_ms": 0 });
    json!({
        "update_full_state": {
            "player_state": {
                "player_queue": {
                    "current_playable_index": -1,
                    "entity_id": "",
                    "entity_type": "VARIOUS",
                    "playable_list": [],
                    "options": { "repeat_mode": "NONE" },
                    "entity_context": "BASED_ON_ENTITY_BY_DEFAULT",
                    "version": version,
                    "from_optional": "",
                },
                "status": {
                    "duration_ms": 0,
                    "paused": true,
                    "playback_speed": 1,
                    "progress_ms": 0,
                    "version": version,
                },
            },
            "device": {
                "capabilities": { "can_be_player": false, "can_be_remote_controller": remote, "volume_granularity": 0 },
                "info": { "device_id": device_id, "type": "WEB", "title": "Яндекс Музыка RS", "app_name": "Chrome" },
                "volume_info": { "volume": 0 },
                "is_shadow": !remote,
            },
            "is_currently_active": false,
        },
        "rid": device_id,
        "player_action_timestamp_ms": 0,
        "activity_interception_type": "DO_NOT_INTERCEPT_BY_DEFAULT",
    })
}

/// Регистрация приёмника: та же пустая очередь с нулевой версией (чужую не затираем), но устройство
/// видимое, умеет играть и менять громкость в 100 делений.
fn hello_receiver(device_id: &str, name: &str, volume: f32) -> Value {
    let mut msg = hello(device_id, true);
    let device = &mut msg["update_full_state"]["device"];
    if let Some(d) = device.as_object_mut() {
        d.remove("is_shadow");
    }
    let volume = (f64::from(volume.clamp(0.0, 1.0)) * 1e4).round() / 1e4;
    device["capabilities"] = json!({ "can_be_player": true, "can_be_remote_controller": true, "volume_granularity": 100 });
    device["info"]["title"] = name.into();
    device["volume"] = volume.into();
    device["volume_info"] = json!({ "volume": volume });
    msg
}

fn parse(state: &Value) -> Option<Playing> {
    parse_state(state, &[])?.playing()
}

/// Вид устройства в списке.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeviceKind {
    #[default]
    Other,
    /// Браузер или приложение на компьютере.
    Computer,
    Phone,
    Speaker,
    Tv,
    Watch,
}

impl DeviceKind {
    /// `DeviceInfo.type`: сервер присылает имя значения, на всякий случай принимаем и номер.
    fn parse(v: Option<&Value>) -> Self {
        let name = match v {
            Some(Value::String(s)) => s.as_str(),
            Some(Value::Number(n)) => match n.as_u64() {
                Some(1 | 9) => "WEB",
                Some(2 | 3) => "ANDROID",
                Some(4) => "SMART_SPEAKER",
                Some(5..=7) => "WEB_TV",
                Some(8) => "ANDROID_WEAR",
                _ => "",
            },
            _ => "",
        };
        match name {
            "WEB" | "WEB_DESKTOP" => Self::Computer,
            "ANDROID" | "IOS" => Self::Phone,
            "SMART_SPEAKER" => Self::Speaker,
            "WEB_TV" | "ANDROID_TV" | "APPLE_TV" => Self::Tv,
            "ANDROID_WEAR" => Self::Watch,
            _ => Self::Other,
        }
    }
}

/// Устройство из общего списка Ynison.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub title: String,
    pub kind: DeviceKind,
    /// Может ли оно играть, а не только управлять.
    pub can_play: bool,
    pub offline: bool,
    /// От 0 до 1.
    pub volume: f32,
    /// Число делений шкалы громкости; 0 — громкость издалека не меняется.
    pub volume_steps: u32,
}

impl Device {
    pub fn can_set_volume(&self) -> bool {
        self.volume_steps > 0
    }

    fn parse(v: &Value, own: &[&str]) -> Option<Self> {
        let info = v.get("info")?;
        let text = |k: &str| info.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let id = text("device_id");
        let shadow = v.get("is_shadow").and_then(Value::as_bool).unwrap_or(false);
        if id.is_empty() || shadow || own.contains(&id.as_str()) {
            return None;
        }
        let caps = v.get("capabilities");
        let flag = |k: &str| caps.and_then(|c| c.get(k)).and_then(Value::as_bool).unwrap_or(false);
        // Пульты (в том числе наши) играть не умеют: на них не переключиться, в списке им не место.
        if !flag("can_be_player") {
            return None;
        }
        let volume = v.pointer("/volume_info/volume").or_else(|| v.get("volume")).and_then(as_f64).unwrap_or(0.0);
        let title = Some(text("title")).filter(|t| !t.is_empty()).unwrap_or_else(|| text("app_name"));
        Some(Self {
            id,
            title,
            kind: DeviceKind::parse(info.get("type")),
            can_play: flag("can_be_player"),
            offline: v.get("is_offline").and_then(Value::as_bool).unwrap_or(false),
            volume: volume.clamp(0.0, 1.0) as f32,
            volume_steps: caps.and_then(|c| c.get("volume_granularity")).and_then(as_u64).unwrap_or(0).min(1000) as u32,
        })
    }
}

impl OwnDevice {
    fn parse(v: &Value, own: &[&str]) -> Option<Self> {
        let id = v.pointer("/info/device_id").and_then(Value::as_str)?;
        if !own.contains(&id) {
            return None;
        }
        let volume = v.pointer("/volume_info/volume").or_else(|| v.get("volume")).and_then(as_f64).unwrap_or(0.0);
        let volume_by = v.pointer("/volume_info/version/device_id").and_then(Value::as_str).unwrap_or_default();
        Some(Self { id: id.to_string(), volume: volume.clamp(0.0, 1.0) as f32, volume_by: volume_by.to_string() })
    }
}

/// Строка очереди, которую играет устройство.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub album_id: String,
    pub title: String,
    /// Не трек (видеоклип и т. п.): приложение такое не играет.
    pub track: bool,
}

/// Наше устройство в общем списке: самих себя пульту не показываем, а приёмнику нужна своя громкость.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnDevice {
    pub id: String,
    /// От 0 до 1.
    pub volume: f32,
    /// Чья версия громкости: наша — эхо.
    pub volume_by: String,
}

/// Общее состояние Ynison глазами пульта.
#[derive(Clone, Debug)]
pub struct RemoteState {
    /// Без нас и без «теней».
    pub devices: Vec<Device>,
    pub active: Option<String>,
    pub entity_type: String,
    pub entity_id: String,
    pub items: Vec<Item>,
    /// Текущая строка `items`.
    pub index: Option<usize>,
    /// Порядок воспроизведения: с перемешиванием — индексы из `shuffle_optional`.
    pub order: Vec<usize>,
    pub paused: bool,
    pub progress_ms: u64,
    pub duration_ms: u64,
    pub speed: f64,
    /// Кто последним менял очередь и её номер версии: по автору приёмник отличает эхо от чужой команды.
    pub queue_by: String,
    pub queue_version: u64,
    /// То же для статуса (пауза, позиция); у статуса, пересланного сервером, автор бывает пустым.
    pub status_by: String,
    pub status_version: u64,
    /// `NONE`, `ONE` или `ALL`.
    pub repeat: String,
    pub shuffled: bool,
    /// Наши записи из списка устройств (в `devices` их нет).
    pub own: Vec<OwnDevice>,
    /// Очередь как пришла: ответы собираются из неё, меняя только нужное.
    queue: Value,
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn as_f64(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Разобрать общее состояние. `own` — наши id: себя в списке устройств не показываем.
pub fn parse_state(state: &Value, own: &[&str]) -> Option<RemoteState> {
    let player = state.get("player_state")?;
    let queue = player.get("player_queue")?;
    let status = player.get("status").unwrap_or(&Value::Null);
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let items: Vec<Item> = queue
        .get("playable_list")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|p| Item {
                    id: text(p, "playable_id"),
                    album_id: text(p, "album_id_optional"),
                    title: text(p, "title"),
                    track: p.get("playable_type").and_then(Value::as_str) == Some("TRACK"),
                })
                .collect()
        })
        .unwrap_or_default();
    let index = queue.get("current_playable_index").and_then(Value::as_i64).and_then(|i| usize::try_from(i).ok()).filter(|i| *i < items.len());
    // Порядок годится, только если это перестановка всей очереди.
    let order = queue
        .pointer("/shuffle_optional/playable_indices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| as_u64(v).map(|i| i as usize)).collect::<Vec<_>>())
        .filter(|o| o.len() == items.len() && o.iter().all(|i| *i < items.len()))
        .unwrap_or_else(|| (0..items.len()).collect());
    let devices = state
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|d| Device::parse(d, own)).collect())
        .unwrap_or_default();
    let own_devices = state
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|d| OwnDevice::parse(d, own)).collect())
        .unwrap_or_default();
    let version_of = |v: &Value| {
        let by = v.pointer("/version/device_id").and_then(Value::as_str).unwrap_or_default().to_string();
        (by, v.pointer("/version/version").and_then(as_u64).unwrap_or(0))
    };
    let (queue_by, queue_version) = version_of(queue);
    let (status_by, status_version) = version_of(status);
    let shuffled = queue.pointer("/shuffle_optional/playable_indices").is_some() && order.iter().enumerate().any(|(i, o)| i != *o);
    let speed = status.get("playback_speed").and_then(as_f64).filter(|s| *s > 0.0).unwrap_or(1.0);
    Some(RemoteState {
        devices,
        active: state.get("active_device_id_optional").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from),
        entity_type: text(queue, "entity_type"),
        entity_id: text(queue, "entity_id"),
        items,
        index,
        order,
        paused: status.get("paused").and_then(Value::as_bool).unwrap_or(true),
        progress_ms: status.get("progress_ms").and_then(as_u64).unwrap_or(0),
        duration_ms: status.get("duration_ms").and_then(as_u64).unwrap_or(0),
        speed,
        queue_by,
        queue_version,
        status_by,
        status_version,
        repeat: queue.pointer("/options/repeat_mode").and_then(Value::as_str).unwrap_or("NONE").to_string(),
        shuffled,
        own: own_devices,
        queue: queue.clone(),
    })
}

impl RemoteState {
    pub fn current(&self) -> Option<&Item> {
        self.items.get(self.index?)
    }

    pub fn device(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// Позиция через `elapsed` после получения состояния. Часы сервера не нужны: у них свой уход.
    pub fn position_ms(&self, elapsed: Duration) -> u64 {
        let mut ms = self.progress_ms;
        if !self.paused {
            ms += (elapsed.as_millis() as f64 * self.speed) as u64;
        }
        if self.duration_ms > 0 {
            ms = ms.min(self.duration_ms);
        }
        ms
    }

    /// Строка очереди на `delta` шагов от текущей в порядке воспроизведения; за краем очереди — `None`.
    pub fn neighbour(&self, delta: i32) -> Option<usize> {
        let at = self.order.iter().position(|i| Some(*i) == self.index)?;
        self.order.get(usize::try_from(at as i64 + i64::from(delta)).ok()?).copied()
    }

    /// Номера строк `items` — ближайшие `limit` после текущей в порядке воспроизведения.
    pub fn upcoming(&self, limit: usize) -> Vec<usize> {
        let Some(at) = self.order.iter().position(|i| Some(*i) == self.index) else { return Vec::new() };
        self.order[at + 1..].iter().take(limit).copied().collect()
    }

    /// То же, что отдаёт `playing`: что играет устройство, чтобы продолжить здесь.
    pub fn playing(&self) -> Option<Playing> {
        let selected = self.index?;
        if !self.items[selected].track {
            return None;
        }
        Some(Playing {
            entity_type: self.entity_type.clone(),
            entity_id: self.entity_id.clone(),
            track_ids: self.items.iter().filter(|p| p.track).map(|p| p.id.clone()).collect(),
            index: self.items[..selected].iter().filter(|p| p.track).count(),
            progress_ms: self.progress_ms,
        })
    }
}

/// Постоянный id пульта, производный от `device_id`.
pub fn remote_id() -> String {
    remote_id_of(&device_id())
}

fn remote_id_of(id: &str) -> String {
    match u128::from_str_radix(id, 16) {
        Ok(n) if id.len() == 32 => format!("{:032x}", n ^ 0x7265_6d6f_7465),
        _ => format!("{id}-r"),
    }
}

/// Оба наших id: по ним себя в списке устройств не показываем.
pub fn own_ids() -> [String; 2] {
    let id = device_id();
    [remote_id_of(&id), id]
}

/// Играть или поставить на паузу, не сдвигая трек.
pub fn set_paused(device_id: &str, st: &RemoteState, paused: bool, elapsed: Duration) -> Value {
    playing_status(device_id, st, paused, st.position_ms(elapsed))
}

/// Перемотка; пауза остаётся как была.
pub fn seek(device_id: &str, st: &RemoteState, progress_ms: u64) -> Value {
    playing_status(device_id, st, st.paused, progress_ms)
}

fn playing_status(device_id: &str, st: &RemoteState, paused: bool, progress_ms: u64) -> Value {
    let ts = stamp();
    let body = json!({ "playing_status": status(device_id, paused, progress_ms, st.duration_ms, st.speed, ts) });
    envelope(device_id, "update_playing_status", body, ts)
}

/// Перейти к строке очереди. Длина нового трека неизвестна: её допишет устройство.
pub fn change_track(device_id: &str, st: &RemoteState, index: usize) -> Value {
    let ts = stamp();
    let mut queue = st.queue.clone();
    queue["current_playable_index"] = index.into();
    queue["version"] = version(device_id, ts);
    let body = json!({ "player_state": { "player_queue": queue, "status": status(device_id, st.paused, 0, 0, st.speed, ts) } });
    envelope(device_id, "update_player_state", body, ts)
}

/// Соседний трек; за краем очереди — `None`.
pub fn step(device_id: &str, st: &RemoteState, delta: i32) -> Option<Value> {
    Some(change_track(device_id, st, st.neighbour(delta)?))
}

/// Громкость устройства; шкала — деления устройства, как у сайта.
pub fn set_volume(device_id: &str, target: &Device, volume: f32) -> Value {
    let ts = stamp();
    let mut v = f64::from(volume.clamp(0.0, 1.0));
    if target.volume_steps > 0 {
        let steps = f64::from(target.volume_steps);
        v = (v * steps).round() / steps;
    }
    let v = (v * 1e4).round() / 1e4;
    let body = json!({ "device_id": target.id, "volume_info": { "volume": v, "version": version(device_id, ts) } });
    envelope(device_id, "update_volume_info", body, ts)
}

/// Выбрать устройство, которое играет; `None` — никакое.
pub fn set_active(device_id: &str, target: Option<&str>) -> Value {
    let ts = stamp();
    envelope(device_id, "update_active_device", json!({ "device_id_optional": target }), ts)
}

/// Приёмник сообщает статус. Воспроизведение, начатое нами, делает нас активными, только если
/// активного нет: чужую игру оно не перехватывает.
pub fn report_status(device_id: &str, paused: bool, progress_ms: u64, duration_ms: u64) -> Value {
    let ts = stamp();
    let body = json!({ "playing_status": status(device_id, paused, progress_ms, duration_ms, 1.0, ts) });
    let msg = envelope(device_id, "update_playing_status", body, ts);
    if paused { msg } else { intercept_if_idle(msg) }
}

/// Очередь и статус целиком: приёмник сообщает смену трека и «что играет здесь», пульт отправляет
/// новую очередь устройству (играет сразу, если `paused` ложно).
pub fn report_state(device_id: &str, now: &Now, paused: bool) -> Value {
    let ts = stamp();
    envelope(device_id, "update_player_state", player_state(device_id, now, paused, ts), ts)
}

/// Повтор и порядок в очереди из `report_state`: `Now` их не знает. `order` — перестановка всех
/// индексов списка, как в `shuffle_optional`; `None` — без перемешивания.
pub fn with_queue_options(mut msg: Value, repeat_mode: &str, order: Option<&[usize]>) -> Value {
    if let Some(queue) = msg.pointer_mut("/update_player_state/player_state/player_queue") {
        queue["options"]["repeat_mode"] = repeat_mode.into();
        if let Some(order) = order {
            queue["shuffle_optional"] = json!({ "playable_indices": order });
        }
    }
    msg
}

/// Действие сработает, только если сейчас нет активного устройства.
pub fn intercept_if_idle(mut msg: Value) -> Value {
    msg["activity_interception_type"] = "INTERCEPT_IF_NO_ONE_ACTIVE".into();
    msg
}

/// Передать устройству то, что играет здесь: очередь на паузе, выбор устройства, снятие паузы.
/// Порядок важен: устройство должно получить очередь до того, как станет активным.
pub fn take_over(device_id: &str, target: &str, now: &Now) -> [Value; 3] {
    let ts = stamp();
    let queue = envelope(device_id, "update_player_state", player_state(device_id, now, true, ts), ts);
    let active = set_active(device_id, Some(target));
    let ts = stamp();
    let body = json!({ "playing_status": status(device_id, false, now.progress_ms, now.duration_ms, 1.0, ts) });
    [queue, active, envelope(device_id, "update_playing_status", body, ts)]
}

/// Ошибка из кадра `{"error": …}`.
#[derive(Debug, PartialEq)]
pub struct ServerError {
    pub message: String,
    /// Возвращаться бессмысленно: токен не принят, устройство вытеснено или сервер просит не приходить.
    pub terminal: bool,
    /// Паузы перед повторами, которые сервер просит выдерживать.
    pub backoff_ms: Vec<u64>,
    /// Токен не принят.
    pub unauthorized: bool,
    /// Это же устройство подключилось ещё раз.
    pub displaced: bool,
    /// Сервер просит не приходить столько секунд (0 — не просит).
    pub go_away_secs: u64,
    /// Сервер перебалансирует или не обслуживает: подключаться снова сразу.
    pub rebalance: bool,
}

/// Код вытеснения: то же устройство подключилось ещё раз.
const DISPLACED: &str = "400090001";
/// Перебалансировка и «не обслуживается»: возвращаться сразу.
const REBALANCE: [&str; 2] = ["300100001", "300100002"];

pub fn server_error(frame: &Value) -> Option<ServerError> {
    let error = frame.get("error").filter(|e| e.is_object())?;
    let details = ["details", "extra_headers"]
        .iter()
        .filter_map(|k| error.get(*k).filter(|d| d.as_object().is_some_and(|o| !o.is_empty())))
        .next();
    let detail = |k: &str| details.and_then(|d| d.get(k));
    let code = |k: &str| error.get(k).and_then(as_u64);
    let unauthorized = matches!(code("grpc_code"), Some(16 | 7)) || matches!(code("http_code"), Some(401 | 403));
    let displaced = detail("ynison-error-code").and_then(Value::as_str) == Some(DISPLACED);
    let go_away_secs = detail("ynison-go-away-for-seconds").and_then(as_u64).unwrap_or(0);
    let go_away = go_away_secs > 0;
    let rebalance = detail("ynison-error-code").and_then(Value::as_str).is_some_and(|c| REBALANCE.contains(&c));
    let backoff_ms = detail("ynison-backoff-millis")
        .and_then(Value::as_str)
        .map(|s| s.split(':').filter_map(|p| p.parse().ok()).collect())
        .unwrap_or_default();
    let message = error.get("message").and_then(Value::as_str).filter(|m| !m.is_empty()).unwrap_or("ошибка Ynison");
    Some(ServerError { message: message.to_string(), terminal: unauthorized || displaced || go_away, backoff_ms, unauthorized, displaced, go_away_secs, rebalance })
}

/// Пауза перед попыткой `attempt` (с единицы): лестница сервера, а без неё — как у сайта.
pub fn reconnect_delay(attempt: u32, backoff_ms: &[u64]) -> Duration {
    const DEFAULT: [u64; 4] = [0, 1000, 5000, 30000];
    let steps: &[u64] = if backoff_ms.is_empty() { &DEFAULT } else { backoff_ms };
    Duration::from_millis(steps[(attempt.saturating_sub(1) as usize).min(steps.len() - 1)])
}

/// Пауза приёмника, который не сдаётся: лестница сервера, а когда она кончилась, — раз в пять минут.
pub fn reconnect_delay_forever(attempt: u32, backoff_ms: &[u64]) -> Duration {
    let steps = if backoff_ms.is_empty() { 4 } else { backoff_ms.len() };
    if attempt as usize > steps {
        return Duration::from_secs(300);
    }
    reconnect_delay(attempt, backoff_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn device(id: &str, kind: &str, play: bool, volume: f64, steps: u32) -> Value {
        json!({
            "info": { "device_id": id, "title": format!("Устройство {id}"), "type": kind, "app_name": "app" },
            "capabilities": { "can_be_player": play, "can_be_remote_controller": true, "volume_granularity": steps },
            "volume_info": { "volume": volume },
            "is_offline": false,
        })
    }

    fn state() -> Value {
        let mut shadow = device("shadow", "WEB", false, 0.0, 0);
        shadow["is_shadow"] = true.into();
        let mut off = device("tv", "ANDROID_TV", true, 0.2, 10);
        off["is_offline"] = true.into();
        let item = |id: &str, kind: &str| json!({ "playable_id": id, "album_id_optional": "9", "playable_type": kind, "title": format!("t{id}") });
        json!({
            "player_state": {
                "status": { "paused": false, "progress_ms": "10000", "duration_ms": 200000, "playback_speed": 1.0 },
                "player_queue": {
                    "entity_type": "PLAYLIST", "entity_id": "1:2", "current_playable_index": 1,
                    "playable_list": [item("a", "TRACK"), item("b", "TRACK"), item("c", "VIDEO_CLIP"), item("d", "TRACK")],
                    "shuffle_optional": { "playable_indices": [3, 1, 0, 2] },
                },
            },
            "devices": [
                device("me", "WEB", false, 0.0, 0), device("me-r", "WEB", false, 0.0, 0), shadow,
                device("phone", "IOS", true, 0.5, 20), device("mini", "SMART_SPEAKER", true, 0.3, 0), off,
            ],
            "active_device_id_optional": "phone",
        })
    }

    fn remote() -> RemoteState {
        parse_state(&state(), &["me", "me-r"]).unwrap()
    }

    fn now(n: usize, index: usize) -> Now {
        let track = |i: usize| Playable { id: format!("t{i}"), album_id: "1".into(), title: format!("Трек {i}") };
        Now {
            entity_type: "PLAYLIST",
            entity_id: "1:3".into(),
            from: "desktop-playlist-playlist-default".into(),
            tracks: (0..n).map(track).collect(),
            index,
            progress_ms: 42_000,
            duration_ms: 180_000,
            session: String::new(),
        }
    }

    #[test]
    fn parses_devices_without_ourselves_and_shadows() {
        let st = remote();
        let ids: Vec<_> = st.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["phone", "mini", "tv"]);
        let phone = st.device("phone").unwrap();
        assert_eq!((phone.kind, phone.can_play, phone.offline, phone.can_set_volume()), (DeviceKind::Phone, true, false, true));
        assert_eq!((phone.volume, phone.volume_steps, phone.title.as_str()), (0.5, 20, "Устройство phone"));
        assert_eq!(st.device("mini").unwrap().kind, DeviceKind::Speaker);
        assert!(!st.device("mini").unwrap().can_set_volume());
        let tv = st.device("tv").unwrap();
        assert!(tv.offline && tv.kind == DeviceKind::Tv);
        assert_eq!(st.active.as_deref(), Some("phone"));
    }

    #[test]
    fn device_kind_accepts_numbers_and_unknown_names() {
        assert_eq!(DeviceKind::parse(Some(&json!(3))), DeviceKind::Phone);
        assert_eq!(DeviceKind::parse(Some(&json!(9))), DeviceKind::Computer);
        assert_eq!(DeviceKind::parse(Some(&json!("ANDROID_WEAR"))), DeviceKind::Watch);
        assert_eq!(DeviceKind::parse(Some(&json!("FRIDGE"))), DeviceKind::Other);
        assert_eq!(DeviceKind::parse(None), DeviceKind::Other);
    }

    #[test]
    fn parses_player_with_shuffled_order() {
        let st = remote();
        assert_eq!((st.paused, st.progress_ms, st.duration_ms), (false, 10_000, 200_000));
        assert_eq!(st.current().map(|i| i.id.as_str()), Some("b"));
        assert_eq!(st.order, [3, 1, 0, 2]);
        // По перемешанному порядку после «b» идут «a» и клип.
        assert_eq!(st.upcoming(10), [0, 2]);
        assert_eq!(st.upcoming(1), [0]);
        assert_eq!(st.neighbour(-1), Some(3));
        assert_eq!(st.neighbour(1), Some(0));
        assert_eq!(st.neighbour(3), None);
        assert_eq!(st.neighbour(-2), None);
        let p = st.playing().unwrap();
        assert_eq!((p.track_ids.len(), p.index, p.progress_ms), (3, 1, 10_000));
    }

    #[test]
    fn broken_shuffle_falls_back_to_queue_order() {
        for bad in [json!([0, 1]), json!([0, 1, 2, 9]), json!([])] {
            let mut v = state();
            v["player_state"]["player_queue"]["shuffle_optional"]["playable_indices"] = bad;
            assert_eq!(parse_state(&v, &[]).unwrap().order, [0, 1, 2, 3]);
        }
        let mut v = state();
        v["player_state"]["player_queue"].as_object_mut().unwrap().remove("shuffle_optional");
        assert_eq!(parse_state(&v, &[]).unwrap().neighbour(1), Some(2));
    }

    #[test]
    fn empty_state_has_no_current_track() {
        let v = json!({ "player_state": { "player_queue": { "current_playable_index": -1, "playable_list": [] }, "status": {} } });
        let st = parse_state(&v, &[]).unwrap();
        assert!(st.current().is_none() && st.playing().is_none() && st.upcoming(5).is_empty());
        assert!(st.paused, "без статуса считаем, что на паузе");
        assert!(parse_state(&json!({}), &[]).is_none());
    }

    #[test]
    fn position_grows_from_receipt_only_while_playing() {
        let mut st = remote();
        let s = |n| Duration::from_secs(n);
        assert_eq!(st.position_ms(s(5)), 15_000);
        st.speed = 2.0;
        assert_eq!(st.position_ms(s(5)), 20_000);
        assert_eq!(st.position_ms(s(500)), 200_000, "не дальше длительности");
        st.paused = true;
        assert_eq!(st.position_ms(s(5)), 10_000);
        st.duration_ms = 0;
        st.paused = false;
        assert_eq!(st.position_ms(s(1000)), 2_010_000, "длительность неизвестна — без предела");
    }

    fn body<'a>(msg: &'a Value, key: &str) -> &'a Value {
        let found: Vec<_> = ["update_full_state", "update_active_device", "update_playing_status", "update_player_state", "update_volume_info"]
            .into_iter()
            .filter(|k| msg.get(*k).is_some())
            .collect();
        assert_eq!(found, [key], "в запросе одно поле действия");
        assert!(msg["rid"].as_str().unwrap().starts_with("me-r-"));
        assert!(msg["player_action_timestamp_ms"].as_u64().unwrap() > 0);
        assert_eq!(msg["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
        &msg[key]
    }

    #[test]
    fn pause_message_keeps_the_current_position() {
        let st = remote();
        let msg = set_paused("me-r", &st, true, Duration::from_secs(3));
        let status = &body(&msg, "update_playing_status")["playing_status"];
        assert_eq!((status["paused"].clone(), status["progress_ms"].clone(), status["duration_ms"].clone()), (true.into(), 13_000.into(), 200_000.into()));
        assert_eq!(status["version"]["device_id"], "me-r");
        let msg = seek("me-r", &st, 99_000);
        let status = &body(&msg, "update_playing_status")["playing_status"];
        assert_eq!((status["paused"].clone(), status["progress_ms"].clone()), (false.into(), 99_000.into()));
    }

    #[test]
    fn step_follows_playback_order_and_stops_at_the_edges() {
        let st = remote();
        let msg = step("me-r", &st, 1).unwrap();
        let state = &body(&msg, "update_player_state")["player_state"];
        assert_eq!(state["player_queue"]["current_playable_index"], 0);
        assert_eq!(state["player_queue"]["playable_list"].as_array().unwrap().len(), 4, "очередь не теряется");
        assert_eq!(state["player_queue"]["shuffle_optional"]["playable_indices"], json!([3, 1, 0, 2]));
        assert_eq!((state["status"]["progress_ms"].clone(), state["status"]["paused"].clone()), (0.into(), false.into()));
        assert_eq!(body(&step("me-r", &st, -1).unwrap(), "update_player_state")["player_state"]["player_queue"]["current_playable_index"], 3);
        let mut first = st.clone();
        first.index = Some(3);
        assert!(step("me-r", &first, -1).is_none(), "перед первым в порядке воспроизведения ничего нет");
        let mut last = st.clone();
        last.index = Some(2);
        assert!(step("me-r", &last, 1).is_none());
        last.index = None;
        assert!(step("me-r", &last, 1).is_none(), "без текущего трека шагать некуда");
    }

    #[test]
    fn versions_only_grow() {
        let st = remote();
        let versions: Vec<u64> = (0..5).map(|_| seek("me-r", &st, 0)["update_playing_status"]["playing_status"]["version"]["version"].as_u64().unwrap()).collect();
        assert!(versions.windows(2).all(|w| w[0] < w[1]), "{versions:?}");
    }

    #[test]
    fn volume_is_clamped_and_snapped_to_device_steps() {
        let st = remote();
        let vol = |id: &str, v: f32| set_volume("me-r", st.device(id).unwrap(), v);
        let msg = vol("phone", 0.52);
        let info = &body(&msg, "update_volume_info");
        assert_eq!(info["device_id"], "phone");
        assert_eq!(info["volume_info"]["volume"], 0.5);
        assert_eq!(vol("phone", 3.0)["update_volume_info"]["volume_info"]["volume"], 1.0);
        assert_eq!(vol("phone", -1.0)["update_volume_info"]["volume_info"]["volume"], 0.0);
        assert_eq!(vol("mini", 0.4321)["update_volume_info"]["volume_info"]["volume"], 0.4321, "без делений — как есть");
    }

    #[test]
    fn active_device_message_can_clear_the_choice() {
        assert_eq!(body(&set_active("me-r", Some("phone")), "update_active_device")["device_id_optional"], "phone");
        assert!(body(&set_active("me-r", None), "update_active_device")["device_id_optional"].is_null());
    }

    #[test]
    fn take_over_sends_queue_then_device_then_play() {
        let [queue, active, play] = take_over("me-r", "phone", &now(3, 1));
        let state = &body(&queue, "update_player_state")["player_state"];
        assert_eq!(state["player_queue"]["current_playable_index"], 1);
        assert_eq!(state["player_queue"]["playable_list"].as_array().unwrap().len(), 3);
        assert_eq!(state["player_queue"]["entity_id"], "1:3");
        assert_eq!((state["status"]["paused"].clone(), state["status"]["progress_ms"].clone()), (true.into(), 42_000.into()));
        assert_eq!(body(&active, "update_active_device")["device_id_optional"], "phone");
        let status = &body(&play, "update_playing_status")["playing_status"];
        assert_eq!((status["paused"].clone(), status["progress_ms"].clone(), status["duration_ms"].clone()), (false.into(), 42_000.into(), 180_000.into()));
        let ts = |m: &Value| m["player_action_timestamp_ms"].as_u64().unwrap();
        assert!(ts(&queue) < ts(&active) && ts(&active) < ts(&play));
    }

    #[test]
    fn new_queue_plays_at_once_from_the_chosen_track() {
        let mut n = now(5, 4);
        n.progress_ms = 0;
        let msg = report_state("me-r", &n, false);
        let state = &body(&msg, "update_player_state")["player_state"];
        assert_eq!(state["player_queue"]["current_playable_index"], 4);
        assert_eq!((state["status"]["paused"].clone(), state["status"]["progress_ms"].clone()), (false.into(), 0.into()));
    }

    #[test]
    fn hello_marks_us_as_a_hidden_remote() {
        for (remote, id) in [(true, "me-r"), (false, "me")] {
            let h = &hello(id, remote)["update_full_state"];
            // Тень не может менять активное устройство (сервер обрывает связь), поэтому пульт — не тень.
            assert_eq!(h["device"]["is_shadow"], !remote);
            assert_eq!(h["device"]["capabilities"]["can_be_player"], false);
            assert_eq!(h["device"]["capabilities"]["can_be_remote_controller"], remote);
            assert_eq!(h["device"]["info"]["device_id"], id);
            assert_eq!(h["is_currently_active"], false);
            assert_eq!(h["player_state"]["player_queue"]["version"]["version"], 0, "чужую очередь не затираем");
        }
    }

    #[test]
    fn progress_never_exceeds_duration() {
        let s = |progress, duration| status("me", false, progress, duration, 1.0, 1);
        assert_eq!(s(20_000, 0)["progress_ms"], 0, "длительность неизвестна — позиция 0");
        assert_eq!(s(500_000, 200_000)["progress_ms"], 200_000);
        assert_eq!(s(5_000, 200_000)["progress_ms"], 5_000);
        let st = remote();
        let msg = set_paused("me-r", &RemoteState { duration_ms: 0, ..st }, false, Duration::from_secs(9));
        assert_eq!(body(&msg, "update_playing_status")["playing_status"]["progress_ms"], 0);
    }

    #[test]
    fn devices_that_cannot_play_are_not_listed() {
        let controller = json!({ "info": { "device_id": "c", "type": "WEB" }, "capabilities": { "can_be_player": false, "can_be_remote_controller": true } });
        assert!(Device::parse(&controller, &[]).is_none());
    }

    #[test]
    fn receiver_hello_is_visible_and_can_play() {
        let h = &hello_receiver("me", "Мак", 0.4)["update_full_state"];
        let device = &h["device"];
        assert!(device.get("is_shadow").is_none(), "приёмник виден в списке");
        assert_eq!(device["capabilities"]["can_be_player"], true);
        assert_eq!(device["capabilities"]["volume_granularity"], 100);
        assert_eq!((device["info"]["device_id"].clone(), device["info"]["title"].clone()), ("me".into(), "Мак".into()));
        assert_eq!(device["volume_info"]["volume"], 0.4);
        assert_eq!(h["player_state"]["player_queue"]["version"]["version"], 0, "чужую очередь не затираем");
        assert_eq!(h["is_currently_active"], false);
    }

    #[test]
    fn state_carries_authors_versions_and_our_own_volume() {
        let state = json!({
            "player_state": {
                "status": { "paused": true, "progress_ms": "5", "version": { "device_id": "phone", "version": "7" } },
                "player_queue": {
                    "playable_list": [{ "playable_id": "a", "playable_type": "TRACK" }, { "playable_id": "b", "playable_type": "TRACK" }],
                    "current_playable_index": 0, "options": { "repeat_mode": "ALL" },
                    "shuffle_optional": { "playable_indices": [1, 0] },
                    "version": { "device_id": "me", "version": 12 },
                },
            },
            "devices": [{ "info": { "device_id": "me" }, "volume_info": { "volume": 0.35, "version": { "device_id": "phone" } } }],
        });
        let st = parse_state(&state, &["me-r", "me"]).unwrap();
        assert_eq!((st.queue_by.as_str(), st.queue_version, st.status_by.as_str(), st.status_version), ("me", 12, "phone", 7));
        assert_eq!((st.repeat.as_str(), st.shuffled), ("ALL", true));
        assert!(st.devices.is_empty(), "себя в списке нет");
        assert_eq!(st.own, [OwnDevice { id: "me".into(), volume: 0.35, volume_by: "phone".into() }]);
    }

    #[test]
    fn receiver_reports_wake_the_server_only_when_nobody_plays() {
        let play = report_status("me", false, 5000, 100_000);
        assert_eq!(play["activity_interception_type"], "INTERCEPT_IF_NO_ONE_ACTIVE");
        assert_eq!(play["update_playing_status"]["playing_status"]["paused"], false);
        assert_eq!(report_status("me", true, 5000, 100_000)["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
        let state = report_state("me", &now(3, 2), false);
        assert_eq!(state["update_player_state"]["player_state"]["player_queue"]["current_playable_index"], 2);
        assert_eq!(state["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    }

    #[test]
    fn receiver_errors_say_what_to_wait_for() {
        let frame = |details: Value| json!({ "error": { "details": details } });
        let away = server_error(&frame(json!({ "ynison-go-away-for-seconds": "90" }))).unwrap();
        assert_eq!((away.go_away_secs, away.unauthorized, away.displaced, away.rebalance), (90, false, false, false));
        assert!(server_error(&frame(json!({ "ynison-error-code": "300100002" }))).unwrap().rebalance);
        assert!(server_error(&frame(json!({ "ynison-error-code": "400090001" }))).unwrap().displaced);
        assert!(server_error(&json!({ "error": { "grpc_code": 16 } })).unwrap().unauthorized);
    }

    #[test]
    fn receiver_never_gives_up_but_slows_down_to_five_minutes() {
        let secs = |a, b: &[u64]| reconnect_delay_forever(a, b).as_secs();
        assert_eq!([1, 2, 3, 4, 5, 50].map(|a| secs(a, &[])), [0, 1, 5, 30, 300, 300]);
        assert_eq!([1, 2, 3].map(|a| secs(a, &[10_000, 20_000])), [10, 20, 300]);
    }

    #[test]
    fn remote_id_is_stable_and_differs_from_device_id() {
        let id = "00112233445566778899aabbccddeeff";
        let remote = remote_id_of(id);
        assert_ne!(remote, id);
        assert_eq!(remote, remote_id_of(id));
        assert_eq!(remote.len(), 32);
        assert_eq!(remote_id_of("не-hex"), "не-hex-r");
    }

    #[test]
    fn server_errors_tell_final_from_retryable() {
        let frame = |e: Value| json!({ "error": e });
        assert!(server_error(&json!({ "player_state": {} })).is_none());
        let denied = server_error(&frame(json!({ "message": "нет", "grpc_code": 16 }))).unwrap();
        assert!(denied.terminal && denied.message == "нет");
        assert!(server_error(&frame(json!({ "http_code": "403" }))).unwrap().terminal);
        let displaced = frame(json!({ "details": { "ynison-error-code": "400090001" } }));
        assert!(server_error(&displaced).unwrap().terminal);
        let away = frame(json!({ "extra_headers": { "ynison-go-away-for-seconds": "60" } }));
        assert!(server_error(&away).unwrap().terminal);
        let busy = server_error(&frame(json!({ "message": "занято", "details": { "ynison-backoff-millis": "0:500:2000" } }))).unwrap();
        assert!(!busy.terminal);
        assert_eq!(busy.backoff_ms, [0, 500, 2000]);
        assert_eq!(server_error(&frame(json!({}))).unwrap().message, "ошибка Ynison");
    }

    #[test]
    fn reconnect_pause_grows_and_stops_at_the_last_step() {
        let secs = |a, b: &[u64]| reconnect_delay(a, b).as_millis();
        assert_eq!([1, 2, 3, 4, 9].map(|a| secs(a, &[])), [0, 1000, 5000, 30000, 30000]);
        assert_eq!([1, 2, 3].map(|a| secs(a, &[10, 20])), [10, 20, 20]);
        assert_eq!(secs(0, &[]), 0);
    }

    #[test]
    fn mixed_queue_keeps_the_selected_track() {
        let mut state = serde_json::json!({"player_state": {"status": {}, "player_queue": {
            "playable_list": [
                {"playable_type": "OTHER", "playable_id": "x"},
                {"playable_type": "TRACK", "playable_id": "a"},
                {"playable_type": "TRACK", "playable_id": "b"}
            ]
        }}});
        for (index, expected) in [(1, Some("a")), (2, Some("b")), (0, None), (3, None), (-1, None)] {
            state["player_state"]["player_queue"]["current_playable_index"] = index.into();
            let playing = super::parse(&state);
            assert_eq!(playing.as_ref().and_then(super::Playing::track_id), expected);
        }
    }

    /// Живой запрос с токеном из config.json: `cargo test ynison -- --ignored --nocapture`.
    /// Записывает текущий трек на 30-й секунде и проверяет, что сервер это запомнил.
    #[test]
    #[ignore]
    fn live_round_trip() {
        let token = crate::config::Config::load().token.expect("нужен вход");
        let device = super::device_id();
        let p = super::playing(&token, &device, &|| false).unwrap();
        println!("было: {} {} трек {:?} на {} мс", p.entity_type, p.entity_id, p.track_id(), p.progress_ms);
        let id = p.track_id().expect("ничего не играло").to_string();
        let now = super::Now {
            entity_type: if p.entity_type == "RADIO" { "RADIO" } else { "VARIOUS" },
            entity_id: p.entity_id.clone(),
            from: "desktop_win-radio-default".into(),
            tracks: vec![super::Playable { id: id.clone(), album_id: String::new(), title: String::new() }],
            index: 0,
            progress_ms: 30_000,
            duration_ms: 180_000,
            session: String::new(),
        };
        super::publish(&token, &device, &now).unwrap();
        let after = super::playing(&token, &device, &|| false).unwrap();
        println!("стало: {} {} трек {:?} на {} мс", after.entity_type, after.entity_id, after.track_id(), after.progress_ms);
        assert_eq!(after.track_id(), Some(id.as_str()));
        assert_eq!(after.progress_ms, 30_000);
    }
}
