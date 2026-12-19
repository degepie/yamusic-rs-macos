//! Тексты песен со сторонних сервисов, когда у Яндекса текста нет: LRCLIB, потом Genius, потом NetEase, потом (с личным токеном) Musixmatch.
//! Наружу уходят только название, исполнитель, альбом и длительность трека. Любая сетевая ошибка —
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

    pub fn decode(s: &str) -> Option<Self> {
        let mut it = s.split(FIELD);
        let id = it.next()?.to_string();
        let title = it.next()?.to_string();
        let artists = it.next()?.split(ITEM).filter(|a| !a.is_empty()).map(String::from).collect();
        let album = it.next()?.to_string();
        let duration_s = it.next()?.parse().ok()?;
        Some(Meta { id, title, artists, album, duration_s })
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
        if self.external_lyrics() {
            // Номер токена Musixmatch в ключе: со сменой токена старое «текста нет» не подходит.
            match super::musixmatch::generation() {
                0 => format!("lyrics:{}", Meta::from_track(self).encode()),
                g => format!("lyrics:{}{FIELD}mx{g}", Meta::from_track(self).encode()),
            }
        } else {
            format!("lyrics:{}", self.id)
        }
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
    if m.title.trim().is_empty() || m.primary().is_empty() {
        return None;
    }
    lrclib(m).or_else(|| genius_lyrics(m)).or_else(|| super::netease::lyrics(m)).or_else(|| super::musixmatch::lyrics(m))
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
