//! Самообновление поверх `yamusic_core::update`. Windows ставит exe последнего релиза,
//! Linux — сборку пререлиза nightly ветки dev, если её коммит впереди запущенного:
//! AppImage (запуск из AppImage) или бинарник (запуск голого бинарника вне /usr).
//! macOS ставит .app из dmg того же nightly: образ монтируется, .app копируется ditto рядом
//! с запущенным, проверяется идентификатор, бандл подписывается целиком и проходит
//! `codesign --verify`. Связка ключей доверяет токену по подписи (designated requirement), а CI
//! подписывает ad-hoc, поэтому если запущенная сборка подписана сертификатом (местная, Apple
//! Development), новый .app подписывается тем же сертификатом из связки ключей мака, и пароль
//! заново не спросят; иначе — ad-hoc, и связка ключей один раз спросит. Если новая версия упала,
//! не подтвердив запуск (`started`), сторож из прежней (`watch`) возвращает прежнюю и открывает её.
//! Файл скачивается целиком, сверяется по размеру и SHA-256 из ответа GitHub и подменяет
//! запущенный; новая версия стартует с `AFTER_UPDATE` и ждёт, пока закроется старая.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use yamusic_core::update::{get, AppInfo, Asset, Release};

/// Аргумент, с которым обновлённая версия ждёт, пока закроется старая.
pub const AFTER_UPDATE: &str = "--after-update";
/// Аргумент прежней версии, которую сторож вернул вместо не запустившейся.
#[cfg(target_os = "macos")]
pub const ROLLED_BACK: &str = "--update-rolled-back";
/// Сторож обновления: дальше путь к .app и PID версии, которая обновляла.
#[cfg(target_os = "macos")]
const WATCH: &str = "--update-watch";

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
    let app = bundle_of(&std::env::current_exe().ok()?)?;
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
    Some(Target { path: app, asset: format!("yamusic-rs-macos-{arch}.dmg") })
}

/// …/Имя.app/Contents/MacOS/bin → …/Имя.app. Только настоящий бандл на обычном месте: из образа
/// (/Volumes) и из карантина App Translocation подменять нечего, старый .app при обновлении
/// уходит в `.old` и потом удаляется целиком.
#[cfg(target_os = "macos")]
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let app = exe.ancestors().nth(3)?;
    if app.extension().is_none_or(|e| e != "app") || !exe.parent()?.ends_with("Contents/MacOS") {
        return None;
    }
    if exe.starts_with("/Volumes") || exe.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return None;
    }
    Some(app.to_path_buf())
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
    // Windows ставит релиз с версией в теге, его файлы не пересоздаются.
    let a = if cfg!(windows) { r.file.clone() } else { latest_asset(r.file.as_ref(), check) };
    let a = a.ok_or_else(|| format!("в релизе нет {}", t.asset))?;
    let bytes = download(&a)?;
    replace(&t.path, &bytes)?;
    Ok(t.path.clone())
}

/// nightly пересоздаётся под теми же адресами, и запомненные проверкой размер и SHA-256 к новому
/// файлу не подходят: перед загрузкой спрашиваем заново. Не вышло — берём запомненные.
fn latest_asset(known: Option<&Asset>, check: impl FnOnce() -> Result<Option<Release>, String>) -> Option<Asset> {
    check().ok().flatten().and_then(|r| r.file).or_else(|| known.cloned())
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
    // При нехватке места остаётся записанная часть: убираем, она занимает последнее.
    std::fs::write(&new, bytes).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        no_access(file, e)
    })?;
    let done = std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).and_then(|_| std::fs::rename(&new, file));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&new);
        return Err(format!("не удалось заменить {}: {e}", file.display()));
    }
    Ok(())
}

/// macOS: dmg монтируется только на чтение, .app копируется `ditto` (права, симлинки, подпись),
/// проверяется, при нужде переподписывается, и старый .app уходит в `.Имя.app.old` (его уберёт
/// `cleanup` при следующем запуске), новый встаёт на его место под тем же именем.
#[cfg(target_os = "macos")]
fn replace(app: &Path, bytes: &[u8]) -> Result<(), String> {
    let (dmg, mnt, new) = (sibling(app, "update.dmg"), sibling(app, "mnt"), sibling(app, "new"));
    let _ = std::fs::remove_dir_all(&new);
    // Запущенную сборку разбираем до подмены: после неё подписи прежней уже не увидеть.
    let identity = signing_identity(app);
    std::fs::write(&dmg, bytes).map_err(|e| {
        let _ = std::fs::remove_file(&dmg);
        no_access(app, e)
    })?;
    let res = extract(&dmg, &mnt, &new).and_then(|_| prepare(&new, identity.as_deref())).and_then(|_| swap(app, &new, &sibling(app, "old")));
    let _ = std::fs::remove_file(&dmg);
    if res.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    }
    res
}

/// Запустить программу и забрать вывод; ошибка — с её stderr.
#[cfg(target_os = "macos")]
fn run<I, S>(prog: &str, args: I) -> Result<std::process::Output, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let out = std::process::Command::new(prog).args(args).output().map_err(|e| format!("{prog}: {e}"))?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(format!("{prog}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Отмонтировать образ (принудительно) и убрать точку монтирования.
#[cfg(target_os = "macos")]
fn detach(mnt: &Path) {
    let _ = std::process::Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(mnt).output();
    let _ = std::fs::remove_dir(mnt);
}

/// Смонтировать dmg и скопировать из него единственный .app в `new`. Образ отмонтируется в любом случае.
#[cfg(target_os = "macos")]
fn extract(dmg: &Path, mnt: &Path, new: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    std::fs::create_dir_all(mnt).map_err(|e| no_access(mnt, e))?;
    let res = (|| {
        run("/usr/bin/hdiutil", [OsStr::new("attach"), "-nobrowse".as_ref(), "-readonly".as_ref(), "-noautoopen".as_ref(), "-mountpoint".as_ref(), mnt.as_os_str(), dmg.as_os_str()])
            .map_err(|e| format!("не удалось открыть образ: {e}"))?;
        let apps: Vec<PathBuf> = std::fs::read_dir(mnt)
            .map_err(|e| format!("образ не читается: {e}"))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .collect();
        let [src] = apps.as_slice() else {
            return Err(format!("в образе должно быть одно приложение, найдено {}", apps.len()));
        };
        run("/usr/bin/ditto", [src.as_os_str(), new.as_os_str()]).map_err(|e| format!("не удалось скопировать приложение: {e}"))?;
        Ok(())
    })();
    detach(mnt);
    res
}

/// Идентификатор бандла и подпись скопированного .app, затем переподпись и проверка.
#[cfg(target_os = "macos")]
fn prepare(new: &Path, identity: Option<&str>) -> Result<(), String> {
    use std::ffi::OsStr;
    const ID: &str = "io.github.yamusic-rs";
    let plist = new.join("Contents/Info.plist");
    let id = run("/usr/libexec/PlistBuddy", [OsStr::new("-c"), "Print :CFBundleIdentifier".as_ref(), plist.as_os_str()])
        .map_err(|e| format!("в новом приложении нет Info.plist: {e}"))?;
    if String::from_utf8_lossy(&id.stdout).trim() != ID {
        return Err("в образе не наше приложение: другой идентификатор".into());
    }
    if !executable(new).is_file() {
        return Err("в новом приложении нет исполняемого файла".into());
    }
    // Подпись компоновщика из CI покрывает только исполняемый файл, бандл не запечатан, и
    // `codesign --verify` его не пропускает. Поэтому подписываем весь бандл: сертификатом
    // запущенной сборки или, если его нет, ad-hoc («-»).
    run("/usr/bin/codesign", [OsStr::new("--force"), "--sign".as_ref(), identity.unwrap_or("-").as_ref(), "--identifier".as_ref(), ID.as_ref(), "--timestamp=none".as_ref(), new.as_os_str()])
        .map_err(|e| format!("не удалось подписать новое приложение: {e}"))?;
    run("/usr/bin/codesign", [OsStr::new("--verify"), "--strict".as_ref(), new.as_os_str()]).map_err(|e| format!("подпись нового приложения не сошлась: {e}"))?;
    Ok(())
}

/// Приложение уходит в `aside`, `new` встаёт на его место; при сбое всё возвращается.
#[cfg(target_os = "macos")]
fn swap(app: &Path, new: &Path, aside: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(aside);
    std::fs::rename(app, aside).map_err(|e| format!("не удалось заменить приложение: {e}"))?;
    if let Err(e) = std::fs::rename(new, app) {
        let _ = std::fs::rename(aside, app);
        return Err(format!("не удалось заменить приложение: {e}"));
    }
    Ok(())
}

/// Сертификат запущенного .app (SHA-1 в связке ключей этого мака). None — ad-hoc или без подписи:
/// новый подписывается ad-hoc. Подписана, а сертификата здесь нет — тоже ad-hoc, связка ключей
/// один раз спросит пароль, об этом строка в журнале.
#[cfg(target_os = "macos")]
fn signing_identity(app: &Path) -> Option<String> {
    // codesign пишет сведения в stderr и без подписи завершается с ошибкой: код не смотрим.
    let out = std::process::Command::new("/usr/bin/codesign").args(["-dvv"]).arg(app).output().ok()?;
    let name = leaf_authority(&String::from_utf8_lossy(&out.stderr))?.to_string();
    let found = run("/usr/bin/security", ["find-identity", "-v", "-p", "codesigning"]).ok();
    let hash = found.as_ref().and_then(|o| identity_hash(&String::from_utf8_lossy(&o.stdout), &name).map(str::to_string));
    if hash.is_none() {
        yamusic_core::config::log(format!("Обновление: сертификата «{name}» нет в связке ключей, подпись будет ad-hoc, связка ключей один раз спросит пароль"));
    }
    hash
}

/// Первая строка `Authority=` вывода `codesign -dvv` — сертификат самого приложения (дальше цепочка выше).
#[cfg(target_os = "macos")]
fn leaf_authority(codesign_stderr: &str) -> Option<&str> {
    codesign_stderr.lines().find_map(|l| l.strip_prefix("Authority=")).map(str::trim).filter(|n| !n.is_empty())
}

/// SHA-1 сертификата с этим именем из вывода `security find-identity -v -p codesigning`
/// (строки вида `  1) <40 hex> "Имя"`).
#[cfg(target_os = "macos")]
fn identity_hash<'a>(find_identity_out: &'a str, name: &str) -> Option<&'a str> {
    find_identity_out.lines().find_map(|l| {
        let (head, rest) = l.split_once('"')?;
        let (quoted, _) = rest.rsplit_once('"')?;
        let hash = head.split_whitespace().last()?;
        (quoted == name && hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
    })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn replace(_: &Path, _: &[u8]) -> Result<(), String> {
    Err("обновление ставится только вручную".into())
}

/// Запустить обновлённую версию. Она дождётся, пока этот процесс закроется.
#[cfg(not(target_os = "macos"))]
pub fn relaunch(path: &Path) -> Result<(), String> {
    std::process::Command::new(path).arg(AFTER_UPDATE).spawn().map(|_| ()).map_err(|e| format!("новая версия не запустилась: {e}"))
}

/// То же для .app, но сначала — сторож из прежней версии. Без него обновление всё равно
/// запускается, просто вернуть прежнюю будет некому.
#[cfg(target_os = "macos")]
pub fn relaunch(app: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    HANDED_OVER.store(true, Ordering::Relaxed);
    let watcher = std::fs::write(pending(), b"").and_then(|_| {
        std::process::Command::new(executable(&sibling(app, "old")))
            .arg(WATCH)
            .arg(app)
            .arg(std::process::id().to_string())
            // Своя группа: launchd завершает группу приложения вместе с ним.
            .process_group(0)
            .spawn()
    });
    if let Err(e) = watcher {
        yamusic_core::config::log(format!("обновление: сторож не запустился, отката не будет: {e}"));
    }
    open(app, AFTER_UPDATE).inspect_err(|_| {
        HANDED_OVER.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_file(pending());
    })
}

/// `open -n` запускает второй экземпляр бандла, хотя этот ещё работает.
#[cfg(target_os = "macos")]
fn open(app: &Path, arg: &str) -> Result<(), String> {
    std::process::Command::new("/usr/bin/open").arg("-n").arg(app).args(["--args", arg]).spawn().map(|_| ()).map_err(|e| format!("новая версия не запустилась: {e}"))
}

#[cfg(target_os = "macos")]
fn executable(app: &Path) -> PathBuf {
    app.join("Contents/MacOS").join(APP.name)
}

/// Метка «новая версия ещё не подтвердила, что работает»: ставит `relaunch`, снимает `started`.
#[cfg(target_os = "macos")]
fn pending() -> PathBuf {
    yamusic_core::config::dir().join("update-pending")
}

/// Эта копия уже передала запуск новой версии (`relaunch`) и закрывается.
#[cfg(target_os = "macos")]
static HANDED_OVER: AtomicBool = AtomicBool::new(false);

/// Приложение работает (или закрыто пользователем, а не упало): прежняя версия больше не нужна.
#[cfg(target_os = "macos")]
pub fn started() {
    if confirm(&pending(), HANDED_OVER.load(Ordering::Relaxed)) {
        cleanup();
    }
}

/// Снять метку запуска; `false` — трогать нечего. Передавшая запуск копия при выходе
/// ничего не подтверждает: метка и `.old` нужны сторожу, чтобы вернуть прежнюю версию.
#[cfg(any(test, target_os = "macos"))]
fn confirm(pending: &Path, handed_over: bool) -> bool {
    if !handed_over {
        let _ = std::fs::remove_file(pending);
    }
    !handed_over
}

/// Этот процесс — сторож обновления: дождаться, чем кончится запуск новой версии, и вернуть
/// прежнюю, если та упала. `false` — обычный запуск.
#[cfg(target_os = "macos")]
pub fn watch() -> bool {
    let mut args = std::env::args_os().skip_while(|a| a != WATCH).skip(1);
    let (Some(app), Some(pid)) = (args.next().map(PathBuf::from), args.next().and_then(|p| p.to_str()?.parse::<u32>().ok())) else {
        return false;
    };
    // Прежняя версия так и не закрылась — новая отдала ей место и вышла, это не падение.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::os::unix::process::parent_id() == pid {
        if std::time::Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if !crashed(|| pending().exists(), || running(&app), Duration::from_secs(20), Duration::from_secs(1)) {
        return true;
    }
    let res = swap(&app, &sibling(&app, "old"), &sibling(&app, "new")).and_then(|_| {
        let _ = std::fs::remove_file(pending());
        // Метку видеокарты оставила упавшая версия, прежняя тут ни при чём.
        let _ = std::fs::remove_file(yamusic_core::config::dir().join("gpu-start"));
        open(&app, ROLLED_BACK)
    });
    yamusic_core::config::log(match res {
        Ok(()) => "обновление: новая версия упала при запуске, возвращена прежняя".to_string(),
        Err(e) => format!("обновление: новая версия упала при запуске, вернуть прежнюю не вышло: {e}"),
    });
    true
}

/// Упала ли новая версия: процесса нет, а метка на месте. Пока процесс жив, ждём сколько угодно:
/// до первого кадра его может держать вопрос связки ключей. `grace` — сколько ждать появления.
#[cfg(target_os = "macos")]
fn crashed(pending: impl Fn() -> bool, running: impl Fn() -> bool, grace: Duration, step: Duration) -> bool {
    let start = std::time::Instant::now();
    let mut seen = false;
    while pending() {
        let up = running();
        seen |= up;
        if !up && (seen || start.elapsed() >= grace) {
            // Метку могли снять между проверками: вышла сама.
            return pending();
        }
        std::thread::sleep(step);
    }
    false
}

/// Запущен ли исполняемый файл этого .app. По самому файлу, а не по имени: прежняя версия и
/// сторож работают из `.old`.
#[cfg(target_os = "macos")]
fn running(app: &Path) -> bool {
    run("/usr/sbin/lsof", [std::ffi::OsStr::new("-t"), "--".as_ref(), executable(app).as_os_str()]).is_ok_and(|o| !o.stdout.is_empty())
}

/// Что остаётся от обновления рядом с запущенным: старая версия, недокачанное, образ.
#[cfg(target_os = "macos")]
const LEFTOVERS: &[&str] = &["old", "new", "update.dmg", "mnt"];
#[cfg(not(target_os = "macos"))]
const LEFTOVERS: &[&str] = &["old", "new"];

/// Убрать одно: папку (.app, точка монтирования) или файл.
fn remove_leftover(p: &Path) {
    if !p.is_dir() {
        let _ = std::fs::remove_file(p);
        return;
    }
    #[cfg(target_os = "macos")]
    if p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".mnt")) {
        // Образ мог остаться смонтированным: непустую точку сперва отмонтировать, remove_dir пустую.
        if std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()) {
            detach(p);
        }
        let _ = std::fs::remove_dir(p);
        return;
    }
    let _ = std::fs::remove_dir_all(p);
}

/// Убрать то, что осталось от прошлого обновления: старый exe (Windows) или .app (macOS), недокачанное.
pub fn cleanup() {
    let Some(t) = target() else { return };
    let leftovers: Vec<PathBuf> = LEFTOVERS.iter().map(|s| sibling(&t.path, s)).filter(|p| p.exists()).collect();
    if leftovers.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        // На Windows старый exe занят, пока не закроется прошлая версия.
        for _ in 0..10 {
            for p in &leftovers {
                remove_leftover(p);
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
            assert_eq!(sibling(Path::new("/a/yamusic-rs-x86_64.AppImage"), "new"), Path::new("/a/.yamusic-rs-x86_64.AppImage.new"));
            assert_eq!(sibling(Path::new("/home/u/.local/bin/yamusic-rs"), "new"), Path::new("/home/u/.local/bin/.yamusic-rs.new"));
        }
        assert_eq!(APP.name, "yamusic-rs");
    }

    #[test]
    fn republished_nightly_replaces_the_remembered_file() {
        let asset = |sha: &str| Asset { url: "https://x/a".into(), size: 1, sha256: sha.into() };
        let release = |file| Release { version: String::new(), page: String::new(), changes: String::new(), file };
        let known = asset("aa");
        let got = |answer| latest_asset(Some(&known), || answer).map(|a| a.sha256);
        assert_eq!(got(Ok(Some(release(Some(asset("bb")))))).as_deref(), Some("bb"));
        // Ошибка или лимит GitHub, релиза нет, в релизе нет файла — остаётся запомненный.
        for answer in [Err("403".to_string()), Ok(None), Ok(Some(release(None)))] {
            assert_eq!(got(answer).as_deref(), Some("aa"));
        }
    }

    #[test]
    fn handed_over_copy_keeps_the_pending_mark() {
        let mark = std::env::temp_dir().join(format!("yamusic-rs-pending-{}", std::process::id()));
        std::fs::write(&mark, b"").unwrap();
        assert!(!confirm(&mark, true) && mark.exists());
        assert!(confirm(&mark, false) && !mark.exists());
    }

    /// Нехватку места изображает /dev/full за ссылкой на месте недокачанного.
    #[cfg(target_os = "linux")]
    #[test]
    fn full_disk_leaves_no_partial_file() {
        let dir = std::env::temp_dir().join(format!("yamusic-rs-full-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app");
        std::fs::write(&file, "old").unwrap();
        let new = sibling(&file, "new");
        std::os::unix::fs::symlink("/dev/full", &new).unwrap();
        assert!(replace(&file, b"new").is_err());
        assert!(new.symlink_metadata().is_err(), "остаток не убран");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundle() {
        let ok = |p: &str| bundle_of(Path::new(p));
        assert_eq!(ok("/Applications/Яндекс Музыка RS.app/Contents/MacOS/yamusic-rs"), Some(PathBuf::from("/Applications/Яндекс Музыка RS.app")));
        assert_eq!(ok("/Users/u/Apps/X.app/Contents/MacOS/yamusic-rs"), Some(PathBuf::from("/Users/u/Apps/X.app")));
        // Образ, карантин, голый бинарник, не тот каталог.
        assert_eq!(ok("/Volumes/Яндекс Музыка RS/Яндекс Музыка RS.app/Contents/MacOS/yamusic-rs"), None);
        assert_eq!(ok("/private/var/folders/ab/T/AppTranslocation/1234/d/X.app/Contents/MacOS/yamusic-rs"), None);
        assert_eq!(ok("/Users/u/target/debug/yamusic-rs"), None);
        assert_eq!(ok("/Applications/X.app/Contents/Frameworks/yamusic-rs"), None);
        assert_eq!(ok("/Applications/X/Contents/MacOS/yamusic-rs"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn signing_parse() {
        let dv = "Executable=/Applications/X.app/Contents/MacOS/yamusic-rs\nIdentifier=io.github.yamusic-rs\nAuthority=Apple Development: Test User (ABCDE12345)\nAuthority=Apple Worldwide Developer Relations Certification Authority\nAuthority=Apple Root CA\nTeamIdentifier=ABCDE12345\n";
        assert_eq!(leaf_authority(dv), Some("Apple Development: Test User (ABCDE12345)"));
        assert_eq!(leaf_authority("Identifier=io.github.yamusic-rs\nSignature=adhoc\nTeamIdentifier=not set\n"), None);
        assert_eq!(leaf_authority(""), None);
        let ids = "  1) 0123456789ABCDEF0123456789ABCDEF01234567 \"Apple Development: Other User (ZZZZZ99999)\"\n  2) A1B2C3D4E5F60718293A4B5C6D7E8F9012345678 \"Apple Development: Test User (ABCDE12345)\"\n     2 valid identities found\n";
        assert_eq!(identity_hash(ids, "Apple Development: Test User (ABCDE12345)"), Some("A1B2C3D4E5F60718293A4B5C6D7E8F9012345678"));
        assert_eq!(identity_hash(ids, "Apple Development: Nobody (AAAAA00000)"), None);
        assert_eq!(identity_hash("     0 valid identities found\n", "x"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn crash_verdict() {
        use std::cell::Cell;
        let ms = Duration::from_millis;
        // Метку сняли, пока процесс жив; процесс исчез с меткой; так и не появился; вышел сам, сняв метку.
        let steps = |pending: &'static [bool], running: &'static [bool]| {
            let (p, r) = (Cell::new(0), Cell::new(0));
            let next = |c: &Cell<usize>, of: &[bool]| {
                let i = c.replace(c.get() + 1);
                of[i.min(of.len() - 1)]
            };
            crashed(|| next(&p, pending), || next(&r, running), ms(20), ms(1))
        };
        assert!(!steps(&[true, true, false], &[true]));
        assert!(steps(&[true], &[false, true, true, false]));
        assert!(steps(&[true], &[false]));
        assert!(!steps(&[true, true, false], &[true, false]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn swap_and_back() {
        let root = std::env::temp_dir().join(format!("yamusic-rs-swap-{}", std::process::id()));
        let app = root.join("X.app");
        let (old, new) = (sibling(&app, "old"), sibling(&app, "new"));
        for (dir, text) in [(&app, "1"), (&new, "2")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("v"), text).unwrap();
        }
        let version = |p: &Path| std::fs::read_to_string(p.join("v")).unwrap();
        swap(&app, &new, &old).unwrap();
        assert_eq!((version(&app).as_str(), version(&old).as_str()), ("2", "1"));
        swap(&app, &old, &new).unwrap();
        assert_eq!((version(&app).as_str(), version(&new).as_str(), old.exists()), ("1", "2", false));
        // Ставить нечего — приложение остаётся на месте.
        assert!(swap(&app, &old, &new).is_err());
        assert_eq!(version(&app), "1");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn running_by_file() {
        let me = std::env::current_exe().unwrap();
        assert!(run("/usr/sbin/lsof", [std::ffi::OsStr::new("-t"), "--".as_ref(), me.as_os_str()]).is_ok_and(|o| !o.stdout.is_empty()));
        assert!(!running(Path::new("/nonexistent/X.app")));
    }

    /// Живая проверка на настоящем nightly: `YAMUSIC_LIVE_UPDATE=1 cargo test live_macos_update -- --ignored`.
    /// Нужен `check_nightly` с настоящим старым коммитом (иначе GitHub не сравнит): берётся
    /// YAMUSIC_LIVE_COMMIT или корневой коммит репозитория. Сеть, hdiutil, codesign.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn live_macos_update() {
        if std::env::var("YAMUSIC_LIVE_UPDATE").as_deref() != Ok("1") {
            return;
        }
        let commit = std::env::var("YAMUSIC_LIVE_COMMIT").unwrap_or_else(|_| {
            let out = std::process::Command::new("git").args(["rev-list", "--max-parents=0", "HEAD"]).output().expect("git");
            String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or_default().to_string()
        });
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
        let asset = format!("yamusic-rs-macos-{arch}.dmg");
        let release = yamusic_core::update::check_nightly(APP, &commit, Some(&asset)).expect("check_nightly").expect("nightly не новее коммита");
        let bytes = download(release.file.as_ref().expect("в nightly нет dmg с суммой")).expect("download");

        let root = &std::env::temp_dir().join("yamusic-rs-update-live");
        let _ = std::fs::remove_dir_all(root);
        let app = root.join("Яндекс Музыка RS.app");
        // YAMUSIC_LIVE_SIGNED_APP — копия местной сборки с сертификатом: проверить и переподпись.
        let signed = std::env::var_os("YAMUSIC_LIVE_SIGNED_APP");
        if let Some(src) = &signed {
            std::fs::create_dir_all(root).unwrap();
            run("/usr/bin/ditto", [src.as_os_str(), app.as_os_str()]).expect("ditto");
        } else {
            std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            std::fs::write(app.join("Contents/Info.plist"), "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>dummy.old</string></dict></plist>").unwrap();
            std::fs::write(app.join("Contents/MacOS/yamusic-rs"), "#!/bin/sh\n").unwrap();
        }
        let requirement = |p: &Path| run("/usr/bin/codesign", ["-d", "-r-", &p.to_string_lossy()]).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let before = requirement(&app);

        replace(&app, &bytes).expect("replace");
        if signed.is_some() {
            // Связка ключей узнаёт приложение по designated requirement: он должен остаться прежним.
            assert_eq!(requirement(&app).expect("подпись новой"), before.expect("подпись старой"));
        }

        let id = run("/usr/libexec/PlistBuddy", ["-c", "Print :CFBundleIdentifier", &app.join("Contents/Info.plist").to_string_lossy()]).unwrap();
        assert_eq!(String::from_utf8_lossy(&id.stdout).trim(), "io.github.yamusic-rs");
        run("/usr/bin/codesign", ["--verify", "--strict", &app.to_string_lossy()]).expect("codesign --verify");
        assert!(sibling(&app, "old").is_dir(), "старой версии (.old) нет");
        assert!(!sibling(&app, "mnt").exists() && !sibling(&app, "update.dmg").exists() && !sibling(&app, "new").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
