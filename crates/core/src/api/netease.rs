//! Тексты с NetEase Cloud Music (неофициальный публичный веб-API, без ключей): третий источник
//! после LRCLIB и Genius, для редкой электронной и клубной музыки. Берётся только запись, у которой
//! совпали название, исполнитель и длительность. Любая сетевая ошибка — «текста нет».

use super::genius::normalize;
use super::lyrics_ext::{Meta, DURATION_TOLERANCE_S};
use super::types::{parse_lrc, Lyrics};
use crate::config::log;
use crate::net::http;
use serde_json::Value;

const REFERER: &str = "https://music.163.com/";
/// Метка NetEase у инструментала: «чистая музыка, наслаждайтесь».
const INSTRUMENTAL: &str = "纯音乐";
/// Служебные строки с титрами в начале LRC: «作词 : …», «Producer : …».
const CREDIT_KEYS: &[&str] = &[
    "作词", "作詞", "作曲", "编曲", "編曲", "制作人", "制作", "製作人", "监制", "混音", "混缩", "母带", "母帶", "和声", "和聲", "吉他", "贝斯", "貝斯", "鼓", "键盘", "鍵盤", "弦乐",
    "录音", "錄音", "录音师", "演唱", "原唱", "词", "曲", "歌手", "出品", "发行", "OP", "SP", "producer", "lyricist", "lyrics", "composer", "composed by", "written by",
    "lyrics by", "music by", "arranger", "arranged by", "arrangement", "mixing", "mix", "mixed by", "mastering", "mastered by", "vocals", "guitar", "bass", "drums",
    "keyboards", "programming", "recorded by", "engineer", "backing vocals", "chorus", "publisher", "label", "words by",
];

/// Запрос к API NetEase. Из-за границы сервис часто недоступен (нет соединения, таймаут, пустое тело),
/// а он последний в цепочке: одна попытка с коротким таймаутом, чтобы не держать «загрузку» текста.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn request(path: &str, form: Option<&[(&str, String)]>, query: &[(&str, String)]) -> Option<String> {
    for attempt in 1..=1 {
        let url = format!("https://music.163.com/api/{path}");
        let req = match form {
            Some(f) => http().post(url).form(f),
            None => http().get(url).query(query),
        };
        let sent = req
            .header(reqwest::header::USER_AGENT, super::ext_user_agent())
            .header(reqwest::header::REFERER, REFERER)
            .timeout(TIMEOUT)
            .send();
        match sent.and_then(|r| if r.status().is_success() { r.text().map(Ok) } else { Ok(Err(r.status())) }) {
            Ok(Ok(t)) if !t.trim().is_empty() => return Some(t),
            Ok(Ok(_)) => log(format!("netease: пустой ответ ({attempt})")),
            Ok(Err(status)) => {
                log(format!("netease: HTTP {status}"));
                return None;
            }
            Err(e) => log(format!("netease: {} ({attempt})", crate::config::chain(&e))),
        }
    }
    None
}

/// Запись поиска: совпало нормализованное название, один из исполнителей записи совпал с основным
/// исполнителем трека, длительность в пределах ±3 с. Из подходящих — ближайшая по длительности.
pub(super) fn pick<'a>(songs: &'a [Value], m: &Meta) -> Option<&'a Value> {
    let want = normalize(&m.title);
    let artist = normalize(m.primary());
    if want.is_empty() || artist.is_empty() || m.duration_s == 0 {
        return None;
    }
    let dur = |s: &Value| s.get("duration").or_else(|| s.get("dt")).and_then(Value::as_f64).map(|ms| ms / 1000.0);
    let gap = |s: &Value| dur(s).map_or(f64::MAX, |d| (d - m.duration_s as f64).abs());
    let artists = |s: &Value| -> Vec<String> {
        let list = s.get("artists").or_else(|| s.get("ar")).and_then(Value::as_array);
        list.into_iter().flatten().filter_map(|a| a.get("name").and_then(Value::as_str)).map(normalize).collect()
    };
    songs
        .iter()
        .filter(|s| s.get("name").and_then(Value::as_str).is_some_and(|n| normalize(n) == want))
        .filter(|s| artists(s).contains(&artist))
        .filter(|s| gap(s) <= DURATION_TOLERANCE_S)
        .min_by(|a, b| gap(a).partial_cmp(&gap(b)).unwrap_or(std::cmp::Ordering::Equal))
}

/// Ключ строки титров: «作词 : X» → «作词». Метки времени в начале строки отбрасываются.
fn strip_stamps(line: &str) -> &str {
    let mut s = line.trim();
    while let Some(rest) = s.strip_prefix('[') {
        let Some(end) = rest.find(']') else { break };
        let tag = &rest[..end];
        if !tag.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            break;
        }
        s = rest[end + 1..].trim_start();
    }
    s
}

fn is_credit(line: &str, leading: bool) -> bool {
    let body = strip_stamps(line);
    if body.starts_with('{') {
        return true; // JSON-строки с титрами в новых текстах NetEase
    }
    let Some(i) = body.find([':', '：']) else { return false };
    let key = body[..i].trim();
    if key.is_empty() {
        return false;
    }
    if CREDIT_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key)) {
        return true;
    }
    // Любая другая пара «ключ : значение» в начале текста — тоже титры.
    leading && key.chars().count() <= 12 && (body[i..].starts_with("：") || body[i..].starts_with(": ") || body[..i].ends_with(' '))
}

/// Текст NetEase → `Lyrics`. `None`: пусто, инструментал или остались одни титры.
pub(super) fn clean_lrc(raw: &str) -> Option<Lyrics> {
    if raw.contains(INSTRUMENTAL) {
        return None;
    }
    let mut kept: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let leading = kept.iter().all(|l| strip_stamps(l).is_empty());
        if is_credit(line, leading) {
            continue;
        }
        kept.push(line);
    }
    let joined = kept.join("\n");
    let mut out = Lyrics { source: "NetEase".into(), ..Lyrics::default() };
    out.synced = parse_lrc(&joined);
    if out.synced.is_empty() {
        let mut text: Vec<String> = kept.iter().map(|l| strip_stamps(l).trim_end().to_string()).collect();
        while text.first().is_some_and(|l| l.is_empty()) {
            text.remove(0);
        }
        while text.last().is_some_and(|l| l.is_empty()) {
            text.pop();
        }
        out.text = text;
    }
    let empty = out.synced.is_empty() && out.text.iter().all(|s| s.trim().is_empty());
    (!empty).then_some(out)
}

pub fn lyrics(m: &Meta) -> Option<Lyrics> {
    let form = [("s", format!("{} {}", m.primary(), m.title)), ("type", "1".into()), ("limit", "10".into()), ("offset", "0".into())];
    let body = request("search/get/", Some(&form), &[])?;
    let v: Value = serde_json::from_str(&body).map_err(|e| log(format!("netease: {e}"))).ok()?;
    let songs = v.pointer("/result/songs")?.as_array()?;
    let id = pick(songs, m)?.get("id")?.as_u64()?;
    let body = request("song/lyric", None, &[("id", id.to_string()), ("lv", "1".into()), ("tv", "-1".into())])?;
    let v: Value = serde_json::from_str(&body).map_err(|e| log(format!("netease: {e}"))).ok()?;
    if v.get("pureMusic").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    clean_lrc(v.pointer("/lrc/lyric")?.as_str()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(title: &str, artist: &str, d: u32) -> Meta {
        Meta { id: "1".into(), title: title.into(), artists: vec![artist.into()], album: String::new(), duration_s: d }
    }

    fn song(id: u64, name: &str, artists: &[&str], ms: u64) -> Value {
        json!({"id": id, "name": name, "duration": ms, "artists": artists.iter().map(|a| json!({"name": a})).collect::<Vec<_>>()})
    }

    #[test]
    fn picks_by_title_artist_duration() {
        let list = vec![
            song(1, "Levels", &["Someone Else"], 199_000),
            song(2, "Levels Remix", &["Avicii"], 199_000),
            song(3, "Levels", &["Avicii"], 260_000),
            song(4, "Levels (Radio Edit)", &["Avicii"], 201_500),
            song(5, "Levels", &["Avicii"], 199_900),
        ];
        assert_eq!(pick(&list, &meta("Levels", "Avicii", 200)).unwrap()["id"], 5);
        assert_eq!(pick(&list, &meta("Levels", "avicii", 203)).unwrap()["id"], 4);
        assert!(pick(&list, &meta("Levels", "Avicii", 300)).is_none());
        assert!(pick(&list, &meta("Levels", "Avicii", 0)).is_none());
        assert!(pick(&list, &meta("Lunch", "Avicii", 200)).is_none());
    }

    #[test]
    fn second_artist_matches_and_dt_works() {
        let list = vec![json!({"id": 9, "name": "Part of Me Part of You", "dt": 252_800, "ar": [{"name": "Seven24"}, {"name": "Delaitech"}]})];
        assert!(pick(&list, &meta("Part of Me Part of You", "Delaitech", 253)).is_some());
    }

    #[test]
    fn strips_credits() {
        let raw = "[00:00.000] 作词 : A/B\n[00:01.000] 作曲 : A\n[00:02.000] Producer : Someone\n[00:03.000] Mixing：X\n[00:10.50]Oh, sometimes\n[00:12.00]I get a feeling\n[00:15.00]\n[00:16.00]Mix : not a credit in the middle? yes it is";
        let l = clean_lrc(raw).unwrap();
        assert_eq!(l.source, "NetEase");
        assert_eq!(l.synced.len(), 2);
        assert_eq!(l.synced[0].text, "Oh, sometimes");
        assert_eq!(l.synced[0].from, 10.5);
    }

    #[test]
    fn plain_text_without_stamps() {
        let l = clean_lrc("作词 : A\n作曲 : B\nfirst line\nsecond line\n").unwrap();
        assert!(l.synced.is_empty());
        assert_eq!(l.text, ["first line", "second line"]);
    }

    #[test]
    fn instrumental_and_empty() {
        assert!(clean_lrc("[00:00.000] 纯音乐，请欣赏").is_none());
        assert!(clean_lrc("[00:00.00]作词 : A\n[00:01.00] 纯音乐，请欣赏").is_none());
        assert!(clean_lrc("").is_none());
        assert!(clean_lrc("[00:00.000] 作词 : A\n[00:01.000] 作曲 : B").is_none());
    }

    /// Живая проверка: `cargo test --profile fast -p yamusic-core live_netease -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_netease() {
        let show = |name: &str, m: Meta| {
            let l = lyrics(&m);
            let lines: Vec<String> = match &l {
                Some(l) if !l.synced.is_empty() => l.synced.iter().filter(|s| !s.text.trim().is_empty()).take(2).map(|s| s.text.clone()).collect(),
                Some(l) => l.text.iter().filter(|s| !s.trim().is_empty()).take(2).cloned().collect(),
                None => vec![],
            };
            eprintln!("{name}: found={} synced={} lines={lines:?}", l.is_some(), l.as_ref().is_some_and(|l| !l.synced.is_empty()));
        };
        show("Delaitech", Meta { artists: vec!["Delaitech".into(), "Seven24".into()], ..meta("Part of Me Part of You", "Delaitech", 253) });
        show("Avicii", meta("Levels", "Avicii", 339));
    }
}
