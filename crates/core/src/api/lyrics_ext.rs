//! Тексты песен со сторонних сервисов, когда у Яндекса текста нет: LRCLIB, потом Genius, потом NetEase, потом (с личным токеном) Musixmatch.
//! Источник можно выбрать вручную (`find_in`, ключ с `@источник`). Наружу уходят только название, исполнитель, альбом и длительность трека. Любая сетевая ошибка —
//! «текста нет»: показ текста из-за неё не ломается.

use super::genius;
use super::types::{parse_lrc, Lyrics, Track};
use crate::config::log;
use crate::net::http;
use serde_json::Value;
use std::sync::atomic::Ordering;

/// Насколько длительность записи LRCLIB может отличаться от длительности трека.
pub(super) const DURATION_TOLERANCE_S: f64 = 3.0;
const FIELD: char = '\u{1f}';
const ITEM: char = '\u{1e}';

/// Откуда берётся текст песни.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Yandex,
    Lrclib,
    Genius,
    Netease,
    Musixmatch,
}

impl Source {
    /// Порядок в меню выбора источника.
    pub const ALL: [Source; 5] = [Source::Yandex, Source::Lrclib, Source::Genius, Source::Netease, Source::Musixmatch];
    /// Порядок автоматического поиска на сторонних сервисах.
    pub const EXTERNAL: [Source; 4] = [Source::Lrclib, Source::Genius, Source::Netease, Source::Musixmatch];

    /// Имя для подписи: то же, что в `Lyrics.source` у сторонних сервисов.
    pub fn name(self) -> &'static str {
        match self {
            Source::Yandex => "Яндекс Музыка",
            Source::Lrclib => "LRCLIB",
            Source::Genius => "Genius",
            Source::Netease => "NetEase",
            Source::Musixmatch => "Musixmatch",
        }
    }

    pub fn from_name(name: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|s| s.name() == name)
    }

    /// Короткий код для ключа net_store и ид пункта меню.
    pub fn key(self) -> &'static str {
        match self {
            Source::Yandex => "yandex",
            Source::Lrclib => "lrclib",
            Source::Genius => "genius",
            Source::Netease => "netease",
            Source::Musixmatch => "musixmatch",
        }
    }

    pub fn from_key(key: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// Что известно о треке для поиска текста.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub id: String,
    pub title: String,
    /// Исполнители по порядку, основной первым.
    pub artists: Vec<String>,
    pub album: String,
    pub duration_s: u32,
}

impl Meta {
    pub fn from_track(t: &Track) -> Self {
        Meta {
            id: t.id.clone(),
            title: t.title.clone(),
            artists: t.artist_list.iter().map(|a| a.name.clone()).filter(|n| !n.is_empty()).collect(),
            album: t.album_title.clone(),
            duration_s: (t.duration_ms as f64 / 1000.0).round() as u32,
        }
    }

    /// Строка для аргумента ключа net_store: поля через `\u{1f}`, исполнители через `\u{1e}`.
    pub fn encode(&self) -> String {
        let clean = |s: &str| s.replace([FIELD, ITEM], " ");
        let artists = self.artists.iter().map(|a| clean(a)).collect::<Vec<_>>().join(&ITEM.to_string());
        [clean(&self.id), clean(&self.title), artists, clean(&self.album), self.duration_s.to_string()].join(&FIELD.to_string())
    }

    /// Лишние поля после пятого (`mx{g}`, `@источник`) терпятся и пропускаются.
    pub fn decode(s: &str) -> Option<Self> {
        let mut it = s.split(FIELD);
        let id = it.next()?.to_string();
        let title = it.next()?.to_string();
        let artists = it.next()?.split(ITEM).filter(|a| !a.is_empty()).map(String::from).collect();
        let album = it.next()?.to_string();
        let duration_s = it.next()?.parse().ok()?;
        Some(Meta { id, title, artists, album, duration_s })
    }

    /// Источник, закреплённый в ключе (`@источник` после полей `Meta`).
    pub fn key_source(s: &str) -> Option<Source> {
        s.split(FIELD).skip(5).find_map(|f| Source::from_key(f.strip_prefix('@')?))
    }

    pub(super) fn primary(&self) -> &str {
        self.artists.first().map(String::as_str).unwrap_or("")
    }
}

impl Track {
    /// Может ли у трека быть текст: по флагу Яндекса, а при включённом поиске на других сервисах —
    /// у любой музыки.
    pub fn lyrics_available(&self) -> bool {
        self.lyrics || self.external_lyrics()
    }

    /// Ищется ли текст этого трека на других сервисах.
    pub fn external_lyrics(&self) -> bool {
        super::LYRICS_EXT.load(Ordering::Relaxed) && !self.is_nonmusic()
    }

    /// Ключ net_store с текстом трека. С поиском на других сервисах в ключе едут метаданные.
    pub fn lyrics_key(&self) -> String {
        self.lyrics_key_in(None)
    }

    /// То же, но с источником, выбранным вручную: `lyrics:{meta}[\x1fmx{g}][\x1f@{источник}]`.
    pub fn lyrics_key_in(&self, source: Option<Source>) -> String {
        if !self.external_lyrics() {
            return format!("lyrics:{}", self.id);
        }
        // Номер токена Musixmatch в ключе: со сменой токена старое «текста нет» не подходит.
        // Другим источникам он не нужен.
        let mx = if source.is_none_or(|s| s == Source::Musixmatch) { token_suffix() } else { String::new() };
        let src = source.map(|s| format!("{FIELD}@{}", s.key())).unwrap_or_default();
        format!("lyrics:{}{mx}{src}", Meta::from_track(self).encode())
    }
}

/// Хвост ключа с номером токена Musixmatch; пусто, если токена нет.
pub(super) fn token_suffix() -> String {
    match super::musixmatch::generation() {
        0 => String::new(),
        g => format!("{FIELD}mx{g}"),
    }
}

impl super::Api {
    /// Текст Яндекса, а если его нет — со сторонних сервисов.
    pub fn lyrics_for(&self, m: &Meta) -> Result<Lyrics, String> {
        let own = self.lyrics(&m.id)?;
        if !is_empty(&own) {
            return Ok(own);
        }
        Ok(find(m).unwrap_or(own))
    }

    /// Текст по аргументу ключа `lyrics:`: Яндекс или сторонние сервисы по порядку; с `@источник` — только он.
    /// У выбранного источника текста нет — пустой текст.
    pub fn lyrics_by_key(&self, arg: &str) -> Result<Lyrics, String> {
        match (Meta::decode(arg), Meta::key_source(arg)) {
            (Some(m), Some(s)) => self.lyrics_from(&m, s),
            (Some(m), None) => self.lyrics_for(&m),
            (None, _) => self.lyrics(arg),
        }
    }

    /// Текст ровно из одного источника.
    pub fn lyrics_from(&self, m: &Meta, s: Source) -> Result<Lyrics, String> {
        match s {
            Source::Yandex => self.lyrics(&m.id),
            _ => Ok(find_in(m, s).unwrap_or_default()),
        }
    }

    pub fn lyrics_for_track(&self, t: &Track) -> Result<Lyrics, String> {
        if t.external_lyrics() {
            self.lyrics_for(&Meta::from_track(t))
        } else {
            self.lyrics(&t.id)
        }
    }
}

fn is_empty(l: &Lyrics) -> bool {
    l.synced.is_empty() && l.text.iter().all(|s| s.trim().is_empty())
}

/// LRCLIB, затем Genius, затем NetEase, затем Musixmatch (только с токеном пользователя).
pub fn find(m: &Meta) -> Option<Lyrics> {
    Source::EXTERNAL.into_iter().find_map(|s| find_in(m, s))
}

/// Текст из одного стороннего источника. Яндекс здесь не ищется (нужен `Api`): `None`.
pub fn find_in(m: &Meta, source: Source) -> Option<Lyrics> {
    if m.title.trim().is_empty() || m.primary().is_empty() {
        return None;
    }
    let found = match source {
        Source::Yandex => None,
        Source::Lrclib => lrclib(m),
        Source::Genius => genius_lyrics(m),
        Source::Netease => super::netease::lyrics(m),
        Source::Musixmatch => super::musixmatch::lyrics(m),
    };
    found.map(|l| Lyrics { provider: source.name().to_string(), ..l })
}

// ---------- LRCLIB ----------

fn lrclib_get(path: &str, query: &[(&str, String)]) -> Option<Value> {
    let resp = http()
        .get(format!("https://lrclib.net/api/{path}"))
        .query(query)
        .header(reqwest::header::USER_AGENT, super::ext_user_agent())
        .timeout(super::EXT_TIMEOUT)
        .send()
        .map_err(|e| log(format!("lrclib: {}", crate::config::chain(&e))))
        .ok()?;
    if !resp.status().is_success() {
        if resp.status().as_u16() != 404 {
            log(format!("lrclib: HTTP {}", resp.status()));
        }
        return None;
    }
    resp.json().map_err(|e| log(format!("lrclib: {e}"))).ok()
}

fn lrclib(m: &Meta) -> Option<Lyrics> {
    let mut exact = vec![("artist_name", m.primary().to_string()), ("track_name", m.title.clone())];
    if !m.album.is_empty() {
        exact.push(("album_name", m.album.clone()));
    }
    if m.duration_s > 0 {
        exact.push(("duration", m.duration_s.to_string()));
        if !m.album.is_empty() {
            if let Some(l) = lrclib_get("get", &exact).as_ref().filter(|v| duration_ok(v, m.duration_s)).and_then(lrclib_lyrics) {
                return Some(l);
            }
        }
    }
    let found = lrclib_get("search", &[("track_name", m.title.clone()), ("artist_name", m.primary().to_string())])?;
    let list = found.as_array()?;
    pick_lrclib(list, m.duration_s).and_then(lrclib_lyrics)
}

fn duration_ok(rec: &Value, want_s: u32) -> bool {
    rec.get("duration").and_then(Value::as_f64).is_some_and(|d| (d - want_s as f64).abs() <= DURATION_TOLERANCE_S)
}

/// Запись поиска LRCLIB с длительностью в пределах ±3 с; среди подходящих — с синхронным текстом,
/// потом ближайшая по длительности. Длительность не совпала ни у одной — ничего.
pub(super) fn pick_lrclib(list: &[Value], want_s: u32) -> Option<&Value> {
    if want_s == 0 {
        return None;
    }
    let gap = |r: &Value| (r.get("duration").and_then(Value::as_f64).unwrap_or(f64::MAX) - want_s as f64).abs();
    let has = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    list.iter()
        .filter(|r| duration_ok(r, want_s))
        .filter(|r| r.get("instrumental").and_then(Value::as_bool) != Some(true) && (has(r, "syncedLyrics") || has(r, "plainLyrics")))
        .min_by(|a, b| {
            (!has(a, "syncedLyrics"), gap(a)).partial_cmp(&(!has(b, "syncedLyrics"), gap(b))).unwrap_or(std::cmp::Ordering::Equal)
        })
}

pub(super) fn lrclib_lyrics(rec: &Value) -> Option<Lyrics> {
    if rec.get("instrumental").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let mut out = Lyrics { source: "LRCLIB".into(), ..Lyrics::default() };
    if let Some(s) = rec.get("syncedLyrics").and_then(Value::as_str) {
        out.synced = parse_lrc(s);
    }
    if out.synced.is_empty() {
        let plain = rec.get("plainLyrics").and_then(Value::as_str)?;
        out.text = plain.lines().map(|l| l.trim_end().to_string()).collect();
    }
    (!is_empty(&out)).then_some(out)
}

// ---------- Genius ----------

fn genius_lyrics(m: &Meta) -> Option<Lyrics> {
    let hit = genius::search_song(m.primary(), &m.title)?;
    let lines = genius::lyrics_from_html(&genius::fetch_page(&hit.url)?);
    (!lines.is_empty()).then(|| Lyrics { source: "Genius".into(), text: lines, ..Lyrics::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta() -> Meta {
        Meta { id: "1".into(), title: "Lunch".into(), artists: vec!["Billie Eilish".into()], album: "Hit Me Hard and Soft".into(), duration_s: 180 }
    }

    #[test]
    fn meta_roundtrip() {
        let m = Meta { artists: vec!["A".into(), "B".into()], ..meta() };
        assert_eq!(Meta::decode(&m.encode()), Some(m));
        assert_eq!(Meta::decode("12345"), None);
    }

    #[test]
    fn sources_roundtrip() {
        for s in Source::ALL {
            assert_eq!(Source::from_key(s.key()), Some(s));
            assert_eq!(Source::from_name(s.name()), Some(s));
        }
        assert_eq!(Source::from_key("nope"), None);
        assert_eq!(Source::from_name("Яндекс"), None);
        assert_eq!(Source::EXTERNAL, [Source::Lrclib, Source::Genius, Source::Netease, Source::Musixmatch]);
    }

    #[test]
    fn find_in_needs_title_and_artist() {
        // Без названия или исполнителя сеть не трогается ни у одного источника; Яндекс здесь не ищется.
        let no_title = Meta { title: " ".into(), ..meta() };
        let no_artist = Meta { artists: vec![], ..meta() };
        for s in Source::ALL {
            assert!(find_in(&no_title, s).is_none());
            assert!(find_in(&no_artist, s).is_none());
        }
        assert!(find_in(&meta(), Source::Yandex).is_none());
        assert!(find(&no_title).is_none());
    }

    #[test]
    fn decode_tolerates_extra_fields() {
        let m = meta();
        for tail in ["\u{1f}mx3", "\u{1f}@netease", "\u{1f}mx3\u{1f}@genius"] {
            assert_eq!(Meta::decode(&format!("{}{tail}", m.encode())), Some(m.clone()));
        }
        assert_eq!(Meta::key_source(&m.encode()), None);
        assert_eq!(Meta::key_source(&format!("{}\u{1f}mx3", m.encode())), None);
        assert_eq!(Meta::key_source(&format!("{}\u{1f}mx3\u{1f}@genius", m.encode())), Some(Source::Genius));
        assert_eq!(Meta::key_source(&format!("{}\u{1f}@bogus", m.encode())), None);
        // Поле названия, похожее на источник, не считается: смотрятся только поля после пятого.
        let tricky = Meta { title: "@genius".into(), ..meta() };
        assert_eq!(Meta::key_source(&tricky.encode()), None);
    }

    #[test]
    fn lyrics_keys() {
        let t = crate::api::types::parse_track(&json!({
            "id": "7", "title": "Lunch", "durationMs": 180_000,
            "artists": [{"id": 1, "name": "Billie Eilish"}],
            "albums": [{"id": 2, "title": "Hit Me Hard and Soft"}],
        }))
        .unwrap();
        let m = Meta::from_track(&t).encode();
        let was = super::super::LYRICS_EXT.load(Ordering::Relaxed);
        super::super::LYRICS_EXT.store(false, Ordering::Relaxed);
        // Без поиска на других сервисах ключ — по id, выбор источника ничего не меняет.
        assert_eq!(t.lyrics_key(), "lyrics:7");
        assert_eq!(t.lyrics_key_in(Some(Source::Genius)), "lyrics:7");
        super::super::LYRICS_EXT.store(true, Ordering::Relaxed);
        let auto = t.lyrics_key();
        assert!(auto.starts_with(&format!("lyrics:{m}")));
        assert_eq!(auto, t.lyrics_key_in(None));
        let genius = t.lyrics_key_in(Some(Source::Genius));
        let netease = t.lyrics_key_in(Some(Source::Netease));
        assert_ne!(genius, auto);
        assert_ne!(genius, netease);
        assert!(genius.ends_with("\u{1f}@genius"));
        // Ключ читается обратно: метаданные и источник.
        let arg = genius.strip_prefix("lyrics:").unwrap();
        assert_eq!(Meta::decode(arg), Some(Meta::from_track(&t)));
        assert_eq!(Meta::key_source(arg), Some(Source::Genius));
        assert_eq!(Meta::key_source(auto.strip_prefix("lyrics:").unwrap()), None);
        super::super::LYRICS_EXT.store(was, Ordering::Relaxed);
    }

    #[test]
    fn lrclib_picks_by_duration() {
        let list = vec![
            json!({"duration": 200.0, "plainLyrics": "wrong length"}),
            json!({"duration": 181.0, "plainLyrics": "plain only"}),
            json!({"duration": 182.9, "syncedLyrics": "[00:01.00] hi", "plainLyrics": "hi"}),
            json!({"duration": 180.0, "instrumental": true, "plainLyrics": ""}),
        ];
        let got = pick_lrclib(&list, 180).unwrap();
        assert_eq!(got["duration"], 182.9);
        assert!(pick_lrclib(&list, 300).is_none());
        assert!(pick_lrclib(&list, 0).is_none());
    }

    #[test]
    fn lrclib_record_to_lyrics() {
        let l = lrclib_lyrics(&json!({"syncedLyrics": "[00:01.50] one\n[00:03.00] two", "plainLyrics": "one\ntwo"})).unwrap();
        assert_eq!(l.source, "LRCLIB");
        assert_eq!(l.synced.len(), 2);
        let l = lrclib_lyrics(&json!({"syncedLyrics": null, "plainLyrics": "a\nb"})).unwrap();
        assert!(l.synced.is_empty());
        assert_eq!(l.text, ["a", "b"]);
        assert!(lrclib_lyrics(&json!({"instrumental": true, "plainLyrics": "x"})).is_none());
        assert!(lrclib_lyrics(&json!({"plainLyrics": "  "})).is_none());
    }

    /// Живая проверка: `cargo test -p yamusic-core live_ext -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_ext() {
        let mk = |t: &str, a: &str, d| Meta { id: "0".into(), title: t.into(), artists: vec![a.into()], album: String::new(), duration_s: d };
        let l = lrclib(&mk("Bohemian Rhapsody", "Queen", 355));
        eprintln!("LRCLIB: {:?}", l.as_ref().map(|l| (l.source.clone(), l.synced.iter().take(3).map(|s| s.text.clone()).collect::<Vec<_>>(), l.text.iter().take(3).cloned().collect::<Vec<_>>())));
        let g = genius_lyrics(&mk("Lunch", "Billie Eilish", 180));
        eprintln!("Genius: {:?}", g.map(|l| l.text.into_iter().take(3).collect::<Vec<_>>()));
    }
}
