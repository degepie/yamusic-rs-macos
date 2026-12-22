//! Настройки (config.json), папка данных приложения и лог.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Длина кроссфейда, когда его включают в настройках.
pub const CROSSFADE_SECS: u32 = 6;
/// Сколько секунд можно выбрать ползунком кроссфейда.
pub const CROSSFADE_RANGE: std::ops::RangeInclusive<u32> = 1..=10;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    /// Токен OAuth в памяти. На диске лежит только зашифрованным (`token_sealed`).
    #[serde(skip)]
    pub token: Option<String>,
    #[serde(skip)]
    pub refresh_token: Option<String>,
    /// Токены под DPAPI или в связке ключей Linux (src/secret.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    token_sealed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_sealed: Option<String>,
    /// Токен открытым текстом: старый формат или Linux без связки ключей. Как только спрятать есть
    /// куда, при запуске переносится туда.
    #[serde(rename = "token", skip_serializing_if = "Option::is_none")]
    token_plain: Option<String>,
    /// Unix-время, когда токен истечёт.
    pub token_expires: Option<u64>,
    /// Отдельный токен колонок Яндекса (право `quasar:glagol`) и его продление. Как основной
    /// токен, на диске только в защищённом хранилище, открытым текстом не бывает никогда.
    #[serde(skip)]
    pub speakers_token: Option<String>,
    #[serde(skip)]
    pub speakers_refresh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speakers_sealed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speakers_refresh_sealed: Option<String>,
    pub speakers_expires: Option<u64>,
    pub volume: f32,
    /// На macOS громкость плеера уже заменена громкостью системы (см. `gui::remote::watch_volume`).
    pub system_volume: bool,
    pub discord_enabled: bool,
    pub discord_app_id: String,
    /// system / light / dark
    pub theme: String,
    /// 0 превосходное, 1 оптимальное, 2 экономичное
    pub quality: u8,
    pub eq_on: bool,
    pub eq_preset: usize,
    pub eq_preamp: f32,
    pub eq_gains: [f32; 10],
    /// Язык интерфейса Яндекса: ru, en, uz, kk — уходит в Accept-Language.
    pub lang: String,
    pub navbar_collapsed: bool,
    pub hide_nav_trends: bool,
    pub hide_nav_concerts: bool,
    pub hide_nav_nonmusic: bool,
    /// smooth — все анимации, lite — без анимаций и с урезанными кэшами.
    pub mode: String,
    /// modern — как десктопное приложение, classic — как старое приложение из Microsoft Store.
    pub skin: String,
    /// Рамка оконного окружения: на Linux — как у KDE, на Windows — стандартное окно. Иначе своя.
    pub system_frame: bool,
    /// Куда скачивать треки. Пусто — Музыка\Яндекс Музыка.
    pub download_dir: String,
    /// Скачивать FLAC, если он есть у трека.
    pub download_flac: bool,
    /// Личный токен Musixmatch в памяти. На диске только в защищённом хранилище (`musixmatch_sealed`),
    /// открытым текстом в config.json не попадает никогда.
    #[serde(skip)]
    pub musixmatch_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    musixmatch_sealed: Option<String>,
    /// Искать текст песни на других сервисах (LRCLIB, Genius, NetEase, а с токеном и Musixmatch), если у Яндекса его нет.
    pub lyrics_ext: bool,
    /// Громкость в децибелах, а не квадратом положения ползунка.
    pub log_volume: bool,
    /// Блоки главной и «Книг и подкастов», которые скрыл пользователь.
    pub hidden_blocks: Vec<HiddenBlock>,
    /// Раз в полчаса спрашивать GitHub о новой версии.
    pub check_updates: bool,
    /// Открывать страницу релиза вместо установки обновления из приложения.
    pub update_notify_only: bool,
    /// «Треки 18+» в меню профиля.
    pub allow_explicit: bool,
    /// Добавлять треки в конец плейлиста, а не в начало.
    pub add_to_end: bool,
    /// Пятно «Моей волны» движется. Выключено: анимация всё время тратит процессор.
    pub wave_motion: bool,
    /// Приёмник: компьютер виден среди колонок в приложении на телефоне и играет, что с него пришлют.
    pub receiver: bool,
    /// Рисовать на видеокарте (Linux — Vulkan, macOS — Metal). Плавнее и почти без процессора
    /// на анимациях, но +15–20 МБ памяти на драйвер. Применяется при запуске.
    pub gpu_render: bool,
    /// Сколько секунд треки перетекают друг в друга; ноль — без кроссфейда.
    pub crossfade_secs: u32,
    /// Длина кроссфейда с ползунка, запоминается и при выключенном.
    pub crossfade_len: u32,
    /// Обычное окно при выходе, в пикселях экрана (место на macOS — в точках). На Wayland места окна не узнать.
    pub window_pos: Option<[i32; 2]>,
    pub window_size: Option<[u32; 2]>,
    pub window_maximized: bool,
    /// Место мини-плеера при выходе.
    pub mini_pos: Option<[i32; 2]>,
    /// Размер мини-режима в классическом интерфейсе.
    pub mini_size: Option<[u32; 2]>,
    /// Горячие клавиши, которые поменял пользователь: действие → клавиши по ячейкам, "" — пусто.
    pub hotkeys: std::collections::BTreeMap<String, Vec<String>>,
}

/// Блок запоминается по id из скелета: он постоянный («recommended_playlists»), а заголовок
/// меняется («Летняя» → «Осенняя»). Заголовок — только чтобы показать список в настройках.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct HiddenBlock {
    pub id: String,
    pub title: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            token: None,
            refresh_token: None,
            token_sealed: None,
            musixmatch_token: None,
            musixmatch_sealed: None,
            refresh_sealed: None,
            token_plain: None,
            token_expires: None,
            speakers_token: None,
            speakers_refresh: None,
            speakers_sealed: None,
            speakers_refresh_sealed: None,
            speakers_expires: None,
            volume: 0.6,
            system_volume: false,
            discord_enabled: true,
            discord_app_id: String::new(),
            theme: "system".into(),
            quality: 0,
            eq_on: false,
            eq_preset: 1,
            eq_preamp: 1.0,
            eq_gains: [0.0; 10],
            lang: "ru".into(),
            navbar_collapsed: false,
            hide_nav_trends: false,
            hide_nav_concerts: false,
            hide_nav_nonmusic: false,
            mode: "smooth".into(),
            skin: "modern".into(),
            system_frame: false,
            download_dir: String::new(),
            download_flac: false,
            lyrics_ext: true,
            log_volume: false,
            hidden_blocks: Vec::new(),
            check_updates: true,
            update_notify_only: false,
            allow_explicit: true,
            add_to_end: false,
            wave_motion: false,
            receiver: true,
            gpu_render: true,
            crossfade_secs: 0,
            crossfade_len: CROSSFADE_SECS,
            window_pos: None,
            window_size: None,
            window_maximized: false,
            mini_pos: None,
            mini_size: None,
            hotkeys: Default::default(),
        }
    }
}

/// Как `seal` ссылается на запись «speakers» в связке ключей (src/platform/secret.rs). Где
/// связки нет (Windows, Android), открыть по ней нечего, и токен колонок живёт только до входа заново.
const SPEAKERS_LINK: &str = "keyring:speakers";

/// Платформенный адаптер хранилища секретов.
#[derive(Clone, Copy)]
pub struct Secrets {
    pub open: fn(&str) -> Option<String>,
    pub seal: fn(&str, &str) -> Option<String>,
    pub forget: fn(&str),
}

struct Env {
    dir: PathBuf,
    cache_dir: PathBuf,
    secrets: Secrets,
}

static ENV: OnceLock<Env> = OnceLock::new();

fn noop_open(_: &str) -> Option<String> {
    None
}

fn noop_seal(_: &str, _: &str) -> Option<String> {
    None
}

fn noop_forget(_: &str) {}

const NOOP_SECRETS: Secrets = Secrets { open: noop_open, seal: noop_seal, forget: noop_forget };

impl Secrets {
    /// Заглушка хранилища секретов для платформ с изолированной папкой данных.
    pub const fn noop() -> Self {
        NOOP_SECRETS
    }
}

/// Задать папки настроек, кэша и хранилище секретов до первого обращения к конфигу.
pub fn init(dir: PathBuf, cache_dir: PathBuf, secrets: Secrets) {
    let _ = ENV.set(Env { dir, cache_dir, secrets });
}

fn secrets() -> Secrets {
    ENV.get().map_or(NOOP_SECRETS, |e| e.secrets)
}

/// Папка настроек внутри `base` с тихим переносом старых имён (`yamusic-lite`, `yawave`).
pub fn resolve_app_dir(base: &Path) -> PathBuf {
    let dir = base.join("yamusic-rs");
    if !dir.exists() {
        if let Some(old) = ["yamusic-lite", "yawave"].iter().map(|n| base.join(n)).find(|p| p.exists()) {
            if std::fs::rename(&old, &dir).is_err() {
                return old;
            }
        }
    }
    dir
}

/// Папка данных приложения (%APPDATA%\yamusic-rs или ~/.config/yamusic-rs).
pub fn dir() -> PathBuf {
    ENV.get().map(|e| e.dir.clone()).unwrap_or_else(|| std::env::temp_dir().join("yamusic-rs"))
}

/// Папка кэша скачанных шрифтов и значков.
pub fn cache_dir() -> PathBuf {
    ENV.get().map(|e| e.cache_dir.clone()).unwrap_or_else(|| std::env::temp_dir().join("yamusic-rs"))
}

impl Config {
    /// Длина кроссфейда.
    pub fn crossfade(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.crossfade_secs.into())
    }

    /// Длина кроссфейда с ползунка в допустимых пределах.
    pub fn crossfade_len(&self) -> u32 {
        self.crossfade_len.clamp(*CROSSFADE_RANGE.start(), *CROSSFADE_RANGE.end())
    }

    /// Только `gpu_render`, до создания окна: без расшифровки токенов и прочего `load`.
    pub fn gpu_render_saved() -> bool {
        std::fs::read_to_string(dir().join("config.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("gpu_render").and_then(|g| g.as_bool()))
            .unwrap_or(Config::default().gpu_render)
    }

    pub fn load() -> Self {
        let path = dir().join("config.json");
        let mut c = match std::fs::read_to_string(&path) {
            Ok(s) => Self::parse(&s).unwrap_or_else(|| {
                // Испорченный файл не затираем молча: копия остаётся рядом.
                let _ = std::fs::copy(&path, dir().join("config.json.bad"));
                let (c, bad) = Self::parse_by_field(&s);
                log(format!("config.json не читается целиком, сброшены: {}; копия в config.json.bad", bad.join(", ")));
                c
            }),
            Err(_) => Config::default(),
        };
        let sec = secrets();
        c.open_speakers(sec);
        c.token = c.token_sealed.as_deref().and_then(sec.open);
        c.refresh_token = c.refresh_sealed.as_deref().and_then(sec.open);
        c.musixmatch_token = c.musixmatch_sealed.as_deref().and_then(sec.open);
        if c.token.is_none() && c.token_sealed.is_some() {
            log("сохранённый токен не прочитался (другая учётная запись, связка ключей заперта или в ней нет записи?) — нужно войти заново");
        }
        if let Some(plain) = c.token_plain.clone().filter(|t| !t.trim().is_empty()) {
            if c.token.is_none() {
                c.token = Some(plain.trim().to_string());
            }
            // Открытый токен с диска убираем сразу.
            c.save();
        }
        c
    }

    /// Токены колонок из хранилища. Нет ссылки в config.json, а запись «speakers» в хранилище есть
    /// (токен уже сохранила проба) — берём её и запоминаем ссылку.
    fn open_speakers(&mut self, sec: Secrets) {
        if self.speakers_sealed.is_none() && (sec.open)(SPEAKERS_LINK).is_some() {
            self.speakers_sealed = Some(SPEAKERS_LINK.into());
        }
        self.speakers_token = self.speakers_sealed.as_deref().and_then(sec.open);
        self.speakers_refresh = self.speakers_refresh_sealed.as_deref().and_then(sec.open);
    }

    /// Спрятать токены колонок в `disk`; не вышло (спрятать негде) — на диск они не попадают.
    fn seal_speakers(&self, disk: &mut Config, sec: Secrets) {
        if let Some(t) = &self.speakers_token {
            disk.speakers_sealed = (sec.seal)("speakers", t);
        }
        if let Some(t) = &self.speakers_refresh {
            disk.speakers_refresh_sealed = (sec.seal)("speakers_refresh", t);
        }
    }

    /// Новые токены колонок в память; в защищённое хранилище они попадают при `save`.
    pub fn set_speakers(&mut self, access: String, refresh: Option<String>, expires: Option<u64>) {
        self.speakers_token = Some(access);
        if refresh.is_some() {
            self.speakers_refresh = refresh;
        }
        self.speakers_expires = expires;
    }

    /// Отключить колонки: убрать токены и из памяти, и с диска, и из хранилища.
    pub fn forget_speakers(&mut self) {
        self.forget_speakers_in(secrets());
    }

    fn forget_speakers_in(&mut self, sec: Secrets) {
        self.speakers_token = None;
        self.speakers_refresh = None;
        self.speakers_sealed = None;
        self.speakers_refresh_sealed = None;
        self.speakers_expires = None;
        (sec.forget)("speakers");
        (sec.forget)("speakers_refresh");
    }

    fn parse(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }

    /// Настройки по одной: одно нечитаемое значение (например, `null` вместо числа после NaN)
    /// сбрасывает только себя, а не весь файл вместе со входом. Второе — имена сброшенных.
    fn parse_by_field(s: &str) -> (Self, Vec<String>) {
        let Ok(serde_json::Value::Object(file)) = serde_json::from_str(s) else { return (Config::default(), vec!["всё".into()]) };
        let Ok(mut merged) = serde_json::to_value(Config::default()) else { return (Config::default(), vec!["всё".into()]) };
        let mut c = Config::default();
        let mut bad = Vec::new();
        for (key, value) in file {
            let mut probe = merged.clone();
            probe[key.as_str()] = value;
            if let Ok(parsed) = serde_json::from_value::<Config>(probe.clone()) {
                merged = probe;
                c = parsed;
            } else {
                bad.push(key);
            }
        }
        (c, bad)
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(dir());
        let mut disk = self.clone();
        // Токен не прочитался (связка ключей заперта) — запись о нём не трогаем, иначе после
        // разблокировки входить придётся заново. Стирают её только forget_token и forget_refresh.
        let sec = secrets();
        if let Some(t) = &self.token {
            disk.token_sealed = (sec.seal)("token", t);
        }
        if let Some(t) = &self.refresh_token {
            disk.refresh_sealed = (sec.seal)("refresh", t);
        }
        self.seal_speakers(&mut disk, sec);
        // Токен Musixmatch открытым текстом на диск не пишется: нет защищённого места — живёт до выхода.
        if let Some(t) = &self.musixmatch_token {
            disk.musixmatch_sealed = (sec.seal)("musixmatch", t);
        }
        // Спрятать некуда (Linux без связки ключей) — открытым текстом, в файле только для владельца.
        disk.token_plain = if disk.token_sealed.is_none() { self.token.clone() } else { None };
        if let Ok(s) = serde_json::to_string_pretty(&disk) {
            let path = dir().join("config.json");
            let tmp = dir().join("config.json.tmp");
            if write_private(&tmp, s.as_bytes()).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    /// Выход или токен отозван: убрать и из памяти, и с диска.
    pub fn forget_token(&mut self) {
        self.token = None;
        self.token_sealed = None;
        (secrets().forget)("token");
    }

    /// Новый токен Musixmatch; пустой — удалить и из памяти, и из хранилища.
    /// Прячется сразу: true — лежит в защищённом хранилище и переживёт перезапуск.
    pub fn set_musixmatch_token(&mut self, t: &str) -> bool {
        let t = t.trim();
        if t.is_empty() {
            self.musixmatch_token = None;
            self.musixmatch_sealed = None;
            (secrets().forget)("musixmatch");
            false
        } else {
            self.musixmatch_token = Some(t.to_string());
            self.musixmatch_sealed = (secrets().seal)("musixmatch", t);
            self.musixmatch_sealed.is_some()
        }
    }

    /// Токен Musixmatch прочитан из защищённого хранилища (или только что туда положен).
    pub fn musixmatch_stored(&self) -> bool {
        self.musixmatch_token.is_some() && self.musixmatch_sealed.is_some()
    }

    pub fn forget_refresh(&mut self) {
        self.refresh_token = None;
        self.refresh_sealed = None;
        (secrets().forget)("refresh");
    }
}

/// На Linux без связки ключей токен лежит открытым текстом, поэтому файл сразу создаётся
/// только для владельца, а не получает права после записи.
fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
        // Права задаются только новому файлу, у оставшегося старого .tmp они бы не поменялись.
        let _ = std::fs::remove_file(path);
    }
    o.open(path)?.write_all(data)
}

/// Ошибка вместе с причинами. reqwest сам пишет только «error sending request», а что
/// случилось на самом деле (DNS, TLS, прокси, таймаут), лежит в source().
pub fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(x) = src {
        s.push_str(": ");
        s.push_str(&x.to_string());
        src = x.source();
    }
    s
}

/// Лог в log.txt папки настроек.
pub fn log(msg: impl AsRef<str>) {
    let msg = msg.as_ref();
    #[cfg(debug_assertions)]
    eprintln!("{msg}");
    // Тесты нарочно вызывают ошибки («Лайк не сохранился: offline»): настоящему журналу они не нужны.
    if cfg!(test) {
        return;
    }
    let _ = std::fs::create_dir_all(dir());
    let path = dir().join("log.txt");
    if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{t}] {msg}");
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn bad_value_resets_only_itself() {
        let s = r#"{"volume": null, "theme": "dark", "crossfade_secs": 6, "eq_gains": [1.0]}"#;
        assert!(Config::parse(s).is_none());
        let (c, mut bad) = Config::parse_by_field(s);
        bad.sort();
        assert_eq!(bad, ["eq_gains", "volume"]);
        assert_eq!(c.theme, "dark");
        assert_eq!(c.crossfade_secs, 6);
        assert_eq!(c.volume, Config::default().volume);
        assert_eq!(c.eq_gains, Config::default().eq_gains);
    }

    /// Уникальная временная папка: тесты идут параллельно, свои папки не должны пересекаться.
    fn temp_base() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("yamusic-config-test-{}-{}-{}", std::process::id(), n, t));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    thread_local! {
        static VAULT: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
    }

    /// Хранилище для тестов: у каждого теста свой поток, значит, и своя копия.
    fn fake_vault() -> Secrets {
        fn seal(name: &str, plain: &str) -> Option<String> {
            VAULT.with(|v| v.borrow_mut().insert(name.into(), plain.into()));
            Some(format!("keyring:{name}"))
        }
        fn open(sealed: &str) -> Option<String> {
            VAULT.with(|v| v.borrow().get(sealed.strip_prefix("keyring:")?).cloned())
        }
        fn forget(name: &str) {
            VAULT.with(|v| v.borrow_mut().remove(name));
        }
        Secrets { open, seal, forget }
    }

    fn on_disk(c: &Config, sec: Secrets) -> (Config, String) {
        let mut disk = c.clone();
        c.seal_speakers(&mut disk, sec);
        let s = serde_json::to_string(&disk).unwrap();
        (disk, s)
    }

    #[test]
    fn speakers_tokens_are_sealed_and_never_plain_on_disk() {
        let sec = fake_vault();
        let mut c = Config::default();
        c.set_speakers("y0_speakers".into(), Some("refresh-speakers".into()), Some(42));
        let (_, s) = on_disk(&c, sec);
        assert!(!s.contains("y0_speakers"));
        assert!(!s.contains("refresh-speakers"));
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["speakers_sealed"], "keyring:speakers");
        assert_eq!(v["speakers_refresh_sealed"], "keyring:speakers_refresh");
        assert_eq!(v["speakers_expires"], 42);
        assert!(v.get("speakers_token").is_none() && v.get("speakers_refresh").is_none());
    }

    #[test]
    fn speakers_tokens_survive_restart_and_forget_clears_them() {
        let sec = fake_vault();
        let mut c = Config::default();
        c.set_speakers("y0_speakers".into(), Some("refresh-speakers".into()), Some(7));
        let (disk, s) = on_disk(&c, sec);
        // Перезапуск: из файла только ссылки, значения возвращает хранилище.
        let mut back = Config::parse(&s).unwrap();
        assert!(back.speakers_token.is_none());
        back.open_speakers(sec);
        assert_eq!(back.speakers_token.as_deref(), Some("y0_speakers"));
        assert_eq!(back.speakers_refresh.as_deref(), Some("refresh-speakers"));
        assert_eq!(back.speakers_expires, Some(7));
        assert_eq!(disk.speakers_sealed, back.speakers_sealed);
        back.forget_speakers_in(sec);
        let (_, s) = on_disk(&back, sec);
        assert!(!s.contains("speakers_sealed") && !s.contains("speakers_refresh_sealed"));
        assert!(back.speakers_token.is_none() && back.speakers_refresh.is_none() && back.speakers_expires.is_none());
        let mut again = Config::parse(&s).unwrap();
        again.open_speakers(sec);
        assert!(again.speakers_token.is_none(), "запись из хранилища стёрта");
    }

    #[test]
    fn speakers_token_saved_by_probe_is_picked_up_without_link_in_file() {
        let sec = fake_vault();
        (sec.seal)("speakers", "y0_probe");
        let mut c = Config::parse("{}").unwrap();
        assert!(c.speakers_sealed.is_none());
        c.open_speakers(sec);
        assert_eq!(c.speakers_token.as_deref(), Some("y0_probe"));
        assert_eq!(c.speakers_sealed.as_deref(), Some("keyring:speakers"));
        // Записи нет — ничего не выдумываем.
        let mut none = Config::default();
        (sec.forget)("speakers");
        none.open_speakers(sec);
        assert!(none.speakers_token.is_none() && none.speakers_sealed.is_none());
    }

    #[test]
    fn speakers_token_without_vault_stays_in_memory_only() {
        let mut c = Config::default();
        c.set_speakers("y0_speakers".into(), None, None);
        let (_, s) = on_disk(&c, Secrets::noop());
        assert!(!s.contains("y0_speakers"));
    }

    #[test]
    fn crossfade_secs_becomes_duration() {
        assert_eq!(Config::default().crossfade(), std::time::Duration::ZERO);
        let c = Config { crossfade_secs: 6, ..Config::default() };
        assert_eq!(c.crossfade(), std::time::Duration::from_secs(6));
    }

    #[test]
    fn crossfade_len_clamped_to_range() {
        let c = Config { crossfade_len: 5, ..Config::default() };
        assert_eq!(c.crossfade_len(), 5);
        let c = Config { crossfade_len: 0, ..Config::default() };
        assert_eq!(c.crossfade_len(), *CROSSFADE_RANGE.start());
        let c = Config { crossfade_len: 99, ..Config::default() };
        assert_eq!(c.crossfade_len(), *CROSSFADE_RANGE.end());
    }

    #[test]
    fn empty_object_parses_to_defaults() {
        let c = Config::parse("{}").unwrap();
        let d = Config::default();
        assert_eq!(c.volume, d.volume);
        assert_eq!(c.theme, d.theme);
        assert_eq!(c.mode, d.mode);
        assert!(c.gpu_render == d.gpu_render);
        assert_eq!(c.crossfade_len, d.crossfade_len);
        assert!(c.hotkeys.is_empty());
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let c = Config::parse(r#"{"theme": "dark", "future_setting": {"a": 1}}"#).unwrap();
        assert_eq!(c.theme, "dark");
    }

    #[test]
    fn wrong_type_fails_whole_parse() {
        assert!(Config::parse(r#"{"volume": "громко"}"#).is_none());
    }

    #[test]
    fn bad_json_resets_everything() {
        for s in ["не json", "[1, 2]", "42", "null", r#""строка""#] {
            let (c, bad) = Config::parse_by_field(s);
            assert_eq!(bad, ["всё"], "для {s:?}");
            assert_eq!(c.volume, Config::default().volume);
            assert_eq!(c.theme, Config::default().theme);
        }
    }

    #[test]
    fn empty_object_resets_nothing() {
        let (c, bad) = Config::parse_by_field("{}");
        assert!(bad.is_empty());
        let d = Config::default();
        assert_eq!(c.volume, d.volume);
        assert_eq!(c.theme, d.theme);
        assert_eq!(c.eq_gains, d.eq_gains);
        assert!(c.hotkeys.is_empty());
    }

    #[test]
    fn good_fields_survive_bad_ones() {
        let s = r#"{"theme": 42, "quality": 2, "volume": null, "lang": "en", "check_updates": false}"#;
        let (c, mut bad) = Config::parse_by_field(s);
        bad.sort();
        assert_eq!(bad, ["theme", "volume"]);
        assert_eq!(c.quality, 2);
        assert_eq!(c.lang, "en");
        assert!(!c.check_updates);
        assert_eq!(c.theme, Config::default().theme);
        assert_eq!(c.volume, Config::default().volume);
    }

    /// Поля token и refresh_token живут только в памяти (serde skip) и в JSON не попадают.
    /// Под ключом "token" сериализуется уже token_plain (см. круглый тест ниже) — здесь же
    /// проверяем, что значение из памяти нигде в строке не встречается.
    #[test]
    fn plain_tokens_never_reach_json() {
        let c = Config { token: Some("fake-token".into()), refresh_token: Some("fake-refresh".into()), ..Config::default() };
        let s = serde_json::to_string(&c).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        let m = v.as_object().unwrap();
        assert!(!m.contains_key("refresh_token"));
        assert!(!s.contains("fake-token"));
        assert!(!s.contains("fake-refresh"));
    }

    /// Открытый токен (старый формат или Linux без связки ключей) лежит в файле под ключом
    /// "token": save() кладёт его в token_plain, а serde читает то же имя обратно.
    #[test]
    fn plain_token_round_trips_under_token_key() {
        let c = Config { token_plain: Some("fake-plain".into()), ..Config::default() };
        let s = serde_json::to_string(&c).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["token"], "fake-plain");
        let back = Config::parse(&s).unwrap();
        assert_eq!(back.token_plain.as_deref(), Some("fake-plain"));
        assert!(back.token.is_none());
    }

    #[test]
    fn sealed_and_plain_tokens_skipped_when_none() {
        let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&Config::default()).unwrap()).unwrap();
        let m = v.as_object().unwrap();
        assert!(!m.contains_key("token"));
        assert!(!m.contains_key("token_sealed"));
        assert!(!m.contains_key("refresh_sealed"));
        let mut c = Config { token_sealed: Some("fake-sealed".into()), ..Config::default() };
        c.refresh_sealed = Some("fake-refresh-sealed".into());
        let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        let m = v.as_object().unwrap();
        assert_eq!(m["token_sealed"], "fake-sealed");
        assert_eq!(m["refresh_sealed"], "fake-refresh-sealed");
        assert!(!m.contains_key("token"));
    }

    #[test]
    fn old_plain_token_key_reads_into_token_plain() {
        let c = Config::parse(r#"{"token": "fake-token"}"#).unwrap();
        assert_eq!(c.token_plain.as_deref(), Some("fake-token"));
        assert!(c.token.is_none());
    }

    #[test]
    fn resolve_app_dir_finds_nothing_and_creates_nothing() {
        let base = temp_base();
        let dir = resolve_app_dir(&base);
        assert_eq!(dir, base.join("yamusic-rs"));
        assert!(!dir.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn resolve_app_dir_renames_yamusic_lite() {
        let base = temp_base();
        let old = base.join("yamusic-lite");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.json"), "старый").unwrap();
        let dir = resolve_app_dir(&base);
        assert_eq!(dir, base.join("yamusic-rs"));
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), "старый");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn resolve_app_dir_renames_yawave() {
        let base = temp_base();
        let old = base.join("yawave");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("log.txt"), "старый").unwrap();
        let dir = resolve_app_dir(&base);
        assert_eq!(dir, base.join("yamusic-rs"));
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(dir.join("log.txt")).unwrap(), "старый");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn resolve_app_dir_prefers_existing_yamusic_rs() {
        let base = temp_base();
        let dir = base.join("yamusic-rs");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "новая").unwrap();
        let old = base.join("yamusic-lite");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.json"), "старая").unwrap();
        assert_eq!(resolve_app_dir(&base), dir);
        assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), "новая");
        assert_eq!(std::fs::read_to_string(old.join("config.json")).unwrap(), "старая");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn write_private_writes_data_with_owner_only_rights() {
        let base = temp_base();
        let path = base.join("config.json.tmp");
        write_private(&path, b"dan-nye").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"dan-nye");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            // Старый файл с другими правами перезаписывается и получает свои 0o600.
            std::fs::write(&path, b"starye").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            write_private(&path, b"novye").unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"novye");
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Ошибка с одной причиной через source() — как у reqwest. Причину держим боксом
    /// с динамическим типом, чтобы цепочку строить из уже созданных ошибок без перемещений.
    struct WrapError {
        msg: &'static str,
        source: Option<Box<dyn std::error::Error>>,
    }

    impl std::fmt::Debug for WrapError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl std::fmt::Display for WrapError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl std::error::Error for WrapError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.source.as_deref()
        }
    }

    #[test]
    fn chain_joins_all_sources() {
        let low = WrapError { msg: "низ", source: None };
        let mid = WrapError { msg: "середина", source: Some(Box::new(low)) };
        assert_eq!(chain(&mid), "середина: низ");
        let top = WrapError { msg: "верх", source: Some(Box::new(mid)) };
        assert_eq!(chain(&top), "верх: середина: низ");
        let solo = WrapError { msg: "просто текст", source: None };
        assert_eq!(chain(&solo), "просто текст");
    }
}
