//! Колонки Яндекса по их родному протоколу: список и ключ доступа — из облака, команды и состояние —
//! прямо с колонкой в локальной сети.

use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::{json, Value};
use tungstenite::client::IntoClientRequest;
use tungstenite::Connector;

use super::ynison::Socket;
use super::Res;

const LIST_URL: &str = "https://quasar.yandex.net/glagol/device_list";
const TOKEN_URL: &str = "https://quasar.yandex.net/glagol/token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// На все адреса колонки вместе (`reachable`) и на подключение к одному адресу.
const REACH: Duration = Duration::from_millis(1500);
const CONNECT: Duration = Duration::from_secs(3);
/// На рукопожатие и запись; чтение после подключения настраивает поток соединения.
const IO: Duration = Duration::from_secs(5);

/// Колонка аккаунта. Из ответа облака берём только нужное: рядом лежат координаты дома и закрытый ключ.
#[derive(Clone, PartialEq)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub platform: String,
    addrs: Vec<IpAddr>,
    port: u16,
    /// Сертификат колонки (DER): соединение принимаем только с ним.
    cert: Vec<u8>,
}

// Вручную: в журнал не должны попасть ни id, ни адреса, ни сертификат.
impl std::fmt::Debug for Station {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Station").field("name", &self.name).field("platform", &self.platform).finish_non_exhaustive()
    }
}

/// Что играет на колонке.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub playing: bool,
    /// Пусто — на колонке ничего нет.
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub progress_ms: u64,
    /// 0 — трек ещё загружается.
    pub duration_ms: u64,
    /// Как в Ynison: `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST`, `VARIOUS`.
    pub entity_type: String,
    pub entity_id: String,
    pub next: Option<String>,
    pub prev: Option<String>,
    /// От 0 до 1.
    pub volume: f32,
}

/// Почему не вышло связаться с облаком или колонкой.
#[derive(Debug)]
pub(crate) enum Fail {
    /// Облако не приняло токен колонок: нужен новый вход.
    Denied,
    Other(String),
}

/// Текст `Fail::Denied` в ошибке `stations`: по нему движок узнаёт, что нужен новый вход.
pub const DENIED: &str = "колонки: токен не принят, подключите колонки заново";

impl From<Fail> for String {
    fn from(f: Fail) -> Self {
        match f {
            Fail::Denied => DENIED.into(),
            Fail::Other(e) => e,
        }
    }
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Other(e)
    }
}

/// GET к облаку колонок. Токен уходит только на `quasar.yandex.net` (константы выше).
fn cloud(token: &str, url: &str, query: &[(&str, &str)]) -> Result<Value, Fail> {
    let net = |e: reqwest::Error| Fail::Other(format!("колонки: сеть: {}", crate::config::chain(&e.without_url())));
    let resp = crate::net::http()
        .get(url)
        .query(query)
        .timeout(HTTP_TIMEOUT)
        .header("Authorization", format!("OAuth {token}"))
        .send()
        .map_err(net)?;
    let status = resp.status();
    let body: Value = resp.json().unwrap_or(Value::Null);
    let invalid = body.get("message").and_then(Value::as_str) == Some("AUTH_TOKEN_INVALID");
    if matches!(status.as_u16(), 401 | 403) || invalid {
        return Err(Fail::Denied);
    }
    if !status.is_success() || body.get("status").and_then(Value::as_str) != Some("ok") {
        return Err(Fail::Other(format!("колонки: облако ответило HTTP {}", status.as_u16())));
    }
    Ok(body)
}

/// Колонки, которые есть в аккаунте. `token` — отдельный токен колонок (`auth::Access::Speakers`).
pub fn stations(token: &str) -> Res<Vec<Station>> {
    Ok(parse_stations(&cloud(token, LIST_URL, &[])?))
}

/// Только то, что можно слать команды: с адресом, портом и сертификатом. Телефоны из того же списка
/// (`iot_app_ios`) этого не имеют.
fn parse_stations(list: &Value) -> Vec<Station> {
    let text = |d: &Value, k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let devices = list.get("devices").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    devices
        .iter()
        .filter_map(|d| {
            let net = d.get("networkInfo")?;
            // Только IPv4: адрес IPv6 в URL с квадратными скобками rustls как имя не принимает.
            let addrs: Vec<IpAddr> = net
                .get("ip_addresses")?
                .as_array()?
                .iter()
                .filter_map(|a| a.as_str()?.parse::<IpAddr>().ok())
                .filter(IpAddr::is_ipv4)
                .collect();
            let port = u16::try_from(net.get("external_port")?.as_u64()?).ok().filter(|p| *p != 0)?;
            let cert = pem_to_der(d.pointer("/glagol/security/server_certificate")?.as_str()?)?;
            let id = text(d, "id");
            if addrs.is_empty() || id.is_empty() {
                return None;
            }
            Some(Station { id, name: text(d, "name"), platform: text(d, "platform"), addrs, port, cert })
        })
        .collect()
}

/// Первый сертификат из PEM в DER: base64 между строками BEGIN и END.
fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE-----"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    (!der.is_empty()).then_some(der)
}

/// Отвечает ли колонка в этой сети (не дольше полутора секунд на все адреса вместе).
pub fn reachable(station: &Station) -> bool {
    let (tx, rx) = mpsc::channel();
    for ip in &station.addrs {
        let (tx, addr) = (tx.clone(), SocketAddr::new(*ip, station.port));
        thread::spawn(move || {
            let _ = tx.send(TcpStream::connect_timeout(&addr, REACH).is_ok());
        });
    }
    drop(tx);
    let until = Instant::now() + REACH;
    // Ошибка чтения — вышло время или ответили все адреса.
    while let Ok(ok) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        if ok {
            return true;
        }
    }
    false
}

/// Проверка сертификата колонки: он самоподписанный, но облако отдаёт его заранее, поэтому
/// принимаем ровно его (байт в байт), а подпись рукопожатия проверяем как обычно.
#[derive(Debug)]
struct Pinned {
    cert: Vec<u8>,
    algs: WebPkiSupportedAlgorithms,
}

impl Pinned {
    fn new(cert: Vec<u8>) -> Self {
        Self { cert, algs: ring::default_provider().signature_verification_algorithms }
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if !self.cert.is_empty() && end_entity.as_ref() == self.cert.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

fn tls_config(cert: Vec<u8>) -> Res<Arc<ClientConfig>> {
    let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("колонки: TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned::new(cert)))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Ключ разговора с колонкой. Короткоживущий: брать заново при каждом подключении.
fn conversation_token(token: &str, station: &Station) -> Result<String, Fail> {
    let body = cloud(token, TOKEN_URL, &[("device_id", &station.id), ("platform", &station.platform)])?;
    body.get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Fail::Other("колонки: облако не дало ключ".into()))
}

/// Подключение к колонке и ключ для её сообщений. Сначала сокет (колонка не в сети — до облака
/// не доходим), потом ключ, чтобы он не успел постареть.
pub(crate) fn connect(token: &str, station: &Station) -> Result<(Socket, String), Fail> {
    let io = |e: std::io::Error| Fail::Other(format!("колонка: {e}"));
    let tcp = station
        .addrs
        .iter()
        .find_map(|ip| TcpStream::connect_timeout(&SocketAddr::new(*ip, station.port), CONNECT).ok())
        .ok_or_else(|| Fail::Other("колонка не отвечает".into()))?;
    tcp.set_nodelay(true).map_err(io)?;
    tcp.set_read_timeout(Some(IO)).map_err(io)?;
    tcp.set_write_timeout(Some(IO)).map_err(io)?;
    let ip = tcp.peer_addr().map_err(io)?.ip();
    let request = format!("wss://{ip}:{}/", station.port).into_client_request().map_err(|e| Fail::Other(format!("колонка: {e}")))?;
    let connector = Connector::Rustls(tls_config(station.cert.clone())?);
    let (ws, _) = tungstenite::client_tls_with_config(request, tcp, None, Some(connector)).map_err(|e| Fail::Other(format!("колонка: {e}")))?;
    let jwt = conversation_token(token, station)?;
    Ok((ws, jwt))
}

/// Сообщение для колонки: `id` — uuid4, по нему же придёт `requestId` ответа.
pub fn message(conversation_token: &str, id: &str, command: Value, sent_ms: u64) -> Value {
    json!({ "conversationToken": conversation_token, "id": id, "payload": command, "sentTime": sent_ms })
}

/// Ответ на команду: `requestId` и статус (`SUCCESS` — выполнена). Обычные кадры его не имеют.
pub fn reply(frame: &Value) -> Option<(&str, Option<&str>)> {
    Some((frame.get("requestId")?.as_str()?, frame.get("status").and_then(Value::as_str)))
}

/// Состояние колонки из кадра. `None` — в кадре нет `state`.
pub fn parse_frame(frame: &Value) -> Option<Frame> {
    let state = frame.get("state").filter(|s| s.is_object())?;
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let ms = |v: Option<&Value>| v.and_then(Value::as_f64).map_or(0, |s| (s * 1000.0).round().max(0.0) as u64);
    let mut f = Frame {
        playing: state.get("playing").and_then(Value::as_bool).unwrap_or(false),
        volume: state.get("volume").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0) as f32,
        ..Frame::default()
    };
    if let Some(p) = state.get("playerState").filter(|p| p.is_object()) {
        f.track_id = text(p.get("id"));
        f.title = text(p.get("title"));
        f.artist = text(p.get("subtitle"));
        f.progress_ms = ms(p.get("progress"));
        f.duration_ms = ms(p.get("duration"));
        if let Some(e) = p.get("entityInfo").filter(|e| e.is_object()) {
            f.entity_type = match text(e.get("type")).to_uppercase().as_str() {
                "TRACK" => "VARIOUS".into(),
                other => other.to_string(),
            };
            f.entity_id = text(e.get("id"));
            let neighbour = |k: &str| Some(text(e.get(k)?.get("id"))).filter(|id| !id.is_empty());
            f.next = neighbour("next");
            f.prev = neighbour("prev");
        }
    }
    Some(f)
}

fn command(name: &str) -> Value {
    json!({ "command": name })
}

/// Включить `entity` с трека `start`. `None` — такое колонке не передать.
pub fn play(entity_type: &str, entity_id: &str, start: Option<&str>) -> Option<Value> {
    let start = start.filter(|s| !s.is_empty());
    let kind = entity_type.to_lowercase();
    if entity_type == "VARIOUS" || entity_id.is_empty() {
        return Some(json!({ "command": "playMusic", "type": "track", "id": start? }));
    }
    if !matches!(kind.as_str(), "radio" | "playlist" | "album" | "artist") {
        return None;
    }
    let mut cmd = json!({ "command": "playMusic", "type": kind, "id": entity_id });
    if let Some(start) = start {
        cmd["startFromId"] = json!(start);
    }
    Some(cmd)
}

/// «stop» у колонки — пауза.
pub fn pause() -> Value {
    command("stop")
}

pub fn resume() -> Value {
    command("play")
}

pub fn next() -> Value {
    command("next")
}

pub fn prev() -> Value {
    command("prev")
}

/// Секунды от начала трека. Дробь режем до десятых: f32 иначе печатается хвостом `25.299999`.
pub fn seek(seconds: f32) -> Value {
    json!({ "command": "rewind", "position": (f64::from(seconds.max(0.0)) * 10.0).round() / 10.0 })
}

pub fn volume(volume: f32) -> Value {
    json!({ "command": "setVolume", "volume": (f64::from(volume.clamp(0.0, 1.0)) * 100.0).round() / 100.0 })
}

/// Первое сообщение после подключения: на него колонка отвечает полным кадром.
pub fn ping() -> Value {
    command("ping")
}

#[cfg(test)]
impl Station {
    pub fn for_test(id: &str, name: &str) -> Self {
        Self { id: id.into(), name: name.into(), platform: "yandexmini".into(), addrs: Vec::new(), port: 0, cert: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pem(der: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = b64.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
        format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n"))
    }

    #[test]
    fn list_keeps_only_speakers_with_address_port_and_certificate() {
        let der: Vec<u8> = (0..200u8).collect();
        let list = json!({ "status": "ok", "devices": [
            { "id": "a1", "name": "Мини", "platform": "yandexmini",
              "networkInfo": { "ip_addresses": ["192.0.2.10", "fe80::1", "не адрес"], "external_port": 1961, "ts": 1 },
              "glagol": { "security": { "server_certificate": pem(&der), "server_private_key": "секрет" } },
              "config": { "lat": 1.0 } },
            { "id": "p1", "name": "Телефон", "platform": "iot_app_ios", "glagol": { "security": { "server_certificate": pem(&der) } } },
            { "id": "a2", "name": "Без сертификата", "platform": "yandexmini", "networkInfo": { "ip_addresses": ["192.0.2.11"], "external_port": 1961 } },
        ]});
        let found = parse_stations(&list);
        assert_eq!(found.len(), 1);
        let s = &found[0];
        assert_eq!((s.id.as_str(), s.name.as_str(), s.platform.as_str(), s.port), ("a1", "Мини", "yandexmini", 1961));
        assert_eq!(s.addrs, ["192.0.2.10".parse::<IpAddr>().unwrap()]);
        assert_eq!(s.cert, der);
        assert!(parse_stations(&json!({ "status": "ok" })).is_empty());
    }

    #[test]
    fn debug_hides_certificate_addresses_and_id() {
        let mut s = Station::for_test("секретный-id", "Мини");
        s.addrs = vec!["192.0.2.10".parse().unwrap()];
        s.cert = vec![1, 2, 3];
        let shown = format!("{s:?}");
        assert!(shown.contains("Мини"));
        assert!(!shown.contains("192.0.2.10") && !shown.contains("секретный-id") && !shown.contains("[1, 2, 3]"));
    }

    #[test]
    fn pem_becomes_der() {
        let der = vec![0x30, 0x82, 0x01, 0x0a, 0xff, 0x00, 0x7f];
        assert_eq!(pem_to_der(&pem(&der)), Some(der.clone()));
        // Лишние строки до блока и CRLF не мешают.
        assert_eq!(pem_to_der(&format!("мусор\r\n{}", pem(&der).replace('\n', "\r\n"))), Some(der));
        assert_eq!(pem_to_der("не PEM"), None);
        assert_eq!(pem_to_der("-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----"), None);
    }

    #[test]
    fn only_the_announced_certificate_is_trusted() {
        let verifier = Pinned::new(vec![1, 2, 3, 4]);
        let name = ServerName::try_from("192.0.2.10").unwrap();
        let check = |cert: &[u8]| verifier.verify_server_cert(&CertificateDer::from(cert.to_vec()), &[], &name, &[], UnixTime::now());
        assert!(check(&[1, 2, 3, 4]).is_ok());
        assert!(check(&[1, 2, 3, 5]).is_err());
        assert!(check(&[1, 2, 3]).is_err());
        assert!(Pinned::new(Vec::new()).verify_server_cert(&CertificateDer::from(Vec::new()), &[], &name, &[], UnixTime::now()).is_err(), "пустой сертификат не подходит никому");
        assert!(tls_config(vec![1]).is_ok());
        assert!(!verifier.supported_verify_schemes().is_empty());
    }

    #[test]
    fn frame_while_playing() {
        let frame = json!({ "state": { "playing": true, "volume": 0.4, "playerState": {
            "id": "123", "title": "Песня", "subtitle": "Группа", "duration": 215.0, "progress": 12.3456,
            "entityInfo": { "type": "Playlist", "id": "1:2", "next": { "id": "124", "type": "Track" }, "prev": { "id": "", "type": "Track" },
                            "repeatMode": "None", "shuffled": false },
            "extra": { "stateType": "music" } } } });
        let f = parse_frame(&frame).unwrap();
        assert_eq!((f.playing, f.track_id.as_str(), f.title.as_str(), f.artist.as_str()), (true, "123", "Песня", "Группа"));
        assert_eq!((f.progress_ms, f.duration_ms), (12346, 215_000));
        assert_eq!((f.entity_type.as_str(), f.entity_id.as_str()), ("PLAYLIST", "1:2"));
        assert_eq!((f.next.as_deref(), f.prev.as_deref()), (Some("124"), None), "пустой id соседа — соседа нет");
        assert!((f.volume - 0.4).abs() < 1e-6);
    }

    #[test]
    fn frame_while_loading_and_empty() {
        let loading = json!({ "state": { "playing": false, "volume": 1.0, "playerState": {
            "id": "7", "title": "Т", "subtitle": "А", "duration": 0, "progress": 0.0, "entityInfo": { "type": "Track", "id": "7" } } } });
        let f = parse_frame(&loading).unwrap();
        assert_eq!((f.duration_ms, f.progress_ms, f.entity_type.as_str()), (0, 0, "VARIOUS"));
        let empty = parse_frame(&json!({ "state": { "playing": false, "volume": 0.5 } })).unwrap();
        assert_eq!((empty.track_id.as_str(), empty.entity_type.as_str(), empty.duration_ms), ("", "", 0));
        assert!(parse_frame(&json!({ "requestId": "x" })).is_none());
    }

    #[test]
    fn reply_is_told_from_a_plain_frame() {
        assert_eq!(reply(&json!({ "requestId": "r1", "status": "SUCCESS", "state": {} })), Some(("r1", Some("SUCCESS"))));
        assert_eq!(reply(&json!({ "requestId": "r2" })), Some(("r2", None)));
        assert_eq!(reply(&json!({ "state": {} })), None);
    }

    #[test]
    fn play_commands() {
        assert_eq!(play("RADIO", "user:onyourwave", None), Some(json!({ "command": "playMusic", "type": "radio", "id": "user:onyourwave" })));
        assert_eq!(play("PLAYLIST", "1:2", Some("5")), Some(json!({ "command": "playMusic", "type": "playlist", "id": "1:2", "startFromId": "5" })));
        assert_eq!(play("ALBUM", "9", Some("")), Some(json!({ "command": "playMusic", "type": "album", "id": "9" })));
        assert_eq!(play("ARTIST", "3", Some("8")).unwrap()["type"], "artist");
        // Список из одних треков и пустой id — отдельный трек.
        assert_eq!(play("VARIOUS", "", Some("42")), Some(json!({ "command": "playMusic", "type": "track", "id": "42" })));
        assert_eq!(play("PLAYLIST", "", Some("42")), Some(json!({ "command": "playMusic", "type": "track", "id": "42" })));
        assert_eq!(play("VARIOUS", "x", Some("42")).unwrap()["type"], "track");
        assert_eq!(play("VARIOUS", "", None), None);
        assert_eq!(play("PODCAST", "1", Some("2")), None);
    }

    #[test]
    fn simple_commands_and_rounding() {
        assert_eq!(pause(), json!({ "command": "stop" }));
        assert_eq!(resume(), json!({ "command": "play" }));
        assert_eq!(next(), json!({ "command": "next" }));
        assert_eq!(prev(), json!({ "command": "prev" }));
        assert_eq!(seek(25.3), json!({ "command": "rewind", "position": 25.3 }));
        assert_eq!(seek(-4.0)["position"], 0.0);
        assert_eq!(volume(0.4), json!({ "command": "setVolume", "volume": 0.4 }));
        assert_eq!(volume(7.0)["volume"], 1.0);
        assert_eq!(volume(-1.0)["volume"], 0.0);
    }

    #[test]
    fn message_wraps_the_command() {
        let m = message("jwt", "id-1", pause(), 1234);
        assert_eq!(m, json!({ "conversationToken": "jwt", "id": "id-1", "payload": { "command": "stop" }, "sentTime": 1234 }));
    }

    #[test]
    fn reachable_by_tcp() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = Station::for_test("a", "A");
        s.addrs = vec!["127.0.0.1".parse().unwrap()];
        s.port = listener.local_addr().unwrap().port();
        assert!(reachable(&s));
        drop(listener);
        assert!(!reachable(&s), "порт закрыт");
        assert!(!reachable(&Station::for_test("a", "A")), "адресов нет");
    }
}
