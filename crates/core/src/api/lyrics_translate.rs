//! Готовый перевод текста песни: ищем его на Genius. Переводы там — отдельные страницы песен
//! («Genius Russian Translations» и т. п.); со страницы оригинала на них ведут ссылки
//! в `translationSongs` встроенного состояния. Машинного перевода нет.

use serde_json::Value;

use super::genius;

#[derive(Clone, Debug, PartialEq)]
pub struct Translation {
    /// Язык перевода: ru, en.
    pub lang: String,
    /// Строки как на странице перевода: пустые и метки `[Куплет 1]` на месте.
    pub lines: Vec<String>,
    pub source: String,
    pub url: String,
}

/// Перевод на первый из `langs`, который есть у песни (порядок — приоритет). `None` — не нашли.
pub fn find_translation(artist: &str, title: &str, langs: &[&str]) -> Option<Translation> {
    let hit = genius::search_song(artist, title)?;
    let page = genius::fetch_page(&hit.url)?;
    let (lang, tr_url) = langs.iter().find_map(|l| translations_from_page(&page, l).map(|u| (l.to_string(), u)))?;
    let lines = genius::lyrics_from_html(&genius::fetch_page(&tr_url)?);
    if lines.iter().all(|l| l.trim().is_empty()) {
        crate::config::log(format!("перевод Genius: на {tr_url} нет текста"));
        return None;
    }
    Some(Translation { lang, lines, source: "Genius".into(), url: tr_url })
}

/// Страница перевода на `lang` по встроенному состоянию страницы оригинала.
pub fn translations_from_page(page: &str, lang: &str) -> Option<String> {
    let state = preloaded_state(page)?;
    translations(&state).into_iter().find(|(l, _)| l.eq_ignore_ascii_case(lang)).map(|(_, u)| u)
}

/// `window.__PRELOADED_STATE__ = JSON.parse('…')` (строка JS с экранированием) или голый объект.
fn preloaded_state(page: &str) -> Option<Value> {
    let i = page.find("__PRELOADED_STATE__")?;
    let rest = page[i..].split_once('=')?.1.trim_start();
    if let Some(r) = rest.strip_prefix("JSON.parse(") {
        let q = r.chars().next().filter(|c| *c == '\'' || *c == '"')?;
        let body = &r[1..];
        let mut end = None;
        let mut esc = false;
        for (j, c) in body.char_indices() {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                end = Some(j);
                break;
            }
        }
        return serde_json::from_str(&unescape_js(&body[..end?])).ok();
    }
    serde_json::Deserializer::from_str(rest).into_iter::<Value>().next()?.ok()
}

/// Содержимое строкового литерала JS: `\'`, `\"`, `\\`, `\n`, `\xHH`, `\uXXXX`, `\u{…}`.
fn unescape_js(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('x') => {
                let h: String = (0..2).filter_map(|_| it.next()).collect();
                out.extend(u32::from_str_radix(&h, 16).ok().and_then(char::from_u32));
            }
            Some('u') => {
                let h: String = if it.peek() == Some(&'{') {
                    it.next();
                    let mut h = String::new();
                    for c in it.by_ref() {
                        if c == '}' {
                            break;
                        }
                        h.push(c);
                    }
                    h
                } else {
                    (0..4).filter_map(|_| it.next()).collect()
                };
                let n = u32::from_str_radix(&h, 16).unwrap_or(0xfffd);
                if (0xd800..0xdc00).contains(&n) {
                    // Суррогатная пара: `\uD83D\uDE00`
                    let mut look = it.clone();
                    if look.next() == Some('\\') && look.next() == Some('u') {
                        let lo: String = (0..4).filter_map(|_| look.next()).collect();
                        if let Some(lo) = u32::from_str_radix(&lo, 16).ok().filter(|l| (0xdc00..0xe000).contains(l)) {
                            it = look;
                            out.extend(char::from_u32(0x10000 + ((n - 0xd800) << 10) + (lo - 0xdc00)));
                            continue;
                        }
                    }
                }
                out.push(char::from_u32(n).unwrap_or('\u{fffd}'));
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

/// Пары (язык, адрес) переводов текущей песни: `songPage.song` — id, `entities.songs[id].translationSongs` —
/// id переводов, сами переводы лежат там же в `entities.songs`.
fn translations(state: &Value) -> Vec<(String, String)> {
    let songs = state.pointer("/entities/songs");
    let id = match state.pointer("/songPage/song") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => return Vec::new(),
    };
    let Some(ids) = songs.and_then(|s| s.get(&id)).and_then(|s| s.get("translationSongs")).and_then(Value::as_array) else { return Vec::new() };
    ids.iter()
        .filter_map(|i| {
            let e = songs?.get(i.as_u64()?.to_string())?;
            let url = e.get("url")?.as_str()?;
            let lang = e.get("language")?.as_str()?;
            url.starts_with("https://genius.com/").then(|| (lang.to_string(), url.to_string()))
        })
        .collect()
}

/// Метка раздела: `[Куплет 1]`, `[Verse 1]`.
pub fn is_marker(line: &str) -> bool {
    let l = line.trim();
    l.starts_with('[') && l.ends_with(']')
}

fn content(lines: &[String]) -> Vec<&str> {
    lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !is_marker(l)).collect()
}

/// Перевод по строкам оригинала, если непустых строк (без меток) поровну: сопоставление по
/// порядку. Результат — по элементу на строку оригинала; у пустых строк перевод пустой.
pub fn align(orig: &[String], tr: &[String]) -> Option<Vec<String>> {
    let t = content(tr);
    let o = content(orig);
    if o.is_empty() || o.len() != t.len() {
        return None;
    }
    let mut it = t.into_iter();
    Some(
        orig.iter()
            .map(|l| {
                let l = l.trim();
                if l.is_empty() || is_marker(l) {
                    String::new()
                } else {
                    it.next().unwrap_or_default().to_string()
                }
            })
            .collect(),
    )
}

/// Перевод целиком, когда сопоставить не вышло: без начальных/конечных пустых и без повторов пустых.
pub fn plain(tr: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in tr.iter().map(|l| l.trim()) {
        if l.is_empty() && out.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        out.push(l.to_string());
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

fn script_counts(lines: &[String]) -> (usize, usize) {
    let (mut cyr, mut lat) = (0, 0);
    for c in lines.iter().flat_map(|l| l.chars()) {
        if ('\u{400}'..='\u{52f}').contains(&c) {
            cyr += 1;
        } else if c.is_ascii_alphabetic() {
            lat += 1;
        }
    }
    (cyr, lat)
}

/// Текст в основном кириллицей (больше половины букв).
pub fn is_cyrillic(lines: &[String]) -> bool {
    let (c, l) = script_counts(lines);
    c * 2 > c + l
}

/// Текст английский: латиница и частые английские слова (>= 8% слов).
pub fn is_english(lines: &[String]) -> bool {
    const COMMON: [&str; 12] = ["the", "and", "you", "i", "to", "of", "a", "is", "in", "my", "me", "it"];
    let (c, l) = script_counts(lines);
    if l == 0 || l < c * 2 {
        return false;
    }
    let words: Vec<String> = lines.iter().flat_map(|l| l.split(|c: char| !c.is_alphabetic() && c != '\'')).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    !words.is_empty() && words.iter().filter(|w| COMMON.contains(&w.as_str())).count() * 100 >= words.len() * 8
}

/// Языки перевода по приоритету: сначала русский, потом английский. Русскую песню переводят
/// только на английский, английскую — только на русский.
pub fn langs_for(lines: &[String]) -> Vec<&'static str> {
    if is_cyrillic(lines) {
        vec!["en"]
    } else if is_english(lines) {
        vec!["ru"]
    } else {
        vec!["ru", "en"]
    }
}

/// Название языка для подписи.
pub fn lang_name(lang: &str) -> &'static str {
    match lang {
        "ru" => "русский",
        "en" => "английский",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_translations_in_state() {
        let page = r#"<script>window.__PRELOADED_STATE__ = JSON.parse('{\"songPage\":{\"song\":1},\"entities\":{\"songs\":{\"1\":{\"translationSongs\":[2,3,4]},\"2\":{\"language\":\"es\",\"url\":\"https://genius.com/Genius-es-hello\"},\"3\":{\"language\":\"ru\",\"title\":\"It\'s \\u041f\",\"url\":\"https://genius.com/Genius-russian-translations-adele-hello-lyrics\"},\"4\":{\"language\":\"en\",\"url\":\"http://evil.example/x\"},\"9\":{\"translationSongs\":[2]}}}}');</script>"#;
        assert_eq!(translations_from_page(page, "ru").as_deref(), Some("https://genius.com/Genius-russian-translations-adele-hello-lyrics"));
        assert_eq!(translations_from_page(page, "es").as_deref(), Some("https://genius.com/Genius-es-hello"));
        assert_eq!(translations_from_page(page, "en"), None);
        assert_eq!(translations_from_page(page, "uz"), None);
        assert_eq!(translations_from_page("<html></html>", "ru"), None);
    }

    #[test]
    fn aligns_lines() {
        let orig = v(&["one", "", "two", "three"]);
        let tr = v(&["[Куплет 1]", "раз", "два", "", "три"]);
        assert_eq!(align(&orig, &tr), Some(v(&["раз", "", "два", "три"])));
        assert_eq!(align(&orig, &v(&["раз", "два"])), None);
        assert_eq!(align(&[], &tr), None);
        assert_eq!(plain(&v(&["", "[A]", "x", "", "", "y", ""])), v(&["[A]", "x", "", "y"]));
    }

    #[test]
    fn language_heuristics() {
        assert!(is_cyrillic(&v(&["Привет мир", "ещё строка"])));
        assert!(!is_cyrillic(&v(&["Hello world", "привет"])));
        assert!(!is_cyrillic(&v(&["1234", ""])));
        assert!(is_english(&v(&["Hello, is it me you're looking for", "I can see it in your eyes"])));
        assert!(!is_english(&v(&["Ich liebe dich", "und du mich"])));
        assert!(!is_english(&v(&["Привет мир"])));
    }

    #[test]
    fn picks_languages_in_order() {
        assert_eq!(langs_for(&v(&["Привет мир, как дела"])), vec!["en"]);
        assert_eq!(langs_for(&v(&["I love you and you love me"])), vec!["ru"]);
        assert_eq!(langs_for(&v(&["Ich liebe dich", "mein Herz"])), vec!["ru", "en"]);
        assert_eq!(langs_for(&[]), vec!["ru", "en"]);
        let page = r#"window.__PRELOADED_STATE__ = {"songPage":{"song":1},"entities":{"songs":{"1":{"translationSongs":[5,6]},"5":{"language":"en","url":"https://genius.com/Genius-en-x"},"6":{"language":"ru","url":"https://genius.com/Genius-ru-x"}}}};"#;
        let pick = |langs: &[&str]| langs.iter().find_map(|l| translations_from_page(page, l).map(|u| (l.to_string(), u)));
        assert_eq!(pick(&["ru", "en"]).unwrap().0, "ru");
        assert_eq!(pick(&["en"]).unwrap().1, "https://genius.com/Genius-en-x");
        assert!(pick(&["uz"]).is_none());
    }

    /// Живая проверка: `cargo test -p yamusic-core live_translation -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_translation() {
        for (a, t) in [("Adele", "Hello"), ("Måneskin", "CORALINE"), ("Imagine Dragons", "Believer")] {
            let tr = find_translation(a, t, &["ru", "en"]);
            eprintln!("{a} — {t}: {:?}", tr.map(|x| (x.lang, x.url, x.lines.into_iter().filter(|l| !l.trim().is_empty()).take(2).collect::<Vec<_>>())));
        }
    }


}
