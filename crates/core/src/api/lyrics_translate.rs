//! Готовый перевод текста песни. Первый источник — Musixmatch (с личным токеном), запасной — Genius:
//! переводы там отдельные страницы песен («Genius Russian Translations» и т. п.); со страницы оригинала
//! на них ведут ссылки в `translationSongs` встроенного состояния. Машинного перевода нет.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;

use super::lyrics_ext::Meta;
use super::{genius, musixmatch};

const FIELD: char = '\u{1f}';

#[derive(Clone, Debug, PartialEq)]
pub struct Translation {
    /// Язык перевода: ru, en.
    pub lang: String,
    /// Строки перевода: у Genius — как на странице (пустые и метки `[Куплет 1]` на месте), у Musixmatch — только переведённые.
    pub lines: Vec<String>,
    /// Musixmatch отдаёт пары «строка оригинала — перевод»; у Genius пусто.
    pub pairs: Vec<(String, String)>,
    pub source: String,
    pub url: String,
}

impl Translation {
    /// Перевод по строкам оригинала `orig`: у Musixmatch — по совпавшим строкам, у Genius — по порядку,
    /// если число строк совпало. `None` — сопоставить не вышло. Результат — по элементу на строку оригинала.
    pub fn align_to(&self, orig: &[String]) -> Option<Vec<String>> {
        if self.pairs.is_empty() {
            align(orig, &self.lines)
        } else {
            match_lines(orig, &self.pairs)
        }
    }
}

/// Откуда брать перевод.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrSource {
    /// Musixmatch, а если на язык там перевода нет — Genius.
    Auto,
    Musixmatch,
    Genius,
}

impl TrSource {
    fn key(self) -> &'static str {
        match self {
            TrSource::Auto => "auto",
            TrSource::Musixmatch => "mxm",
            TrSource::Genius => "genius",
        }
    }

    fn from_key(k: &str) -> Option<TrSource> {
        [TrSource::Auto, TrSource::Musixmatch, TrSource::Genius].into_iter().find(|s| s.key() == k)
    }
}

/// Хвост ключа с номером токена Musixmatch: сменился токен — старое «перевода нет» не подходит.
fn token_suffix() -> String {
    super::lyrics_ext::token_suffix()
}

/// Ключ net_store запроса перевода: `lyrics-tr:{источник}\x1f{языки по приоритету}\x1f{meta}[\x1fmx{g}]`.
/// В нём выбранные язык и источник и номер токена; у Genius токен не нужен.
pub fn request_key(m: &Meta, langs: &[&str], src: TrSource) -> String {
    let mx = if src == TrSource::Genius { String::new() } else { token_suffix() };
    format!("lyrics-tr:{}{FIELD}{}{FIELD}{}{mx}", src.key(), langs.join(","), m.encode())
}

/// Выполнить запрос по аргументу ключа `lyrics-tr:` (без префикса).
pub fn run_request(arg: &str) -> Option<Translation> {
    let mut p = arg.splitn(3, FIELD);
    let src = TrSource::from_key(p.next()?)?;
    let langs: Vec<&str> = p.next()?.split(',').filter(|l| !l.is_empty()).collect();
    find(&Meta::decode(p.next()?)?, &langs, src)
}

/// Ключ net_store со списком языков перевода у обоих сервисов (меню): `lyrics-trl:{meta}[\x1fmx{g}]`.
pub fn options_key(m: &Meta) -> String {
    format!("lyrics-trl:{}{}", m.encode(), token_suffix())
}

/// Языки, на которые у песни есть перевод, по сервисам.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub musixmatch: Vec<String>,
    pub genius: Vec<String>,
}

pub fn run_options(arg: &str) -> Options {
    let Some(m) = Meta::decode(arg) else { return Options::default() };
    Options { musixmatch: musixmatch::translation_langs(&m), genius: genius_langs(&m) }
}

/// Перевод на первый из `langs`, который есть у песни (порядок — приоритет). На каждый язык
/// сначала Musixmatch, потом Genius (если `src` не ограничивает). `None` — не нашли.
pub fn find(m: &Meta, langs: &[&str], src: TrSource) -> Option<Translation> {
    langs.iter().find_map(|lang| {
        let mxm = (src != TrSource::Genius).then(|| musixmatch_translation(m, lang)).flatten();
        mxm.or_else(|| (src != TrSource::Musixmatch).then(|| genius_translation(m, lang)).flatten())
    })
}

fn musixmatch_translation(m: &Meta, lang: &str) -> Option<Translation> {
    let pairs = musixmatch::translation(m, lang)?;
    let lines = pairs.iter().map(|(_, t)| t.clone()).collect();
    Some(Translation { lang: lang.to_lowercase(), lines, pairs, source: "Musixmatch".into(), url: String::new() })
}

/// Переводы Genius по песням: `translationSongs` со страницы. Хранятся, пока идёт сеанс: меню языков
/// и сам перевод берут один и тот же список, поиск и страница нужны один раз.
type TrLinks = Vec<(String, String)>;
static GENIUS_LISTS: Mutex<Option<HashMap<String, TrLinks>>> = Mutex::new(None);
const GENIUS_LISTS_MAX: usize = 100;

/// Пары (язык, адрес) переводов песни на Genius. `None` — песню не нашли или сеть подвела.
fn genius_list(m: &Meta) -> Option<TrLinks> {
    let key = format!("{}{FIELD}{}", m.primary(), m.title);
    if let Some(l) = GENIUS_LISTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|c| c.get(&key)) {
        return Some(l.clone());
    }
    let hit = genius::search_song(m.primary(), &m.title)?;
    let list = translations_of_page(&genius::fetch_page(&hit.url)?);
    let mut c = GENIUS_LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let c = c.get_or_insert_with(HashMap::new);
    if c.len() >= GENIUS_LISTS_MAX {
        c.clear();
    }
    c.insert(key, list.clone());
    Some(list)
}

fn genius_langs(m: &Meta) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (l, _) in genius_list(m).unwrap_or_default() {
        let l = l.to_lowercase();
        if !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

fn genius_translation(m: &Meta, lang: &str) -> Option<Translation> {
    let tr_url = genius_list(m)?.into_iter().find(|(l, _)| l.eq_ignore_ascii_case(lang))?.1;
    let lines = genius::lyrics_from_html(&genius::fetch_page(&tr_url)?);
    if lines.iter().all(|l| l.trim().is_empty()) {
        crate::config::log(format!("перевод Genius: на {tr_url} нет текста"));
        return None;
    }
    Some(Translation { lang: lang.to_lowercase(), lines, pairs: Vec::new(), source: "Genius".into(), url: tr_url })
}

/// Все переводы со страницы оригинала: пары (язык, адрес).
fn translations_of_page(page: &str) -> Vec<(String, String)> {
    preloaded_state(page).map(|s| translations(&s)).unwrap_or_default()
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

/// Строка для сопоставления: нормализация Genius (регистр, пунктуация, скобки). Если от строки ничего
/// не осталось (`(Oh oh)`), то она же без самих скобок.
fn line_key(s: &str) -> String {
    let k = genius::normalize(s);
    if k.is_empty() {
        genius::normalize(&s.replace(['(', ')', '[', ']', '{', '}'], ""))
    } else {
        k
    }
}

/// Перевод по строкам оригинала: для каждой строки берётся перевод с тем же нормализованным текстом
/// оригинала. Повторы (припев) получают один перевод, строки без перевода и метки остаются пустыми.
/// `None` — не совпало ни одной строки.
pub fn match_lines(orig: &[String], pairs: &[(String, String)]) -> Option<Vec<String>> {
    let mut by_line: HashMap<String, &str> = HashMap::new();
    for (o, t) in pairs {
        let k = line_key(o);
        if !k.is_empty() {
            by_line.entry(k).or_insert(t.as_str());
        }
    }
    let out: Vec<String> = orig
        .iter()
        .map(|l| if is_marker(l) { String::new() } else { by_line.get(&line_key(l)).map(|t| t.to_string()).unwrap_or_default() })
        .collect();
    out.iter().any(|t| !t.is_empty()).then_some(out)
}

/// Название языка для подписи («русский»); пусто, если язык не известен.
pub fn lang_name(lang: &str) -> &'static str {
    let code = lang.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    match code.as_str() {
        "ru" => "русский",
        "en" => "английский",
        "es" => "испанский",
        "fr" => "французский",
        "de" => "немецкий",
        "it" => "итальянский",
        "pt" => "португальский",
        "nl" => "нидерландский",
        "sv" => "шведский",
        "no" | "nb" => "норвежский",
        "da" => "датский",
        "fi" => "финский",
        "pl" => "польский",
        "cs" => "чешский",
        "sk" => "словацкий",
        "hu" => "венгерский",
        "ro" => "румынский",
        "bg" => "болгарский",
        "sr" => "сербский",
        "hr" => "хорватский",
        "el" => "греческий",
        "tr" => "турецкий",
        "uk" => "украинский",
        "be" => "белорусский",
        "kk" => "казахский",
        "uz" => "узбекский",
        "ar" => "арабский",
        "he" => "иврит",
        "fa" => "персидский",
        "hi" => "хинди",
        "id" => "индонезийский",
        "vi" => "вьетнамский",
        "th" => "тайский",
        "ja" => "японский",
        "ko" => "корейский",
        "zh" => "китайский",
        _ => "",
    }
}

/// Название для подписи и меню: известное имя или сам код.
pub fn lang_label(lang: &str) -> String {
    match lang_name(lang) {
        "" => lang.to_string(),
        n => n.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translations_from_page(page: &str, lang: &str) -> Option<String> {
        translations_of_page(page).into_iter().find(|(l, _)| l.eq_ignore_ascii_case(lang)).map(|(_, u)| u)
    }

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

    fn pairs(a: &[(&str, &str)]) -> Vec<(String, String)> {
        a.iter().map(|(o, t)| (o.to_string(), t.to_string())).collect()
    }

    #[test]
    fn matches_lines_by_text() {
        let orig = v(&["[Chorus]", "First time I saw you,", "", "Pain! (oh)", "(Oh oh)", "first time i saw you", "Unknown line", "Pain!"]);
        let tr = pairs(&[("First time I saw you", "Впервые увидел тебя"), ("Pain!", "Боль!"), ("Oh oh", "О-о"), ("Lost", "Потерян")]);
        let got = match_lines(&orig, &tr).unwrap();
        // Метка и пустая строка пусты; регистр и пунктуация не мешают; повторы дают один перевод;
        // строка без перевода пуста; число строк с числом переводов не связано.
        assert_eq!(got, v(&["", "Впервые увидел тебя", "", "Боль!", "О-о", "Впервые увидел тебя", "", "Боль!"]));
        assert_eq!(got.len(), orig.len());
        // Ни одна строка не совпала — сопоставления нет.
        assert_eq!(match_lines(&v(&["abc", "def"]), &tr), None);
        assert_eq!(match_lines(&[], &tr), None);
        assert_eq!(match_lines(&orig, &[]), None);
        // При двух переводах одной строки берётся первый.
        assert_eq!(match_lines(&v(&["Hey"]), &pairs(&[("hey", "а"), ("Hey!", "б")])), Some(v(&["а"])));
    }

    #[test]
    fn translation_aligns_by_source() {
        let mx = Translation { lang: "ru".into(), lines: v(&["раз"]), pairs: pairs(&[("one", "раз")]), source: "Musixmatch".into(), url: String::new() };
        assert_eq!(mx.align_to(&v(&["one", "two"])), Some(v(&["раз", ""])));
        let gn = Translation { lang: "ru".into(), lines: v(&["[Куплет]", "раз", "два"]), pairs: vec![], source: "Genius".into(), url: String::new() };
        assert_eq!(gn.align_to(&v(&["one", "two"])), Some(v(&["раз", "два"])));
        assert_eq!(gn.align_to(&v(&["one"])), None);
    }

    fn meta() -> Meta {
        Meta { id: "1".into(), title: "Believer".into(), artists: vec!["Imagine Dragons".into()], album: "Evolve".into(), duration_s: 204 }
    }

    #[test]
    fn request_keys_carry_source_language_and_token() {
        let m = meta();
        let auto = request_key(&m, &["ru", "en"], TrSource::Auto);
        let mxm = request_key(&m, &["ru"], TrSource::Musixmatch);
        let genius = request_key(&m, &["ru"], TrSource::Genius);
        assert!(auto.starts_with("lyrics-tr:auto\u{1f}ru,en\u{1f}"));
        assert_ne!(mxm, genius);
        assert_ne!(request_key(&m, &["en"], TrSource::Musixmatch), mxm);
        assert_ne!(request_key(&m, &["ru"], TrSource::Auto), request_key(&m, &["ru", "en"], TrSource::Auto));
        // Метаданные читаются обратно из того, что идёт после источника и языков.
        let arg = mxm.strip_prefix("lyrics-tr:").unwrap();
        let mut p = arg.splitn(3, FIELD);
        assert_eq!(TrSource::from_key(p.next().unwrap()), Some(TrSource::Musixmatch));
        assert_eq!(p.next(), Some("ru"));
        assert_eq!(Meta::decode(p.next().unwrap()), Some(m.clone()));
        assert_eq!(TrSource::from_key("bogus"), None);
        assert!(options_key(&m).starts_with("lyrics-trl:"));
        // Плохие аргументы не доходят до сети.
        assert_eq!(run_request("bogus\u{1f}ru\u{1f}x"), None);
        assert_eq!(run_request("auto\u{1f}ru\u{1f}не-meta"), None);
        assert_eq!(run_options("не-meta"), Options::default());
    }

    #[test]
    fn language_names() {
        assert_eq!(lang_name("ru"), "русский");
        assert_eq!(lang_name("PT-br"), "португальский");
        assert_eq!(lang_name("xx"), "");
        assert_eq!(lang_label("de"), "немецкий");
        assert_eq!(lang_label("xx"), "xx");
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

    /// Живая проверка Genius: `cargo test -p yamusic-core live_translation -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_translation() {
        for (a, t) in [("Adele", "Hello"), ("Måneskin", "CORALINE"), ("Imagine Dragons", "Believer")] {
            let m = Meta { id: "0".into(), title: t.into(), artists: vec![a.into()], album: String::new(), duration_s: 0 };
            let tr = find(&m, &["ru", "en"], TrSource::Genius);
            eprintln!("{a} — {t}: {:?}", tr.map(|x| (x.lang, x.url, x.lines.into_iter().filter(|l| !l.trim().is_empty()).take(2).collect::<Vec<_>>())));
        }
    }
}
