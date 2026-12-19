//! Самообновление поверх `yamusic_core::update`. Windows ставит exe последнего релиза,
//! Linux и macOS — сборку пререлиза nightly ветки dev, если её коммит впереди запущенного:
//! AppImage (запуск из AppImage), бинарник (запуск голого бинарника вне /usr) или .app.
//! Файл скачивается целиком, сверяется по размеру и SHA-256 из ответа GitHub и подменяет
//! запущенный; новая версия стартует с `AFTER_UPDATE` и ждёт, пока закроется старая.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use yamusic_core::update::{get, AppInfo, Asset, Release};

/// Аргумент, с которым обновлённая версия ждёт, пока закроется старая.
pub const AFTER_UPDATE: &str = "--after-update";

/// Сведения о десктопном пакете для проверки релизов и загрузки обновлений.
pub const APP: AppInfo<'static> = AppInfo {
    name: env!("CARGO_PKG_NAME"),
    version: env!("CARGO_PKG_VERSION"),
    repository: env!("CARGO_PKG_REPOSITORY"),
};

/// Что подменять при обновлении и каким файлом релиза.
struct Target {
    /// Exe, AppImage, бинарник или папка .app.
    path: PathBuf,
    /// Имя файла в релизе.
    asset: String,
}

/// Куда ставить обновление. None — только вручную: пакет системы (/usr), чужая папка,
/// архитектура, для которой CI не собирает файл.
fn target() -> Option<&'static Target> {
    static T: OnceLock<Option<Target>> = OnceLock::new();
    T.get_or_init(|| {
        let t = find_target()?;
        writable(t.path.parent()?).then_some(t)
    })
    .as_ref()
}

#[cfg(windows)]
fn find_target() -> Option<Target> {
    Some(Target { path: std::env::current_exe().ok()?, asset: format!("{}.exe", APP.name) })
}

#[cfg(target_os = "linux")]
fn find_target() -> Option<Target> {
    // CI dev.yml собирает для Linux только x86_64.
    if std::env::consts::ARCH != "x86_64" {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    // Рантайм AppImage кладёт путь к образу в APPIMAGE, а смонтированную папку — в APPDIR:
    // подменять надо образ, а не бинарник из папки. Обе переменные наследуют и дочерние
    // процессы: голый бинарник, запущенный из терминала чужого AppImage, их тоже видит.
    // Поэтому образ — наш, только если сами мы лежим в его APPDIR.
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from).filter(|d| !d.as_os_str().is_empty());
    if appdir.is_some_and(|d| exe.starts_with(d)) {
        let img = std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())?;
        return Some(Target { path: img, asset: "yamusic-rs-x86_64.AppImage".into() });
    }
    // Пакет из репозитория обновляет пакетный менеджер.
    if exe.starts_with("/usr") || exe.starts_with("/opt") || exe.starts_with("/nix") || exe.starts_with("/snap") {
        return None;
    }
    Some(Target { path: exe, asset: "yamusic-rs-linux-x86_64".into() })
}

#[cfg(target_os = "macos")]
fn find_target() -> Option<Target> {
    // …/Имя.app/Contents/MacOS/yamusic-rs → …/Имя.app
    let exe = std::env::current_exe().ok()?;
    let app = exe.ancestors().nth(3)?.to_path_buf();
    // Только настоящий бандл: старый .app при обновлении уходит в .old и потом удаляется целиком.
    if app.extension().is_none_or(|e| e != "app") || !exe.parent()?.ends_with("Contents/MacOS") {
        return None;
    }
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
    Some(Target { path: app, asset: format!("yamusic-rs-macos-{arch}.zip") })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn find_target() -> Option<Target> {
    None
}

/// Можно ли писать в папку: пробный файл честнее битов прав (ACL, только-чтение ФС).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".{}-update-probe-{}", APP.name, std::process::id()));
    let ok = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Обновление ставится само (кнопка «Обновить»), а не только со страницы релиза.
pub fn install_supported() -> bool {
    target().is_some()
}

/// Есть ли новая версия: на Windows — последний релиз, на Linux и macOS — nightly.
pub fn check() -> Result<Option<Release>, String> {
    let file = target().map(|t| t.asset.as_str());
    if cfg!(windows) {
        yamusic_core::update::check(APP, file)
    } else {
        yamusic_core::update::check_nightly(APP, env!("BUILD_COMMIT"), file)
    }
}

/// Скачать файл релиза и сверить с размером и SHA-256 из ответа GitHub.
fn download(a: &Asset) -> Result<Vec<u8>, String> {
    // Сумма и размер считаются по исходному файлу: сжатие на лету для него ни к чему.
    let bytes = get(APP, &a.url)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(600))
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .map_err(|e| format!("загрузка: {}", yamusic_core::config::chain(&e)))?;
    if bytes.len() as u64 != a.size {
        return Err("файл скачался не целиком".into());
    }
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != a.sha256 {
        return Err("контрольная сумма не совпала".into());
    }
    Ok(bytes.to_vec())
}

/// Соседний путь в той же папке: `.имя.суффикс` (скрытый на Linux и macOS) или `имя.суффикс.exe`.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if cfg!(windows) {
        path.with_extension(format!("{suffix}.exe"))
    } else {
        path.with_file_name(format!(".{name}.{suffix}"))
    }
}

fn no_access(path: &Path, e: std::io::Error) -> String {
    format!("нет доступа к папке {}: {e}", path.parent().unwrap_or(path).display())
}

/// Скачать новую версию, проверить и подменить запущенную. Возвращает, что запускать.
pub fn install(r: &Release) -> Result<PathBuf, String> {
    let t = target().ok_or("обновление ставится только вручную")?;
    let a = r.file.as_ref().ok_or_else(|| format!("в релизе нет {}", t.asset))?;
    let bytes = download(a)?;
    replace(&t.path, &bytes)?;
    Ok(t.path.clone())
}

/// Windows: запущенный exe нельзя перезаписать, но можно переименовать в `.old.exe`.
#[cfg(windows)]
fn replace(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    let new = sibling(exe, "new");
    std::fs::write(&new, bytes).map_err(|e| no_access(exe, e))?;
    let old = sibling(exe, "old");
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(format!("не удалось заменить exe: {e}"));
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(format!("не удалось заменить exe: {e}"));
    }
    Ok(())
}

/// Linux: rename поверх запущенного файла атомарен, работающий процесс держит старый inode
/// (и смонтированный образ AppImage) до выхода.
#[cfg(target_os = "linux")]
fn replace(file: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let new = sibling(file, "new");
    std::fs::write(&new, bytes).map_err(|e| no_access(file, e))?;
    let done = std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).and_then(|_| std::fs::rename(&new, file));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&new);
        return Err(format!("не удалось заменить {}: {e}", file.display()));
    }
    Ok(())
}

/// macOS: zip распаковывает `ditto` (как его и упаковал CI: права, симлинки, подпись бандла),
/// старый .app уходит в `.Имя.app.old` (его уберёт `cleanup` при следующем запуске), новый
/// встаёт на его место под тем же именем.
#[cfg(target_os = "macos")]
fn replace(app: &Path, bytes: &[u8]) -> Result<(), String> {
    let zip = sibling(app, "update.zip");
    let dir = sibling(app, "update");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::write(&zip, bytes).map_err(|e| no_access(app, e))?;
    let res = (|| {
        let ok = std::process::Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(&zip)
            .arg(&dir)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return Err("не удалось распаковать архив".to_string());
        }
        let new = std::fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .ok_or("в архиве нет .app")?;
        let old = sibling(app, "old");
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(app, &old).map_err(|e| format!("не удалось заменить приложение: {e}"))?;
        if let Err(e) = std::fs::rename(&new, app) {
            let _ = std::fs::rename(&old, app);
            return Err(format!("не удалось заменить приложение: {e}"));
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&zip);
    let _ = std::fs::remove_dir_all(&dir);
    res
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn replace(_: &Path, _: &[u8]) -> Result<(), String> {
    Err("обновление ставится только вручную".into())
}

/// Запустить обновлённую версию. Она дождётся, пока этот процесс закроется.
pub fn relaunch(path: &Path) -> Result<(), String> {
    // `open -n` запускает второй экземпляр бандла, хотя этот ещё работает.
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("/usr/bin/open");
        c.arg("-n").arg(path).arg("--args");
        c
    } else {
        std::process::Command::new(path)
    };
    cmd.arg(AFTER_UPDATE).spawn().map(|_| ()).map_err(|e| format!("новая версия не запустилась: {e}"))
}

/// Убрать то, что осталось от прошлого обновления: старый exe (Windows), старый .app
/// (macOS), недокачанный файл.
pub fn cleanup() {
    let Some(t) = target() else { return };
    let leftovers: Vec<PathBuf> =
        ["old", "new", "update", "update.zip"].iter().map(|s| sibling(&t.path, s)).filter(|p| p.exists()).collect();
    if leftovers.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        // На Windows старый exe занят, пока не закроется прошлая версия.
        for _ in 0..10 {
            for p in &leftovers {
                let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
            }
            if leftovers.iter().all(|p| !p.exists()) {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        if cfg!(windows) {
            assert_eq!(sibling(Path::new(r"C:\a\yamusic-rs.exe"), "old"), Path::new(r"C:\a\yamusic-rs.old.exe"));
        } else {
            assert_eq!(sibling(Path::new("/a/Яндекс Музыка RS.app"), "old"), Path::new("/a/.Яндекс Музыка RS.app.old"));
            assert_eq!(sibling(Path::new("/home/u/.local/bin/yamusic-rs"), "new"), Path::new("/home/u/.local/bin/.yamusic-rs.new"));
        }
        assert_eq!(APP.name, "yamusic-rs");
    }
}
