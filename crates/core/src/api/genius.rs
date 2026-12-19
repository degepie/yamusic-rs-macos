//! Genius без токена: поиск песни и текст со страницы. Общий модуль для текстов и переводов.
//! Сетевые ошибки логируются и дают `None`.

use crate::config::log;
use crate::net::http;
use serde_json::Value;


/// Найденная песня.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub url: String,
    pub title: String,
    pub artist: String,
}

/// Название или имя для сравнения: без регистра, скобок, «feat. …» и пунктуации.
pub fn normalize(s: &str) -> String {
    let mut depth = 0u32;
    let mut kept = String::new();
    for c in s.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => kept.push(c),
            _ => {}
        }
    }
    let lower = kept.to_lowercase();
    let cut = [" feat.", " feat ", " ft.", " ft ", " featuring "].iter().filter_map(|m| lower.find(m)).min().unwrap_or(lower.len());
    let words: String = lower[..cut]
        .chars()
        .filter(|c| !matches!(c, '\'' | '’' | '`' | '‘'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Хит поиска Genius подходит, если совпали название и основной исполнитель.
pub(super) fn hit_matches(hit: &Value, artist: &str, title: &str) -> bool {
    let (Some(t), Some(a)) = (hit.get("title").and_then(Value::as_str), hit.pointer("/primary_artist/name").and_then(Value::as_str)) else {
        return false;
    };
    let want = normalize(title);
    if want.is_empty() || normalize(t) != want {
        return false;
    }
    let a = normalize(a);
    !a.is_empty() && a == normalize(artist)
}

/// Найти песню на Genius: берётся только хит с тем же названием и основным исполнителем.
pub fn search_song(artist: &str, title: &str) -> Option<Hit> {
    let body = get("https://genius.com/api/search/song", &[("q", format!("{artist} {title}"))])?;
    let v: Value = serde_json::from_str(&body).ok()?;
    let hits = v.pointer("/response/sections")?.as_array()?.iter().filter_map(|s| s.get("hits")?.as_array()).flatten();
    hits.filter_map(|h| h.get("result"))
        .filter(|r| hit_matches(r, artist, title))
        .find_map(|r| {
            let url = r.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://genius.com/"))?;
            Some(Hit {
                url: url.to_string(),
                title: r.get("title").and_then(Value::as_str)?.to_string(),
                artist: r.pointer("/primary_artist/name").and_then(Value::as_str)?.to_string(),
            })
        })
}

/// HTML страницы песни (адрес из `Hit::url`).
pub fn fetch_page(url: &str) -> Option<String> {
    url.starts_with("https://genius.com/").then(|| get(url, &[])).flatten()
}

fn get(url: &str, query: &[(&str, String)]) -> Option<String> {
    let resp = http()
        .get(url)
        .query(query)
        .header(reqwest::header::USER_AGENT, super::ext_user_agent())
        .timeout(super::EXT_TIMEOUT)
        .send()
        .map_err(|e| log(format!("genius: {}", crate::config::chain(&e))))
        .ok()?;
    if !resp.status().is_success() {
        log(format!("genius: HTTP {}", resp.status()));
        return None;
    }
    resp.text().map_err(|e| log(format!("genius: {e}"))).ok()
}

/// Текст из страницы песни: все `div` с `data-lyrics-container="true"`.
pub fn lyrics_from_html(html: &str) -> Vec<String> {
    let mut raw = String::new();
    let mut from = 0;
    while let Some(i) = html[from..].find("data-lyrics-container=\"true\"") {
        let at = from + i;
        let Some(start) = html[..at].rfind("<div") else { break };
        let Some(open_end) = html[at..].find('>').map(|e| at + e + 1) else { break };
        let end = matching_div_end(html, open_end);
        raw.push_str(&container_text(&html[open_end..end]));
        raw.push('\n');
        from = end.max(start + 1);
    }
    let mut lines: Vec<String> = Vec::new();
    for l in decode_entities(&raw).lines() {
        let l = l.trim().to_string();
        if l.is_empty() && lines.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        lines.push(l);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// Индекс закрывающего `</div>` для div, открытого перед `pos` (или конец строки).
fn matching_div_end(html: &str, pos: usize) -> usize {
    let mut depth = 1;
    let mut i = pos;
    while let Some(rel) = html[i..].find("<") {
        let t = i + rel;
        let rest = &html[t..];
        if rest.starts_with("</div") {
            depth -= 1;
            if depth == 0 {
                return t;
            }
        } else if rest.starts_with("<div") && rest[4..].starts_with([' ', '>', '\n', '\t']) {
            depth += 1;
        }
        i = t + 1;
    }
    html.len()
}

/// Содержимое контейнера: `<br>` — перевод строки, служебные блоки вырезаются, прочие теги выбрасываются.
fn container_text(inner: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while let Some(rel) = inner[i..].find('<') {
        let t = i + rel;
        out.push_str(&inner[i..t]);
        let Some(close) = inner[t..].find('>').map(|c| t + c + 1) else { return out };
        let tag = &inner[t..close];
        let name_end = tag[1..].find(|c: char| c.is_whitespace() || c == '>' || c == '/').map_or(tag.len(), |e| e + 1);
        let name = tag[1..name_end].to_ascii_lowercase();
        i = close;
        match name.as_str() {
            "br" => out.push('\n'),
            "div" if tag.contains("data-exclude-from-selection") || tag.contains("LyricsHeader") => {
                i = matching_div_end(inner, close);
                // Пропустить сам закрывающий тег.
                i = inner[i..].find('>').map_or(inner.len(), |c| i + c + 1);
            }
            _ => {}
        }
    }
    out.push_str(&inner[i..]);
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let decoded = rest.find(';').filter(|&e| e <= 10).and_then(|e| {
            let ch = match &rest[1..e] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                n if n.starts_with("#x") || n.starts_with("#X") => char::from_u32(u32::from_str_radix(&n[2..], 16).ok()?)?,
                n if n.starts_with('#') => char::from_u32(n[1..].parse().ok()?)?,
                _ => return None,
            };
            Some((ch, e + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_titles() {
        assert_eq!(normalize("Don’t Stop (feat. Someone) [Remastered]"), "dont stop");
        assert_eq!(normalize("Song Name - ft. Guest"), "song name");
        assert_eq!(normalize("  LUNCH!! "), "lunch");
        assert_eq!(normalize("Мой друг, Пьеро"), "мой друг пьеро");
    }

    #[test]
    fn hit_must_match_title_and_artist() {
        let hit = |t: &str, a: &str| json!({"title": t, "primary_artist": {"name": a}});
        assert!(hit_matches(&hit("Lunch", "Billie Eilish"), "Billie Eilish", "Lunch"));
        assert!(hit_matches(&hit("LUNCH (Live)", "billie eilish"), "Billie Eilish", "Lunch"));
        assert!(!hit_matches(&hit("Lunch", "Someone Else"), "Billie Eilish", "Lunch"));
        assert!(!hit_matches(&hit("Lunch Money", "Billie Eilish"), "Billie Eilish", "Lunch"));
        assert!(!hit_matches(&json!({"title": "Lunch"}), "Billie Eilish", "Lunch"));
    }

    #[test]
    fn extracts_lyrics() {
        let html = concat!(
            "<html><body><div class=\"Lyrics__Root\">",
            "<div data-lyrics-container=\"true\" class=\"Lyrics__Container-x\">",
            "<div class=\"LyricsHeader__Container\" data-exclude-from-selection=\"true\"><h2>12 Contributors</h2></div>",
            "[Verse 1]<br/>I&#x27;m here &amp; there<br><a href=\"/x\"><span>second <i>line</i></span></a><br/><br/>[Chorus]<br>Rock &quot;n&quot; roll",
            "</div>",
            "<div class=\"ads\">ad</div>",
            "<div data-lyrics-container=\"true\"><div>nested</div><br>last line</div>",
            "</div></body></html>"
        );
        assert_eq!(
            lyrics_from_html(html),
            ["[Verse 1]", "I'm here & there", "second line", "", "[Chorus]", "Rock \"n\" roll", "nested", "last line"]
        );
        assert!(lyrics_from_html("<html>no lyrics</html>").is_empty());
    }
}
