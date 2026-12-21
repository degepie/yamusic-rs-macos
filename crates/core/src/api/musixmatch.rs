//! Тексты и переводы с Musixmatch: четвёртый источник текстов после LRCLIB, Genius и NetEase и первый
//! источник переводов. Работает только с личным
//! токеном пользователя (usertoken мобильного клиента `mxm-pro-android-v1.0` из куки сайта после входа),
//! который он сам ввёл в настройках;
//! без токена запросов нет вообще. Анонимный `token.get` не вызывается: он отдаёт правдоподобный
//! мусор вместо текстов. Доступ неофициальный и может нарушать условия сервиса — риск на пользователе.
//! Капчу не решаем, токены и адреса не меняем: капча или лимит — «текста нет» и пауза в памяти
//! (общая для текстов и переводов).

use super::genius::normalize;
use super::lyrics_ext::{Meta, DURATION_TOLERANCE_S};
use super::types::{parse_lrc, Lyrics, SyncLine};
use crate::config::log;
use crate::net::http;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

// Десктопный `apic-desktop` + `web-desktop-app-v1.0` с декабря 2026 отдаёт на любой токен заглушку
// (чужой трек с бессмыслицей). Личный токен мобильного клиента на `apic` отвечает настоящими текстами.
// При частых запросах и он временами отвечает заглушкой («Paradise — Coldplay») — её отсекает сверка
// названия, исполнителя и длительности, трек остаётся без текста до перезапуска.
const BASE: &str = "https://apic.musixmatch.com/ws/1.1/";
const APP_ID: &str = "mxm-pro-android-v1.0";
/// Источник последний в цепочке: одна попытка с коротким таймаутом.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Пауза после лимита запросов.
const LIMIT_PAUSE: Duration = Duration::from_secs(5 * 60);
/// Пауза после капчи: сервис просит человека, повторять запросы бессмысленно.
const CAPTCHA_PAUSE: Duration = Duration::from_secs(30 * 60);

static TOKEN: RwLock<String> = RwLock::new(String::new());
/// Растёт при каждой смене токена: входит в ключ кэша текста, чтобы старые «текста нет» не мешали.
static GENERATION: AtomicU32 = AtomicU32::new(0);
/// Найденные треки Musixmatch по id трека Яндекса: `None` — сервис ответил, но трека нет или он не тот.
/// Один запрос на трек: частые запросы вызывают заглушку. Сбрасывается со сменой токена.
static TRACKS: Mutex<Option<HashMap<String, Option<MxTrack>>>> = Mutex::new(None);
const TRACKS_MAX: usize = 300;
/// Перевод «есть», если готово не меньше половины строк.
const MIN_TRANSLATED_PERCENT: f64 = 50.0;
static PAUSED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// Токен отвергнут или признан анонимным: до смены токена запросов нет.
static REJECTED: AtomicBool = AtomicBool::new(false);

/// Из того, что вставил пользователь, — сам токен. Можно вставить значение куки сайта целиком
/// (`{"tokens":{"mxm-pro-android-v1.0":"…",…}}`, в том числе в URL-кодировке): берётся токен нашего app_id.
/// Не JSON — строка как есть.
pub fn extract_token(input: &str) -> String {
    let s = input.trim();
    let decoded = if s.starts_with("%7B") || s.starts_with("%7b") { percent_decode(s) } else { s.to_string() };
    if decoded.starts_with('{') {
        if let Some(t) = serde_json::from_str::<Value>(&decoded).ok().as_ref().and_then(|v| v.get("tokens")?.get(APP_ID)?.as_str()) {
            return t.to_string();
        }
    }
    s.to_string()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Задать токен пользователя. Пустая строка — токена нет. Сбрасывает паузу и отказ.
pub fn set_token(t: &str) {
    let t = t.trim();
    // Токен из одних нулей — заглушка анонимного режима, не токен пользователя.
    let ok = !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric()) && !t.chars().all(|c| c == '0');
    if !t.is_empty() && !ok {
        log("Musixmatch: введённое значение не похоже на токен, источник выключен");
    }
    *TOKEN.write().unwrap_or_else(|e| e.into_inner()) = if ok { t.to_string() } else { String::new() };
    *PAUSED_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *TRACKS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    REJECTED.store(false, Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn has_token() -> bool {
    !TOKEN.read().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// Номер текущего токена для ключа кэша; 0 — токена нет.
pub fn generation() -> u32 {
    if has_token() {
        GENERATION.load(Ordering::Relaxed)
    } else {
        0
    }
}

fn paused() -> bool {
    let mut p = PAUSED_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    match *p {
        Some(t) if t > Instant::now() => true,
        Some(_) => {
            *p = None;
            false
        }
        None => false,
    }
}

fn pause(d: Duration) {
    *PAUSED_UNTIL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + d);
}

/// Что сервис ответил в заголовке сообщения.
#[derive(Debug, PartialEq)]
pub(super) enum Verdict {
    Ok,
    /// Нет такой записи.
    NotFound,
    /// Токен не принят (401 без капчи, в том числе «renew»).
    BadToken,
    /// Сервис просит капчу.
    Captcha,
    /// Лимит запросов (402, 429).
    Limit,
    /// Остальное: ошибка сервера, неизвестный код.
    Other(i64),
}

pub(super) fn verdict(v: &Value) -> Verdict {
    let h = v.pointer("/message/header");
    let code = h.and_then(|h| h.get("status_code")).and_then(Value::as_i64).unwrap_or(-1);
    let hint = h.and_then(|h| h.get("hint")).and_then(Value::as_str).unwrap_or("");
    match code {
        200 => Verdict::Ok,
        404 => Verdict::NotFound,
        401 | 403 if hint.eq_ignore_ascii_case("captcha") => Verdict::Captcha,
        401 => Verdict::BadToken,
        402 | 429 => Verdict::Limit,
        c => Verdict::Other(c),
    }
}

/// Признаки анонимного режима: токен из одних нулей в ответе.
pub(super) fn anonymous(v: &Value) -> bool {
    v.pointer("/message/body/user_token").and_then(Value::as_str).is_some_and(|t| !t.is_empty() && t.chars().all(|c| c == '0'))
}

/// Параметры поиска трека: общие для `macro.subtitles.get` и `matcher.track.get`.
fn track_query(m: &Meta) -> Vec<(&'static str, String)> {
    let mut q = vec![("q_track", m.title.clone()), ("q_artist", m.primary().to_string())];
    if m.artists.len() > 1 {
        q.push(("q_artists", m.artists.join(", ")));
    }
    if !m.album.is_empty() {
        q.push(("q_album", m.album.clone()));
    }
    if m.duration_s > 0 {
        q.push(("q_duration", m.duration_s.to_string()));
    }
    q
}

fn send(method: &str, q: &[(&str, String)]) -> Option<Value> {
    let sent = http()
        .get(format!("{BASE}{method}"))
        .query(q)
        .header(reqwest::header::USER_AGENT, super::ext_user_agent())
        .timeout(TIMEOUT)
        .send();
    // Ошибки reqwest несут адрес запроса с токеном: в лог — только вид ошибки.
    let resp = sent
        .map_err(|e| log(format!("musixmatch: {}", if e.is_timeout() { "таймаут" } else if e.is_connect() { "нет соединения" } else { "ошибка запроса" })))
        .ok()?;
    if !resp.status().is_success() && resp.status().as_u16() != 401 {
        log(format!("musixmatch: HTTP {}", resp.status()));
        if resp.status().as_u16() == 429 {
            pause(LIMIT_PAUSE);
        }
        return None;
    }
    resp.json().map_err(|_| log("musixmatch: ответ не разобрался")).ok()
}

/// Ответ метода после проверки заголовка.
enum Reply {
    Ok(Value),
    /// Сервис ответил «нет такой записи».
    NotFound,
    /// Запроса не было (нет токена, пауза, отказ) или он не удался: повторять сразу бессмысленно.
    Failed,
}

/// Проверка ответа: анонимный режим, отказ токена, капча и лимит выключают источник так же для всех методов.
fn checked(v: Value) -> Reply {
    if anonymous(&v) {
        REJECTED.store(true, Ordering::Relaxed);
        log("musixmatch: ответ анонимного режима, источник выключен до смены токена");
        return Reply::Failed;
    }
    match verdict(&v) {
        Verdict::Ok => Reply::Ok(v),
        Verdict::NotFound => Reply::NotFound,
        Verdict::BadToken => {
            if !REJECTED.swap(true, Ordering::Relaxed) {
                log("musixmatch: токен не принят (401), источник выключен до смены токена");
            }
            Reply::Failed
        }
        Verdict::Captcha => {
            pause(CAPTCHA_PAUSE);
            log("musixmatch: сервис просит капчу, пауза 30 минут");
            Reply::Failed
        }
        Verdict::Limit => {
            pause(LIMIT_PAUSE);
            log("musixmatch: лимит запросов, пауза 5 минут");
            Reply::Failed
        }
        Verdict::Other(c) => {
            log(format!("musixmatch: код {c}"));
            Reply::Failed
        }
    }
}

/// Вызов метода API с токеном пользователя. Без токена, при паузе и после отказа запроса нет.
fn call(method: &str, params: Vec<(&'static str, String)>) -> Reply {
    let token = TOKEN.read().unwrap_or_else(|e| e.into_inner()).clone();
    if token.is_empty() || REJECTED.load(Ordering::Relaxed) || paused() {
        return Reply::Failed;
    }
    let mut q = vec![("format", "json".to_string()), ("app_id", APP_ID.into()), ("usertoken", token)];
    q.extend(params);
    match send(method, &q) {
        Some(v) => checked(v),
        None => Reply::Failed,
    }
}

/// Подходит ли найденный сервисом трек: то же нормализованное название, один из исполнителей
/// совпал с исполнителем трека, длительность в пределах ±3 с (если сервис её знает).
pub(super) fn track_matches(t: &Value, m: &Meta) -> bool {
    let want = normalize(&m.title);
    let Some(name) = t.get("track_name").and_then(Value::as_str) else { return false };
    if want.is_empty() || normalize(name) != want {
        return false;
    }
    let ours: Vec<String> = m.artists.iter().map(|a| normalize(a)).filter(|a| !a.is_empty()).collect();
    let theirs = t.get("artist_name").and_then(Value::as_str).unwrap_or("");
    let artist_ok = std::iter::once(theirs)
        .chain(theirs.split(['&', ',', ';', '/']).chain(theirs.split(" x ")))
        .map(normalize)
        .any(|a| !a.is_empty() && ours.contains(&a));
    if !artist_ok {
        return false;
    }
    let flag = |k: &str| t.get(k).and_then(Value::as_i64).unwrap_or(0) == 1;
    if flag("instrumental") || flag("restricted") {
        return false;
    }
    let len = t.get("track_length").and_then(Value::as_f64).unwrap_or(0.0);
    !(len > 0.0 && m.duration_s > 0 && (len - m.duration_s as f64).abs() > DURATION_TOLERANCE_S)
}

/// Синхронный текст из `subtitle_body`: LRC или массив `mxm` `[{text, time: {total}}]`.
pub(super) fn parse_subtitle(body: &str) -> Vec<SyncLine> {
    let b = body.trim();
    // LRC тоже начинается с «[», но как JSON не разбирается.
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(b) else { return parse_lrc(b) };
    let stamps: Vec<(f32, String)> = items
        .iter()
        .filter_map(|i| Some((i.pointer("/time/total").and_then(Value::as_f64)? as f32, i.get("text").and_then(Value::as_str)?.trim().to_string())))
        .collect();
    stamps
        .iter()
        .enumerate()
        .filter(|(_, (_, t))| !t.is_empty())
        .map(|(i, (from, text))| SyncLine { from: *from, to: stamps.get(i + 1).map(|n| n.0), text: text.clone() })
        .collect()
}

/// Обычный текст без рекламного хвоста бесплатного уровня: «******* This Lyrics is NOT for
/// Commercial use *******» и числового счётчика «(1409617823456)».
pub(super) fn clean_plain(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = raw.lines().map(|l| l.trim_end().to_string()).collect();
    let junk = |l: &str| {
        let t = l.trim();
        t.is_empty()
            || t.contains("*******")
            || t.to_lowercase().contains("not for commercial use")
            || (t.starts_with('(') && t.ends_with(')') && t.len() > 3 && t[1..t.len() - 1].chars().all(|c| c.is_ascii_digit()))
    };
    while lines.last().is_some_and(|l| junk(l)) {
        lines.pop();
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    lines
}

/// Разбор ответа `macro.subtitles.get` для трека `m`.
pub(super) fn parse_response(v: &Value, m: &Meta) -> Option<Lyrics> {
    let calls = v.pointer("/message/body/macro_calls")?;
    let call = |name: &str| calls.get(name).filter(|c| verdict(c) == Verdict::Ok).and_then(|c| c.pointer("/message/body"));
    let track = call("matcher.track.get")?.get("track")?;
    if !track_matches(track, m) {
        return None;
    }
    let mut out = Lyrics { source: "Musixmatch".into(), ..Lyrics::default() };
    let subs = call("track.subtitles.get")
        .and_then(|b| b.get("subtitle_list")?.as_array()?.first()?.get("subtitle")?.as_object().cloned())
        .filter(|s| s.get("restricted").and_then(Value::as_i64).unwrap_or(0) != 1);
    if let Some(body) = subs.as_ref().and_then(|s| s.get("subtitle_body")).and_then(Value::as_str) {
        out.synced = parse_subtitle(body);
    }
    if out.synced.is_empty() {
        let l = call("track.lyrics.get")?.get("lyrics")?;
        let flag = |k: &str| l.get(k).and_then(Value::as_i64).unwrap_or(0) == 1;
        if flag("restricted") || flag("instrumental") {
            return None;
        }
        out.text = clean_plain(l.get("lyrics_body")?.as_str()?);
    }
    (!out.synced.is_empty() || !out.text.is_empty()).then_some(out)
}

pub fn lyrics(m: &Meta) -> Option<Lyrics> {
    let mut q = track_query(m);
    if m.duration_s > 0 {
        q.push(("f_subtitle_length", m.duration_s.to_string()));
    }
    q.push(("namespace", "lyrics_richsynced".into()));
    q.push(("subtitle_format", "lrc".into()));
    let Reply::Ok(v) = call("macro.subtitles.get", q) else { return None };
    remember_track(&v, m);
    parse_response(&v, m)
}

// ---------- Переводы ----------

/// Трек Musixmatch: id и языки, на которые он переведён.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MxTrack {
    pub id: String,
    /// Двухбуквенные коды языков. `None` — ещё не знаем (список даёт отдельный `track.get`)
    /// или не смогли узнать: тогда пробуется любой язык.
    pub langs: Option<Vec<String>>,
}

/// Трёхбуквенный код (ISO 639-2/B и /T, 639-3) в двухбуквенный для языков из `lang_name` и ещё нескольких.
/// Двухбуквенный проходит как есть, неизвестный (`cp5` и т. п.) — `None`.
pub(super) fn lang2(code: &str) -> Option<String> {
    let c = code.trim().to_ascii_lowercase();
    if c.len() == 2 && c.chars().all(|x| x.is_ascii_lowercase()) {
        return Some(c);
    }
    let two = match c.as_str() {
        "rus" => "ru",
        "eng" => "en",
        "spa" => "es",
        "fra" | "fre" => "fr",
        "deu" | "ger" => "de",
        "ita" => "it",
        "por" => "pt",
        "nld" | "dut" => "nl",
        "swe" => "sv",
        "nor" | "nob" => "no",
        "dan" => "da",
        "fin" => "fi",
        "pol" => "pl",
        "ces" | "cze" => "cs",
        "slk" | "slo" => "sk",
        "hun" => "hu",
        "ron" | "rum" => "ro",
        "bul" => "bg",
        "srp" => "sr",
        "hrv" => "hr",
        "ell" | "gre" => "el",
        "tur" => "tr",
        "ukr" => "uk",
        "bel" => "be",
        "kaz" => "kk",
        "uzb" => "uz",
        "ara" => "ar",
        "heb" => "he",
        "fas" | "per" => "fa",
        "hin" => "hi",
        "ind" => "id",
        "vie" => "vi",
        "tha" => "th",
        "jpn" => "ja",
        "kor" => "ko",
        "zho" | "chi" => "zh",
        "hye" | "arm" => "hy",
        "kat" | "geo" => "ka",
        "sqi" | "alb" => "sq",
        "eus" | "baq" => "eu",
        "mkd" | "mac" => "mk",
        "msa" | "may" => "ms",
        "cym" | "wel" => "cy",
        "isl" | "ice" => "is",
        "mya" | "bur" => "my",
        "bod" | "tib" => "bo",
        _ => return None,
    };
    Some(two.to_string())
}

/// Языки из `track_lyrics_translation_status` (`[{from, to, perc}]`, коды трёхбуквенные, `perc` — доля 0..1;
/// значения больше 1 считаются процентами). Готово меньше половины — не считается; неизвестные коды пропускаются.
pub(super) fn parse_status(track: &Value) -> Option<Vec<String>> {
    let list = track.get("track_lyrics_translation_status")?.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for e in list {
        let Some(to) = e.get("to").and_then(Value::as_str).and_then(lang2) else { continue };
        let perc = e.get("perc").and_then(Value::as_f64).unwrap_or(1.0);
        let percent = if perc <= 1.0 { perc * 100.0 } else { perc };
        if percent >= MIN_TRANSLATED_PERCENT && !out.contains(&to) {
            out.push(to);
        }
    }
    Some(out)
}

/// Трек из ответа `matcher.track.get`: `track_id`. Списка языков в нём нет, он запрашивается отдельно
/// (`ensure_langs`); `has_translations == 0` из кэша сервиса бывает и у переведённых треков, ему не верим.
pub(super) fn parse_track_info(track: &Value) -> Option<MxTrack> {
    let id = match track.get("track_id")? {
        Value::Number(n) => n.to_string(),
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => return None,
    };
    Some(MxTrack { id, langs: parse_status(track) })
}

fn track_cache<R>(f: impl FnOnce(&mut HashMap<String, Option<MxTrack>>) -> R) -> R {
    f(TRACKS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

fn store_track(m: &Meta, info: Option<MxTrack>) {
    track_cache(|c| {
        if c.len() >= TRACKS_MAX {
            c.clear();
        }
        c.insert(m.id.clone(), info);
    });
}

/// Трек из ответа `macro.subtitles.get`: по нему же потом запрашивается перевод, без лишнего запроса.
fn remember_track(v: &Value, m: &Meta) {
    let Some(track) = v.pointer("/message/body/macro_calls/matcher.track.get").filter(|c| verdict(c) == Verdict::Ok).and_then(|c| c.pointer("/message/body/track")) else {
        return;
    };
    // Чужой трек (заглушка сервиса) не запоминается: `track_info` переспросит.
    if let Some(info) = Some(track).filter(|t| track_matches(t, m)).and_then(parse_track_info) {
        store_track(m, Some(info));
    }
}

/// Трек Musixmatch для `m`: из памяти или запросом `matcher.track.get` со сверкой названия,
/// исполнителя и длительности. Ответ «нет такого трека» запоминается; сбой — нет. Чужой трек в ответе
/// бывает заглушкой сервиса (на «ptn de bpm» то нужный трек, то Coldplay «Paradise»): ещё до двух
/// попыток, и как «нет трека» он не запоминается.
fn track_info(m: &Meta) -> Option<MxTrack> {
    if let Some(known) = track_cache(|c| c.get(&m.id).cloned()) {
        return known;
    }
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(TR_RETRY_GAP);
        }
        match call("matcher.track.get", track_query(m)) {
            Reply::Ok(v) => {
                if let Some(found) = v.pointer("/message/body/track").filter(|t| track_matches(t, m)).and_then(parse_track_info) {
                    store_track(m, Some(found.clone()));
                    return Some(found);
                }
            }
            Reply::NotFound => {
                store_track(m, None);
                return None;
            }
            Reply::Failed => return None,
        }
    }
    None
}

/// Список языков трека: если его ещё нет, один `track.get` со `part=track_lyrics_translation_status`;
/// результат остаётся в памяти. Сбой или пауза — списка нет (`langs: None`), это не «языков нет».
fn ensure_langs(m: &Meta, mut t: MxTrack) -> MxTrack {
    if t.langs.is_none() {
        let q = vec![("track_id", t.id.clone()), ("part", "track_lyrics_translation_status".into())];
        if let Reply::Ok(v) = call("track.get", q) {
            // Заглушка сервиса отвечает чужим треком: список языков берётся, только если id совпал.
            let same = |tr: &&Value| tr.get("track_id").map(|id| id.to_string().trim_matches('"') == t.id).unwrap_or(false);
            t.langs = v.pointer("/message/body/track").filter(same).and_then(parse_status);
            if t.langs.is_some() {
                store_track(m, Some(t.clone()));
            }
        }
    }
    t
}

/// Языки (двухбуквенные), на которые трек переведён на Musixmatch. Пусто: нет токена, трека, переводов
/// или список получить не удалось.
pub fn translation_langs(m: &Meta) -> Vec<String> {
    track_info(m).map(|t| ensure_langs(m, t)).and_then(|t| t.langs).unwrap_or_default()
}

/// Пары «строка оригинала — перевод» из ответа `crowd.track.translations.get`. Оригинал берётся из
/// `matched_line` и `subtitle_matched_line` (оба, если различаются: текст у нас может быть любым из двух).
pub(super) fn parse_translations(v: &Value) -> Vec<(String, String)> {
    let list = v.pointer("/message/body/translations_list").and_then(Value::as_array);
    let mut out = Vec::new();
    for e in list.into_iter().flatten() {
        let Some(tr) = e.get("translation") else { continue };
        let field = |k: &str| tr.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("");
        let text = field("description");
        if text.is_empty() {
            continue;
        }
        let (a, b) = (field("matched_line"), field("subtitle_matched_line"));
        for orig in [a, b] {
            if !orig.is_empty() && !out.iter().any(|(o, _): &(String, String)| o == orig) {
                out.push((orig.to_string(), text.to_string()));
            }
        }
    }
    out
}

/// Перевод текста трека на `lang`. `None` — нет токена, трека, перевода на этот язык или сбой.
pub fn translation(m: &Meta, lang: &str) -> Option<Vec<(String, String)>> {
    let track = ensure_langs(m, track_info(m)?);
    // Список с другими языками — ответ окончательный; пустой список сервис отдаёт и переведённым трекам:
    // тогда одна попытка, а язык из списка или неизвестный список — до трёх.
    let attempts = match &track.langs {
        Some(l) if l.iter().any(|x| x.eq_ignore_ascii_case(lang)) => 3,
        Some(l) if !l.is_empty() => return None,
        Some(_) => 1,
        None => 3,
    };
    let q = vec![
        ("track_id", track.id),
        ("selected_language", lang.to_lowercase()),
        ("comment_format", "text".into()),
        ("part", "user".into()),
        ("translation_fields_set", "minimal".into()),
    ];
    // Сервис иногда отвечает «перевода нет» на язык из своего же списка, а следующий такой же запрос перевод отдаёт.
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(TR_RETRY_GAP);
        }
        let pairs = match call("crowd.track.translations.get", q.clone()) {
            Reply::Ok(v) => parse_translations(&v),
            Reply::NotFound => Vec::new(),
            Reply::Failed => return None,
        };
        if !pairs.is_empty() {
            return Some(pairs);
        }
    }
    None
}

/// Пауза перед повтором запроса перевода, на который сервис ответил «нет».
const TR_RETRY_GAP: Duration = Duration::from_millis(800);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Токен один на процесс, а тесты идут параллельно: кто его меняет, держит замок.
    static TOKEN_LOCK: Mutex<()> = Mutex::new(());

    fn meta(title: &str, artists: &[&str], d: u32) -> Meta {
        Meta { id: "1".into(), title: title.into(), artists: artists.iter().map(|s| s.to_string()).collect(), album: String::new(), duration_s: d }
    }

    fn call(body: Value) -> Value {
        json!({"message": {"header": {"status_code": 200}, "body": body}})
    }

    fn response(track: Value, subtitle: Option<&str>, lyrics: Option<&str>) -> Value {
        let mut calls = json!({"matcher.track.get": call(json!({"track": track}))});
        if let Some(s) = subtitle {
            calls["track.subtitles.get"] = call(json!({"subtitle_list": [{"subtitle": {"restricted": 0, "subtitle_body": s}}]}));
        }
        if let Some(l) = lyrics {
            calls["track.lyrics.get"] = call(json!({"lyrics": {"restricted": 0, "instrumental": 0, "lyrics_body": l}}));
        }
        json!({"message": {"header": {"status_code": 200}, "body": {"macro_calls": calls}}})
    }

    fn track(name: &str, artist: &str, len: u32) -> Value {
        json!({"track_name": name, "artist_name": artist, "track_length": len, "instrumental": 0, "restricted": 0})
    }

    #[test]
    fn track_check() {
        let m = meta("Part of Me Part of You", &["Delaitech", "Seven24"], 253);
        assert!(track_matches(&track("Part of Me Part of You", "Seven24 & Delaitech", 252), &m));
        assert!(track_matches(&track("Part of Me Part of You (Original Mix)", "Delaitech", 0), &m));
        assert!(!track_matches(&track("Part of Me Part of You", "Delaitech", 300), &m));
        assert!(!track_matches(&track("NOKIA", "Drake", 253), &m));
        assert!(!track_matches(&track("Part of Me Part of You", "Someone Else", 253), &m));
        let mut t = track("Part of Me Part of You", "Delaitech", 253);
        t["instrumental"] = json!(1);
        assert!(!track_matches(&t, &m));
        t["instrumental"] = json!(0);
        t["restricted"] = json!(1);
        assert!(!track_matches(&t, &m));
    }

    #[test]
    fn synced_lrc_preferred() {
        let m = meta("Levels", &["Avicii"], 199);
        let v = response(track("Levels", "Avicii", 199), Some("[00:12.00]Oh, sometimes\n[00:16.50]I get a feeling"), Some("plain"));
        let l = parse_response(&v, &m).unwrap();
        assert_eq!(l.source, "Musixmatch");
        assert_eq!(l.synced.len(), 2);
        assert_eq!(l.synced[1].from, 16.5);
        assert!(l.text.is_empty());
    }

    #[test]
    fn mxm_json_lines() {
        let body = r#"[{"text":"Oh, sometimes","time":{"total":12.0,"minutes":0,"seconds":12,"hundredths":0}},{"text":"","time":{"total":15.0}},{"text":"I get a feeling","time":{"total":16.5}}]"#;
        let s = parse_subtitle(body);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], SyncLine { from: 12.0, to: Some(15.0), text: "Oh, sometimes".into() });
        assert_eq!(s[1].from, 16.5);
        assert_eq!(s[1].to, None);
    }

    #[test]
    fn falls_back_to_plain_and_cleans_tail() {
        let m = meta("Levels", &["Avicii"], 199);
        let raw = "Oh, sometimes\nI get a feeling\n\n******* This Lyrics is NOT for Commercial use *******\n(1409617823456)";
        let v = response(track("Levels", "Avicii", 199), None, Some(raw));
        let l = parse_response(&v, &m).unwrap();
        assert!(l.synced.is_empty());
        assert_eq!(l.text, ["Oh, sometimes", "I get a feeling"]);
        assert_eq!(clean_plain("a\n(not digits)"), ["a", "(not digits)"]);
        assert!(parse_response(&response(track("Levels", "Avicii", 199), None, Some("******* This Lyrics is NOT for Commercial use *******")), &m).is_none());
    }

    #[test]
    fn wrong_track_is_rejected() {
        // Ответ-заглушка анонимного режима: чужой трек с бессмысленным текстом.
        let m = meta("Levels", &["Avicii"], 199);
        let v = response(track("NOKIA", "Drake", 199), Some("[00:12.00]Wob gopini den"), Some("Wob gopini den"));
        assert!(parse_response(&v, &m).is_none());
    }

    #[test]
    fn verdicts() {
        let h = |code: i64, hint: Option<&str>| {
            let mut header = json!({"status_code": code});
            if let Some(h) = hint {
                header["hint"] = json!(h);
            }
            json!({"message": {"header": header, "body": []}})
        };
        assert_eq!(verdict(&h(200, None)), Verdict::Ok);
        assert_eq!(verdict(&h(404, None)), Verdict::NotFound);
        assert_eq!(verdict(&h(401, Some("renew"))), Verdict::BadToken);
        assert_eq!(verdict(&h(401, None)), Verdict::BadToken);
        assert_eq!(verdict(&h(401, Some("captcha"))), Verdict::Captcha);
        assert_eq!(verdict(&h(402, None)), Verdict::Limit);
        assert_eq!(verdict(&h(429, None)), Verdict::Limit);
        assert_eq!(verdict(&h(500, None)), Verdict::Other(500));
        assert_eq!(verdict(&json!({})), Verdict::Other(-1));
    }

    #[test]
    fn anonymous_mode_detected() {
        let zeros = "0".repeat(56);
        assert!(anonymous(&json!({"message": {"body": {"user_token": zeros}}})));
        assert!(!anonymous(&json!({"message": {"body": {"user_token": "2200ab"}}})));
        assert!(!anonymous(&json!({"message": {"body": {}}})));
    }

    #[test]
    fn token_from_cookie() {
        let _token = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let json = r#"{"tokens":{"mxm-com-v1.0":"aaa","mxm-pro-android-v1.0":"2612bbb"},"version":1}"#;
        assert_eq!(extract_token(json), "2612bbb");
        assert_eq!(extract_token("%7B%22tokens%22%3A%7B%22mxm-pro-android-v1.0%22%3A%222612ccc%22%7D%7D"), "2612ccc");
        assert_eq!(extract_token("  2612ddd "), "2612ddd");
        // Нужного токена в куке нет — строка остаётся как есть и токеном не признаётся.
        let other = r#"{"tokens":{"mxm-com-v1.0":"aaa"}}"#;
        assert_eq!(extract_token(other), other);
        set_token(&extract_token(other));
        assert!(!has_token());
        set_token("");
    }

    #[test]
    fn token_state() {
        let _token = TOKEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_token("   ");
        assert!(!has_token());
        set_token(&"0".repeat(56));
        assert!(!has_token());
        set_token("2200abcdef");
        assert!(has_token());
        let g = generation();
        set_token("2200abcdee");
        assert_ne!(generation(), g);
        set_token("");
        assert_eq!(generation(), 0);
        assert!(lyrics(&meta("Levels", &["Avicii"], 199)).is_none());
    }

    #[test]
    fn translation_status_parsed() {
        // Формат живого ответа `track.get?part=track_lyrics_translation_status`: коды трёхбуквенные, perc — доля.
        let t = json!({"track_lyrics_translation_status": [
            {"from": "ina", "to": "deu", "perc": 1},
            {"from": "ina", "to": "spa", "perc": 1},
            {"from": "ina", "to": "rus", "perc": 0.97},
            {"from": "ina", "to": "kan", "perc": 0.25},
            {"from": "ina", "to": "cp5", "perc": 1},
            {"from": "ina", "to": "ger", "perc": 1},
            {"from": "ina", "to": "fr", "perc": 80},
            {"from": "ina", "to": "chi", "perc": 0.5},
            {"from": "ina", "perc": 1}
        ]});
        // kan не из списка и неполный, cp5 неизвестен, ger — дубль deu, 80 — уже проценты.
        assert_eq!(parse_status(&t), Some(["de", "es", "ru", "fr", "zh"].map(String::from).to_vec()));
        assert_eq!(parse_status(&json!({"track_lyrics_translation_status": []})), Some(vec![]));
        assert_eq!(parse_status(&json!({"track_id": 1})), None);
    }

    #[test]
    fn language_codes() {
        for (c, two) in [("deu", "de"), ("ger", "de"), ("fre", "fr"), ("fra", "fr"), ("chi", "zh"), ("zho", "zh"), ("cze", "cs"), ("dut", "nl"), ("gre", "el"), ("ell", "el"), ("per", "fa"), ("rum", "ro"), ("slo", "sk"), ("arm", "hy"), ("geo", "ka"), ("alb", "sq"), ("baq", "eu"), ("mac", "mk"), ("may", "ms"), ("wel", "cy"), ("ice", "is"), ("bur", "my"), ("tib", "bo"), ("rus", "ru"), ("IND", "id"), ("ru", "ru")] {
            assert_eq!(lang2(c).as_deref(), Some(two), "{c}");
        }
        assert_eq!(lang2("cp5"), None);
        assert_eq!(lang2(""), None);
    }

    #[test]
    fn track_info_from_matcher() {
        // В ответе matcher.track.get списка языков нет, только has_translations.
        let with = parse_track_info(&json!({"track_id": 12345, "has_translations": 1, "track_name_translation_list": []})).unwrap();
        assert_eq!(with, MxTrack { id: "12345".into(), langs: None });
        // «Переводов нет» из кэша сервиса не окончательно: список всё равно спрашивается.
        let none = parse_track_info(&json!({"track_id": "77", "has_translations": 0})).unwrap();
        assert_eq!(none, MxTrack { id: "77".into(), langs: None });
        assert_eq!(parse_track_info(&json!({"has_translations": 1})), None);
    }

    fn translations_fixture() -> Value {
        json!({"message": {"header": {"status_code": 200}, "body": {"translations_list": [
            {"translation": {"matched_line": "First time I saw you", "description": "Впервые я увидел тебя"}},
            {"translation": {"subtitle_matched_line": "Pain!", "description": "Боль!"}},
            {"translation": {"matched_line": "Pain!", "subtitle_matched_line": "Pain! ", "description": "Боль!"}},
            {"translation": {"matched_line": "No translation here", "description": "  "}},
            {"translation": {"description": "без оригинала"}},
            {"nope": 1}
        ]}}})
    }

    #[test]
    fn translations_parsed() {
        let pairs = parse_translations(&translations_fixture());
        assert_eq!(
            pairs,
            [("First time I saw you".to_string(), "Впервые я увидел тебя".to_string()), ("Pain!".into(), "Боль!".into())]
        );
        assert!(parse_translations(&json!({"message": {"body": []}})).is_empty());
    }

    /// Живая проверка перевода: `MUSIXMATCH_TOKEN=… cargo test --profile fast -p yamusic-core live_mxm_translation -- --ignored --nocapture`.
    /// «Believer» → русский, две пары строк. Без токена пропускается, запросов нет.
    #[test]
    #[ignore]
    fn live_mxm_translation() {
        set_token(&extract_token(&std::env::var("MUSIXMATCH_TOKEN").unwrap_or_default()));
        if !has_token() {
            eprintln!("live_mxm_translation: пропущен (нет MUSIXMATCH_TOKEN), запросов не было");
            return;
        }
        // Другой трек: MXM_TITLE, MXM_ARTIST, MXM_SECS.
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let (title, artist) = (env("MXM_TITLE", "Believer"), env("MXM_ARTIST", "Imagine Dragons"));
        let m = meta(&title, &[artist.as_str()], env("MXM_SECS", "204").parse().unwrap_or(204));
        eprintln!("языки перевода: {:?}", translation_langs(&m));
        let pairs = translation(&m, "ru");
        eprintln!("перевод на ru: {} пар", pairs.as_ref().map_or(0, Vec::len));
        for (o, t) in pairs.iter().flatten().take(2) {
            eprintln!("  {o}  →  {t}");
        }
        assert!(pairs.is_some_and(|p| !p.is_empty()), "перевода на ru нет");
    }

    /// Живая проверка: `cargo test --profile fast -p yamusic-core live_musixmatch -- --ignored --nocapture`.
    /// Токен берётся из MUSIXMATCH_TOKEN; без него источник пропускается и запросов нет.
    #[test]
    #[ignore]
    fn live_musixmatch() {
        set_token(&std::env::var("MUSIXMATCH_TOKEN").unwrap_or_default());
        if !has_token() {
            eprintln!("musixmatch: токена нет — источник пропущен, запросов не было");
            assert!(lyrics(&meta("Levels", &["Avicii"], 199)).is_none());
            return;
        }
        for (name, m) in [("Delaitech", meta("Part of Me Part of You", &["Delaitech", "Seven24"], 253)), ("Queen", meta("Bohemian Rhapsody", &["Queen"], 354))] {
            let l = lyrics(&m);
            let lines: Vec<String> = match &l {
                Some(l) if !l.synced.is_empty() => l.synced.iter().filter(|s| !s.text.is_empty()).take(2).map(|s| s.text.clone()).collect(),
                Some(l) => l.text.iter().filter(|s| !s.trim().is_empty()).take(2).cloned().collect(),
                None => vec![],
            };
            eprintln!("{name}: found={} synced={} lines={lines:?}", l.is_some(), l.as_ref().is_some_and(|l| !l.synced.is_empty()));
        }
    }
}
