//! Мини-плеер на KDE Wayland: «поверх всех окон», место плашки и центр при развороте.
//!
//! На Wayland winit пропускает и `always-on-top`, и `set_position`: протокол не даёт
//! приложению ни уровня окна, ни его координат. KWin умеет и то и другое из своих
//! скриптов, а грузить их можно через D-Bus (`org.kde.kwin.Scripting`). Здесь собирается
//! скрипт из `kwin.js` и отдаётся KWin в отдельном потоке, чтобы интерфейс не ждал шину.
//! Не KDE, не Wayland или нет сессионной шины — ничего не делаем, как и раньше.
//!
//! Куда плашку перетащили, скрипт сообщает обратно вызовом `MiniMoved` на наш объект
//! D-Bus; это место (в координатах KWin) живёт до выхода из приложения.

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use yamusic_core::config::log;
use zbus::blocking::{connection, Connection};

const SCRIPT: &str = include_str!("kwin.js");
const PATH: &str = "/io/github/yamusic_rs/KWin";

#[derive(Clone, Copy)]
pub enum Mode {
    /// Плашка: поверх всех окон, в угол или на прежнее место.
    Mini,
    /// Обычное окно: без «поверх всех», по центру монитора. У развёрнутого — логический
    /// размер до разворота: с ним KWin поставит окно в центр, когда его восстановят.
    Normal { maximized: Option<(f32, f32)> },
}

enum Job {
    Place(Mode),
    /// Выход: убрать скрипт и ответить, когда KWin его выгрузил.
    Unload(Sender<()>),
}

/// Последнее место плашки, которое сообщил KWin.
static MINI_AT: Mutex<Option<(f64, f64)>> = Mutex::new(None);
static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

struct Places;

#[zbus::interface(name = "io.github.yamusic_rs.KWin")]
impl Places {
    /// Плашку отпустили после перетаскивания: «x,y» левого верхнего угла рамки.
    fn mini_moved(&self, at: &str) {
        let mut it = at.split(',').map(|v| v.trim().parse::<f64>());
        // Число уходит в текст скрипта: inf и NaN там не числа JS.
        if let (Some(Ok(x)), Some(Ok(y))) = (it.next(), it.next()) {
            if x.is_finite() && y.is_finite() {
                *MINI_AT.lock().unwrap() = Some((x, y));
            }
        }
    }
}

/// Окно на Wayland. Под X11 (и XWayland) хватает обычных средств winit.
pub fn wayland(w: &slint::Window) -> bool {
    w.with_winit_window(|ww| matches!(ww.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_)))).unwrap_or(false)
}

/// Попросить KWin поставить окно для режима `mode`. Только для окна на Wayland.
/// Без XDG_RUNTIME_DIR файл скрипта пришлось бы класть в общий /tmp — тогда не делаем ничего.
pub fn place(w: &slint::Window, mode: Mode) {
    if wayland(w) && runtime_dir().is_some() {
        send(Job::Place(mode));
    }
}

/// Убрать скрипт мини-плеера из KWin при выходе. Ждёт поток не дольше секунды.
pub fn cleanup() {
    let Some(tx) = WORKER.get() else { return };
    let (done, wait) = mpsc::channel();
    if tx.lock().unwrap().send(Job::Unload(done)).is_ok() {
        let _ = wait.recv_timeout(std::time::Duration::from_secs(1));
    }
}

fn send(job: Job) {
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let started = std::thread::Builder::new().name("kwin".into()).spawn(move || {
            let conn = match connection::Builder::session().and_then(|b| b.serve_at(PATH, Places)).and_then(|b| b.build()) {
                Ok(c) => c,
                Err(e) => {
                    log(format!("KWin: нет сессионной шины: {e}"));
                    return;
                }
            };
            let mut warned = false;
            // Имя загруженного скрипта. Каждый раз новое: сразу после unloadScript KWin
            // ещё считает скрипт с тем же именем загруженным и вместо нового отдаёт старый.
            // Время запуска в имени — на случай, если прошлый процесс с тем же PID упал
            // и оставил свой скрипт в KWin.
            let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
            let mut loaded: Option<String> = None;
            for (n, job) in rx.into_iter().enumerate() {
                if let Some(old) = loaded.take() {
                    unload(&conn, &old);
                }
                let mode = match job {
                    Job::Place(mode) => mode,
                    Job::Unload(done) => {
                        let _ = done.send(());
                        continue;
                    }
                };
                // Не KDE (GNOME, Sway…) — KWin на шине нет, и файл скрипта писать незачем.
                if !kwin_running(&conn) {
                    continue;
                }
                let name = format!("yamusic-rs-{}-{since}-{n}", std::process::id());
                match run(&conn, mode, &name) {
                    Ok(()) => loaded = Some(name),
                    Err(e) if !warned => {
                        log(format!("KWin: скрипт мини-плеера не загрузился: {e}"));
                        warned = true;
                    }
                    Err(_) => {}
                }
            }
        });
        if let Err(e) = started {
            log(format!("KWin: поток не запустился: {e}"));
        }
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send(job);
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute())
}

fn kwin_running(conn: &Connection) -> bool {
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &("org.kde.KWin",))
        .and_then(|m| m.body().deserialize::<bool>())
        .unwrap_or(false)
}

/// Файл скрипта. KWin читает его в фоне уже после `run`, поэтому файл живёт, пока скрипт загружен.
fn script_file(name: &str) -> PathBuf {
    runtime_dir().unwrap_or_else(std::env::temp_dir).join(format!("{name}.js"))
}

fn unload(conn: &Connection, name: &str) {
    let _ = conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(name,));
    let _ = std::fs::remove_file(script_file(name));
}

fn run(conn: &Connection, mode: Mode, script: &str) -> zbus::Result<()> {
    let (name, saved, restore) = match mode {
        Mode::Mini => ("mini", *MINI_AT.lock().unwrap(), None),
        Mode::Normal { maximized } => ("normal", None, maximized),
    };
    let saved = saved.map_or_else(|| "null".to_string(), |(x, y)| format!("{{ x: {x}, y: {y} }}"));
    let restore = restore.map_or_else(|| "null".to_string(), |(w, h)| format!("{{ width: {}, height: {} }}", w.round(), h.round()));
    let bus = conn.unique_name().map(|n| n.to_string()).unwrap_or_default();
    let js = SCRIPT
        .replace("__PID__", &std::process::id().to_string())
        .replace("__MODE__", name)
        .replace("__SAVED__", &saved)
        .replace("__RESTORE__", &restore)
        .replace("__BUS__", &bus);
    let file = script_file(script);
    std::fs::write(&file, js).map_err(|e| zbus::Error::Failure(format!("{}: {e}", file.display())))?;
    let reply = conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(file.to_string_lossy().as_ref(), script));
    let id = reply.and_then(|m| m.body().deserialize::<i32>());
    // Не Script{id}.run: номер KWin берёт по числу скриптов, и выгруженный, но ещё не удалённый
    // скрипт держит тот же путь D-Bus — run ушёл бы ему. start() запускает все незапущенные.
    let ran = match id {
        Ok(id) if id >= 0 => conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "start", &()).map(drop),
        Ok(id) => Err(zbus::Error::Failure(format!("loadScript вернул {id}"))),
        Err(e) => Err(e),
    };
    if ran.is_err() {
        let _ = std::fs::remove_file(&file);
    }
    ran
}
