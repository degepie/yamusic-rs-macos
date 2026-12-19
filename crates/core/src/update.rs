//! Проверка обновлений через релизы GitHub, общая для десктопа и Android.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Как часто спрашивать GitHub. У оригинала UPDATE_POLL_INTERVAL_MS — те же 30 минут.
pub const POLL: Duration = Duration::from_secs(30 * 60);

/// До какого времени (секунды Unix) GitHub просил больше не спрашивать (#128).
static RETRY_AT: AtomicU64 = AtomicU64::new(0);

/// Проверка включена в настройках («Проверять обновления»).
pub static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Сведения о приложении для запросов к GitHub Releases.
#[derive(Clone, Copy)]
pub struct AppInfo<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub repository: &'a str,
}

/// Файл релиза для самообновления: адрес, размер и SHA-256 из ответа GitHub.
#[derive(Clone, Debug)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// Страница релиза на GitHub (или ссылка на APK для Android).
    pub page: String,
    /// «Что изменилось»: страница тега или сравнение запущенного коммита с новым.
    pub changes: String,
    /// Файл для самообновления (exe, AppImage, бинарник, zip с .app). Нет — обновить можно только руками.
    pub file: Option<Asset>,
}

/// GET на общем клиенте процесса с обязательным для GitHub API заголовком User-Agent.
pub fn get(app: AppInfo<'_>, url: &str) -> reqwest::blocking::RequestBuilder {
    crate::net::http().get(url).header(reqwest::header::USER_AGENT, format!("{}/{}", app.name, app.version)).timeout(Duration::from_secs(30))
}

/// «v1.2.3» / «1.2.3» → (1, 2, 3). Пре-релизы (`/releases/latest` их и так не отдаёт) не нужны.
fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.trim().trim_start_matches('v').split(['.', '-']).map(|p| p.parse::<u32>());
    Some((it.next()?.ok()?, it.next()?.ok()?, it.next().unwrap_or(Ok(0)).ok()?))
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Отказ из-за лимита запросов: когда спросить снова. Как велит документация GitHub
/// («Exceeding the rate limit»): через `Retry-After` секунд, а при `X-RateLimit-Remaining: 0` —
/// в `X-RateLimit-Reset`, и не раньше чем через минуту. None — отказ по другой причине.
fn retry_at(headers: &reqwest::header::HeaderMap, now: u64) -> Option<u64> {
    let num = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    let at = match num("retry-after") {
        Some(secs) => now.saturating_add(secs),
        None if num("x-ratelimit-remaining") == Some(0) => num("x-ratelimit-reset")?,
        None => return None,
    };
    Some(at.max(now + 60))
}

/// «GitHub ограничил запросы до 15:12» — по местному времени.
fn limited(at: u64) -> String {
    let time = chrono::DateTime::from_timestamp(at as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default();
    format!("GitHub ограничил запросы до {time}")
}

/// Когда проверять снова: через полчаса, а после отказа по лимиту — не раньше, чем разрешил GitHub.
pub fn next_check() -> Duration {
    POLL.max(Duration::from_secs(RETRY_AT.load(Ordering::Relaxed).saturating_sub(unix_now())))
}

fn api(app: AppInfo<'_>) -> String {
    app.repository.replace("https://github.com/", "https://api.github.com/repos/")
}

/// JSON ответа GitHub API. None — 404 (нет релиза, коммита или тега).
fn fetch(app: AppInfo<'_>, url: &str) -> Result<Option<serde_json::Value>, String> {
    // Пока лимит не сброшен, GitHub всё равно ответит 403: запрос не тратим.
    let at = RETRY_AT.load(Ordering::Relaxed);
    if at > unix_now() {
        return Err(limited(at));
    }
    let resp = get(app, url).send().map_err(|e| crate::config::chain(&e))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        if let Some(at) = retry_at(resp.headers(), unix_now()) {
            RETRY_AT.store(at, Ordering::Relaxed);
            return Err(format!("{} (HTTP {})", limited(at), resp.status().as_u16()));
        }
        return Err(format!("GitHub: HTTP {}", resp.status()));
    }
    resp.json().map(Some).map_err(|e| e.to_string())
}

/// Файл релиза с таким именем. Без суммы SHA-256 (`digest`) не годится: скачанное не с чем сверить.
fn asset(release: &serde_json::Value, name: &str) -> Option<Asset> {
    let a = release.get("assets")?.as_array()?.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name))?;
    Some(Asset {
        url: a.get("browser_download_url")?.as_str()?.to_string(),
        size: a.get("size")?.as_u64()?,
        sha256: a.get("digest")?.as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase(),
    })
}

/// Страница релиза из ответа: браузер системы откроет её, только если это https.
fn page(app: AppInfo<'_>, release: &serde_json::Value) -> String {
    release
        .get("html_url")
        .and_then(|u| u.as_str())
        .and_then(crate::api::client::browser_url)
        .unwrap_or_else(|| app.repository.to_string())
}

/// Последний релиз, если он новее запущенной версии. `file` — имя файла для самообновления.
pub fn check(app: AppInfo<'_>, file: Option<&str>) -> Result<Option<Release>, String> {
    let Some(v) = fetch(app, &format!("{}/releases/latest", api(app)))? else {
        // Релизов ещё нет.
        return Ok(None);
    };
    let tag = v.get("tag_name").and_then(|t| t.as_str()).ok_or("в релизе нет версии")?;
    let (Some(latest), Some(current)) = (parse_version(tag), parse_version(app.version)) else {
        return Err(format!("непонятная версия {tag}"));
    };
    if latest <= current {
        return Ok(None);
    }
    let apk_asset = format!("{}-arm64-v8a.apk", app.name);
    let apk = v
        .get("assets")
        .and_then(|a| a.as_array())
        .filter(|_| cfg!(target_os = "android"))
        .and_then(|assets| assets.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(apk_asset.as_str())))
        .and_then(|a| a.get("browser_download_url")?.as_str())
        .and_then(crate::api::client::browser_url);
    let version = tag.trim_start_matches('v').to_string();
    Ok(Some(Release {
        changes: format!("{}/releases/tag/v{version}", app.repository),
        version,
        page: apk.unwrap_or_else(|| page(app, &v)),
        file: file.and_then(|name| asset(&v, name)),
    }))
}

/// Тег пререлиза со сборкой головы ветки dev: CI пересоздаёт его на каждый push (dev.yml).
pub const NIGHTLY: &str = "nightly";

/// Полный SHA коммита: 40 шестнадцатеричных знаков.
fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Сборка nightly, если она новее запущенной: её коммит впереди коммита сборки `commit`
/// (сравнение GitHub, статус `ahead`). Коммит, которого нет на GitHub (местная сборка
/// с непушнутыми правками), и сборка новее nightly обновления не ждут. Сборка без коммита
/// (без git, из архива исходников, с незакоммиченными правками) — тоже: сравнивать не с чем.
pub fn check_nightly(app: AppInfo<'_>, commit: &str, file: Option<&str>) -> Result<Option<Release>, String> {
    if !is_sha(commit) {
        return Ok(None);
    }
    let Some(v) = fetch(app, &format!("{}/releases/tags/{NIGHTLY}", api(app)))? else {
        return Ok(None);
    };
    let target = v.get("target_commitish").and_then(|t| t.as_str()).filter(|t| is_sha(t)).ok_or("у nightly нет коммита")?;
    if target.eq_ignore_ascii_case(commit) {
        return Ok(None);
    }
    let Some(cmp) = fetch(app, &format!("{}/compare/{commit}...{target}", api(app)))? else {
        return Ok(None);
    };
    if cmp.get("status").and_then(|s| s.as_str()) != Some("ahead") {
        return Ok(None);
    }
    Ok(Some(Release {
        version: format!("dev {}", &target[..7]),
        page: page(app, &v),
        changes: format!("{}/compare/{}...{}", app.repository, &commit[..7], &target[..7]),
        file: file.and_then(|name| asset(&v, name)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.10"), Some((1, 10, 0)));
        assert!(parse_version("v0.10.0") > parse_version("0.9.9"));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn assets() {
        let v = serde_json::json!({"assets": [
            {"name": "a.zip", "browser_download_url": "https://x/a.zip", "size": 5, "digest": "sha256:ABCD"},
            {"name": "b.zip", "browser_download_url": "https://x/b.zip", "size": 7},
        ]});
        let a = asset(&v, "a.zip").unwrap();
        assert_eq!((a.url.as_str(), a.size, a.sha256.as_str()), ("https://x/a.zip", 5, "abcd"));
        // Без digest сверять не с чем.
        assert!(asset(&v, "b.zip").is_none());
        assert!(asset(&v, "c.zip").is_none());
    }

    #[test]
    fn shas() {
        assert!(is_sha("8728bec1d0e0f9a3b2c4d5e6f708192a3b4c5d6e"));
        assert!(!is_sha("8728bec"));
        assert!(!is_sha("dev"));
        assert!(!is_sha(""));
    }

    #[test]
    fn rate_limit() {
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut h = reqwest::header::HeaderMap::new();
            for (name, value) in pairs {
                h.insert(*name, value.parse().unwrap());
            }
            h
        };
        assert_eq!(retry_at(&headers(&[("retry-after", "120")]), 1000), Some(1120));
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4600")]), 1000), Some(4600));
        // Сброс по часам GitHub уже прошёл — всё равно ждём минуту.
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "900")]), 1000), Some(1060));
        // 403 не из-за лимита.
        assert_eq!(retry_at(&headers(&[("x-ratelimit-remaining", "41"), ("x-ratelimit-reset", "4600")]), 1000), None);
        assert_eq!(retry_at(&headers(&[]), 1000), None);
    }
}
