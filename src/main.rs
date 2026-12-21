//! Яндекс Музыка RS — неофициальный клиент Яндекс Музыки. Точка входа: один экземпляр
//! на пользователя, выбор рендерера, запуск окна.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod gui;
mod i18n;
mod platform;
mod sprites;
mod vibe;
mod yandex_id;

/// С `panic = "abort"` и без консоли паника закрывает приложение без следа. Пишем в log.txt
/// поток, сообщение и место: стек в сборке со `strip` — одни адреса.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        yamusic_core::config::log(format!("паника в потоке «{}»: {}", thread.name().unwrap_or("без имени"), info.to_string().replace('\n', " ")));
        default(info);
    }));
}

fn main() -> Result<(), slint::PlatformError> {
    platform::init_config();
    log_panics();
    #[cfg(target_os = "macos")]
    if platform::update::watch() {
        return Ok(());
    }
    platform::init_process();
    // После обновления старая версия ещё закрывается: ждём её до 15 секунд.
    let after_update = std::env::args().any(|a| a == platform::update::AFTER_UPDATE);
    let mut claimed = platform::sys::claim_instance();
    for _ in 0..60 {
        if claimed || !after_update {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        claimed = platform::sys::claim_instance();
    }
    if !claimed {
        // Второй запуск просто показывает уже открытое окно.
        // Ссылка (yandexmusic://…) из аргументов уходит работающему экземпляру.
        let link = std::env::args().skip(1).find(|a| yamusic_core::api::landing::link_target(a).is_some());
        platform::sys::wake_existing(link.as_deref());
        return Ok(());
    }
    // Режим работы («Плавный» или «Лёгкий») меняет только анимации и кэши и переключается
    // на лету (gui::apply_mode); рендерер — только при запуске.
    // SLINT_BACKEND задан (стенд проверки: headless-skia без экрана, фича ui-test) — бэкенд
    // выбирает сам Slint.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name(renderer()).select()?;
        // По app_id (Wayland) и WM_CLASS (X11) окружение находит .desktop и значок.
        #[cfg(target_os = "linux")]
        slint::set_xdg_app_id("yamusic-rs")?;
    }
    // На macOS прежняя версия нужна для отката, её убирает `update::started`.
    #[cfg(not(target_os = "macos"))]
    platform::update::cleanup();
    platform::sys::refresh_autostart();
    // Без трея на Linux спрятанное окно было бы не вернуть.
    let start_hidden = cfg!(windows) && std::env::args().any(|a| a == "--tray");
    gui::run(start_hidden)
}

/// Запуск рисует на видеокарте: метка `gpu-start` снимается после первого кадра (gui::run).
pub(crate) static GPU_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Прошлый запуск с видеокартой не нарисовал ни кадра: gui::run выключит настройку.
pub(crate) static GPU_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Рендерер Skia. «skia» — видеокарта (Linux — Vulkan, macOS — Metal, замер в
/// plan/optimization-queue.md): полный кадр 1440p — доля миллисекунды процессора против ~14 мс,
/// но драйвер добавляет 15–20 МБ. Вендоренный рендерер сам перебирает поверхности
/// (Vulkan/Metal → OpenGL → программная), так что без драйвера окно всё равно откроется.
/// Падение самого драйвера ловит метка `gpu-start`: осталась от прошлого запуска — этот без
/// видеокарты. `YAMUSIC_RENDERER` — ручная подмена (skia-software, skia-opengl, skia).
fn renderer() -> String {
    use std::sync::atomic::Ordering;
    if let Ok(r) = std::env::var("YAMUSIC_RENDERER") {
        return r;
    }
    if !cfg!(any(target_os = "linux", target_os = "macos")) || !yamusic_core::config::Config::gpu_render_saved() {
        return "skia-software".into();
    }
    let dir = yamusic_core::config::dir();
    let mark = dir.join("gpu-start");
    if mark.exists() {
        let _ = std::fs::remove_file(&mark);
        GPU_FAILED.store(true, Ordering::Relaxed);
        yamusic_core::config::log("прошлый запуск с видеокартой не нарисовал ни кадра — отрисовка на видеокарте выключена");
        return "skia-software".into();
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&mark, b"");
    GPU_STARTED.store(true, Ordering::Relaxed);
    "skia".into()
}
