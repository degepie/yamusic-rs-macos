//! macOS: окно через winit с родными кнопками окна, папки ~/Library, один экземпляр через
//! unix-сокет, диалоги выбора файлов через NSOpenPanel. Закрытие окна его прячет, как у «Музыки»: приложение
//! остаётся в Dock, клик по значку в Dock возвращает окно.

use slint::winit_030::WinitWindowAccessor;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

const APP_ID: &str = "yamusic-rs";
/// Метка LaunchAgent для автозапуска.
const AGENT_LABEL: &str = "io.github.yamusic-rs";

pub fn created(w: &slint::Window) -> bool {
    w.with_winit_window(|_| ()).is_some()
}

/// Значок в Dock берётся из .app, у окна на macOS своего значка нет.
pub fn prepare(w: &slint::Window) {
    native_titlebar(w);
    titlebar_double_click();
}

/// Двойной клик по прозрачной полосе заголовка. Контент лежит под заголовком
/// (FullSizeContentView), и AppKit такой клик не обрабатывает, хотя окно за полосу тащит.
/// Действие — как в «Настройках → Рабочий стол и Dock»: увеличить (по умолчанию), свернуть
/// или ничего. Кнопки «светофора» и полноэкранный режим не трогаем.
fn titlebar_double_click() {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSEventMask, NSWindowButton, NSWindowStyleMask};
    use std::ptr::NonNull;

    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if INSTALLED.replace(true) {
        return;
    }
    let handler = RcBlock::new(|ev: NonNull<NSEvent>| -> *mut NSEvent {
        let e = unsafe { ev.as_ref() };
        let Some(mtm) = MainThreadMarker::new() else { return ev.as_ptr() };
        if e.clickCount() != 2 {
            return ev.as_ptr();
        }
        let Some(win) = e.window(mtm) else { return ev.as_ptr() };
        let mask = win.styleMask();
        if !mask.contains(NSWindowStyleMask::FullSizeContentView) || mask.contains(NSWindowStyleMask::FullScreen) {
            return ev.as_ptr();
        }
        // Координаты окна: начало внизу слева. Полоса заголовка — всё выше contentLayoutRect.
        let at = e.locationInWindow();
        let top = win.contentLayoutRect();
        if at.y < top.origin.y + top.size.height {
            return ev.as_ptr();
        }
        if let Some(b) = win.standardWindowButton(NSWindowButton::ZoomButton) {
            let r = b.convertRect_toView(b.bounds(), None);
            if at.x <= r.origin.x + r.size.width {
                return ev.as_ptr();
            }
        }
        // Глобальный домен входит в standardUserDefaults, значение всегда свежее.
        let key = objc2_foundation::NSString::from_str("AppleActionOnDoubleClick");
        let action = objc2_foundation::NSUserDefaults::standardUserDefaults().stringForKey(&key).map(|v| v.to_string());
        match action.as_deref().unwrap_or_default() {
            "None" => {}
            "Minimize" => win.miniaturize(None),
            _ => win.zoom(None),
        }
        std::ptr::null_mut()
    });
    // Монитор живёт, пока живёт приложение.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::LeftMouseDown, &handler) };
    std::mem::forget(monitor);
}

/// Вид AppKit, в который рисует окно Slint; `None`, пока окна winit нет.
fn with_view<R>(w: &slint::Window, f: impl FnOnce(&objc2_app_kit::NSView) -> R) -> Option<R> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    w.with_winit_window(|ww| {
        let RawWindowHandle::AppKit(h) = ww.window_handle().ok()?.as_raw() else { return None };
        Some(f(unsafe { h.ns_view.cast().as_ref() }))
    })
    .flatten()
}

/// Родная рамка: прозрачный заголовок, контент под ним, «светофор» поверх. winit при каждом
/// включении рамки собирает маску стиля заново, поэтому вызывать и после set_decorations(true).
pub fn native_titlebar(w: &slint::Window) {
    use objc2_app_kit::{NSWindowStyleMask, NSWindowTitleVisibility};
    with_view(w, |view| {
        let Some(win) = view.window() else { return };
        let mask = win.styleMask();
        if !mask.contains(NSWindowStyleMask::Titled) {
            return;
        }
        // Смена маски сохраняет размер содержимого, и окно, созданное сразу развёрнутым, теряло
        // высоту заголовка. Обычному окну рамку не возвращаем: его размер — это размер содержимого.
        let zoomed = win.isZoomed().then(|| win.frame());
        win.setStyleMask(mask | NSWindowStyleMask::FullSizeContentView);
        if let Some(frame) = zoomed {
            win.setFrame_display(frame, false);
        }
        win.setTitlebarAppearsTransparent(true);
        win.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    });
}

/// Плавное изменение размера окна. Слой Metal (его вставляет wgpu поверх слоя окна) по
/// умолчанию растягивает старый кадр под новую рамку, пока не придёт новый: содержимое
/// тянется и дёргается. Кадр закрепляем у левого верхнего угла. Вывод кадра в одной
/// транзакции с рамкой (presentsWithTransaction) не годится: при двух буферах кадр ждал
/// свободный буфер секунду, и окно меняло размер рывком. Вызывать с первым кадром.
pub fn smooth_resize(w: &slint::Window) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSString};
    let Some(metal) = AnyClass::get(c"CAMetalLayer") else { return };
    with_view(w, |view| {
        unsafe {
            let layer: *mut AnyObject = msg_send![view, layer];
            if layer.is_null() {
                return;
            }
            let subs: *mut NSArray<AnyObject> = msg_send![layer, sublayers];
            let mut layers: Vec<*mut AnyObject> = vec![layer];
            if let Some(subs) = subs.as_ref() {
                layers.extend(subs.iter().map(|l| objc2::rc::Retained::as_ptr(&l) as *mut AnyObject));
            }
            let gravity = NSString::from_str("topLeft");
            let mut found = 0;
            for l in layers {
                let is_metal: bool = msg_send![l, isKindOfClass: metal];
                if is_metal {
                    let _: () = msg_send![l, setContentsGravity: &*gravity];
                    found += 1;
                }
            }
            if found == 0 {
                yamusic_core::config::log("плавный ресайз: слой Metal не найден");
            }
        }
    });
}

/// Мини-плеер как плавающая панель macOS: скруглённые углы слоя отрисовки, прозрачный фон
/// окна за углами и тень по скруглению. `false` возвращает обычное прямоугольное окно.
pub fn mini_corners(w: &slint::Window, on: bool) {
    use objc2::msg_send;
    use objc2_app_kit::NSColor;
    with_view(w, |view| {
        let Some(win) = view.window() else { return };
        view.setWantsLayer(true);
        let radius: f64 = if on { 12.0 } else { 0.0 };
        unsafe {
            let layer: *mut objc2::runtime::AnyObject = msg_send![view, layer];
            if !layer.is_null() {
                let _: () = msg_send![layer, setCornerRadius: radius];
                let _: () = msg_send![layer, setMasksToBounds: on];
            }
        }
        win.setOpaque(!on);
        if on {
            win.setBackgroundColor(Some(&NSColor::clearColor()));
        } else {
            win.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
        }
        win.setHasShadow(true);
        win.invalidateShadow();
    });
}

thread_local! {
    /// Размытая подложка мини-плеера, пока он открыт.
    static MINI_BLUR: std::cell::RefCell<Option<objc2::rc::Retained<objc2_app_kit::NSVisualEffectView>>> =
        const { std::cell::RefCell::new(None) };
}

/// Размытый фон мини-плеера, как у «Пункта управления»: NSVisualEffectView под слоем
/// отрисовки окна (рядом с ним в рамке окна, а не внутри: подвиды рисуются поверх слоя).
pub fn mini_blur(w: &slint::Window, on: bool) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindowOrderingMode,
    };
    if let Some(old) = MINI_BLUR.take() {
        old.removeFromSuperview();
    }
    if !on {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    with_view(w, |view| {
        let Some(frame_view) = (unsafe { view.superview() }) else { return };
        let blur = NSVisualEffectView::initWithFrame(mtm.alloc(), view.frame());
        blur.setMaterial(NSVisualEffectMaterial::HUDWindow);
        blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        blur.setState(NSVisualEffectState::Active);
        blur.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        blur.setWantsLayer(true);
        unsafe {
            use objc2::msg_send;
            let layer: *mut objc2::runtime::AnyObject = msg_send![&*blur, layer];
            if !layer.is_null() {
                let _: () = msg_send![layer, setCornerRadius: 12.0f64];
                let _: () = msg_send![layer, setMasksToBounds: true];
            }
        }
        frame_view.addSubview_positioned_relativeTo(&blur, NSWindowOrderingMode::Below, Some(view));
        MINI_BLUR.set(Some(blur));
    });
}

pub fn minimize(w: &slint::Window) {
    w.set_minimized(false);
    w.set_minimized(true);
}

pub fn raise(w: &slint::Window) {
    w.with_winit_window(|w| {
        w.set_visible(true);
        w.set_minimized(false);
        w.focus_window();
    });
}

/// Спрятать окно (закрытие). Настоящий `hide()` Slint: с `SLINT_DESTROY_WINDOW_ON_HIDE` он гасит
/// рендерер и удаляет окно winit, и CAMetalLayer с кэшами Skia (~30 МБ) возвращаются системе.
/// Цикл событий живёт дальше (`run_event_loop_until_quit`), показ создаёт окно заново (`reveal`).
pub fn hide(w: &slint::Window) {
    let _ = w.hide();
}

/// Включить удаление окна при `hide()`: Slint читает переменную в момент скрытия.
/// Вызывать в начале `main`, пока нет других потоков.
pub fn destroy_window_on_hide() {
    std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
}

type UrlHandler = Box<dyn Fn(String)>;

thread_local! {
    static REOPEN: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static TERMINATE: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static OPEN_URL: std::cell::RefCell<Option<UrlHandler>> = const { std::cell::RefCell::new(None) };
}

/// Добавить методы классу делегата приложения и переставить делегат, чтобы AppKit заново узнал,
/// что он умеет. У делегата winit этих методов нет. Главный поток после создания делегата
/// (до `run_event_loop_until_quit` он уже есть). Возвращает делегата — цель для Apple Events.
fn add_delegate_methods(methods: &[(objc2::runtime::Sel, objc2::runtime::Imp, &std::ffi::CStr)]) -> Option<*mut objc2::runtime::AnyObject> {
    use objc2::runtime::AnyObject;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    let delegate = app.delegate()?;
    let obj: &AnyObject = (*delegate).as_ref();
    let cls = obj.class() as *const _ as *mut objc2::runtime::AnyClass;
    for (sel, imp, types) in methods {
        unsafe { objc2::ffi::class_addMethod(cls, *sel, *imp, types.as_ptr()) };
    }
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
    Some(obj as *const AnyObject as *mut AnyObject)
}

/// Выход через AppKit: ⌘Q и «Завершить» из меню, «Завершить» в Dock, выход из системы. Так
/// процесс кончается в terminate: и до кода после цикла событий не доходит, поэтому `f`
/// (сохранить окно и настройки) зовём из applicationShouldTerminate: и сразу разрешаем выход.
pub fn on_terminate(f: impl Fn() + 'static) {
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::sel;

    unsafe extern "C-unwind" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        TERMINATE.with(|t| {
            if let Some(f) = t.borrow().as_ref() {
                f();
            }
        });
        1 // NSTerminateNow
    }

    TERMINATE.with(|t| *t.borrow_mut() = Some(Box::new(f)));
    let imp: Imp = unsafe {
        std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize, Imp>(should_terminate)
    };
    add_delegate_methods(&[(sel!(applicationShouldTerminate:), imp, c"Q@:@")]);
}

/// Клик по значку в Dock, когда окно спрятано (applicationShouldHandleReopen:hasVisibleWindows:).
/// Вызывать из главного потока после старта цикла.
pub fn on_reopen(f: impl Fn() + 'static) {
    use objc2::runtime::{AnyObject, Bool, Imp, Sel};
    use objc2::sel;

    unsafe extern "C-unwind" fn reopen(_: *mut AnyObject, _: Sel, _: *mut AnyObject, _: Bool) -> Bool {
        REOPEN.with(|r| {
            if let Some(f) = r.borrow().as_ref() {
                f();
            }
        });
        Bool::YES
    }

    REOPEN.with(|r| *r.borrow_mut() = Some(Box::new(f)));
    // BOOL на arm64 — bool ('B'), на x86_64 — signed char ('c').
    let types: &std::ffi::CStr = if cfg!(target_arch = "aarch64") { c"B@:@B" } else { c"c@:@c" };
    let imp: Imp = unsafe {
        std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool, Imp>(reopen)
    };
    add_delegate_methods(&[(sel!(applicationShouldHandleReopen:hasVisibleWindows:), imp, types)]);
}

/// Ссылка `yandexmusic://…` от системы (`open`, браузер, чат), на главном потоке.
///
/// Холодный старт: LaunchServices шлёт событие kAEGetURL сразу после запуска, а AppKit
/// разбирает очередь в начале `run`, раньше applicationDidFinishLaunching. Поэтому обработчик
/// ставим заранее — до цикла событий, когда делегат уже есть, — и берём два пути: свой
/// обработчик Apple Events (его AppKit при запуске не затирает) и `application:openURLs:` на
/// случай, если встроенный разбор перехватит событие. Один обработчик на событие — вдвое ссылка
/// не придёт. Приложением по умолчанию для схемы себя не назначаем: там может стоять официальное.
pub fn on_open_url(f: impl Fn(String) + 'static) {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Imp, Sel};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{NSArray, NSString, NSURL};

    fn deliver(url: String) {
        OPEN_URL.with(|f| {
            if let Some(f) = f.borrow().as_ref() {
                f(url);
            }
        });
    }

    unsafe extern "C-unwind" fn open_urls(_: *mut AnyObject, _: Sel, _: *mut AnyObject, urls: *mut AnyObject) {
        let Some(urls) = (unsafe { (urls as *const NSArray<NSURL>).as_ref() }) else { return };
        for url in urls.iter() {
            if let Some(s) = url.absoluteString() {
                deliver(s.to_string());
            }
        }
    }

    unsafe extern "C-unwind" fn url_event(_: *mut AnyObject, _: Sel, event: *mut AnyObject, _: *mut AnyObject) {
        // keyDirectObject — '----'.
        let Some(event) = (unsafe { event.as_ref() }) else { return };
        let desc: Option<Retained<AnyObject>> = unsafe { msg_send![event, paramDescriptorForKeyword: 0x2D2D2D2Du32] };
        let s: Option<Retained<NSString>> = desc.and_then(|d| unsafe { msg_send![&*d, stringValue] });
        if let Some(s) = s {
            deliver(s.to_string());
        }
    }

    OPEN_URL.with(|o| *o.borrow_mut() = Some(Box::new(f)));
    let open_urls: Imp = unsafe { std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject), Imp>(open_urls) };
    let url_event: Imp = unsafe { std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject), Imp>(url_event) };
    let handle = sel!(handleURLEvent:withReplyEvent:);
    let Some(delegate) = add_delegate_methods(&[(sel!(application:openURLs:), open_urls, c"v@:@@"), (handle, url_event, c"v@:@@")]) else { return };
    // kInternetEventClass и kAEGetURL — оба 'GURL'.
    let manager: Retained<AnyObject> = unsafe { msg_send![class!(NSAppleEventManager), sharedAppleEventManager] };
    let _: () = unsafe { msg_send![&*manager, setEventHandler: delegate, andSelector: handle, forEventClass: 0x4755524Cu32, andEventID: 0x4755524Cu32] };
}

pub fn scale(w: &slint::Window) -> f32 {
    w.with_winit_window(|w| w.scale_factor() as f32).unwrap_or(1.0)
}

pub fn wheel_px(_horizontal: bool) -> Option<f32> {
    None
}

pub fn work_area(w: &slint::Window) -> (i32, i32, i32, i32) {
    w.with_winit_window(|w| {
        let m = w.current_monitor()?;
        let (p, s) = (m.position(), m.size());
        Some((p.x, p.y, p.x + s.width as i32, p.y + s.height as i32))
    })
    .flatten()
    .unwrap_or_else(|| {
        let s = w.size();
        (0, 0, s.width as i32, s.height as i32)
    })
}

/// Системная панель выбора файлов. Модальна и крутит цикл событий сама, так что окно
/// приложения перерисовывается, пока она открыта. Вне главного потока — пустой результат.
fn open_panel(title: &str, types: &[&str], dir: bool, multiple: bool, start: &str) -> Vec<String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let panel = NSOpenPanel::openPanel(mtm);
    let title = NSString::from_str(title);
    panel.setMessage(Some(&title));
    panel.setTitle(Some(&title));
    panel.setCanChooseFiles(!dir);
    panel.setCanChooseDirectories(dir);
    panel.setCanCreateDirectories(dir);
    panel.setAllowsMultipleSelection(multiple);
    if !types.is_empty() {
        // Принимает и UTI. Замена `allowedContentTypes` требует UTType, то есть отдельного
        // крейта objc2-uniform-type-identifiers ради трёх строк.
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(
            &types.iter().map(|t| NSString::from_str(t)).collect::<Vec<_>>(),
        )));
    }
    if std::path::Path::new(start).is_dir() {
        panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(start))));
    }
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel.URLs().iter().filter_map(|u| u.path()).map(|p| p.to_string()).collect()
}

pub fn pick_image(_: &slint::Window, title: &str) -> Option<String> {
    open_panel(title, &["public.jpeg", "public.png"], false, false, "").into_iter().next()
}

pub fn pick_audio(_: &slint::Window, title: &str) -> Vec<String> {
    open_panel(title, &["public.audio"], false, true, "")
}

pub fn pick_folder(_: &slint::Window, title: &str, start: &str) -> Option<String> {
    open_panel(title, &[], true, false, start).into_iter().next().map(|p| {
        let t = p.trim_end_matches('/');
        if t.is_empty() { p } else { t.to_string() }
    })
}

pub fn open_url(url: &str) {
    if let Ok(mut child) = Command::new("open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Показать файл в Finder.
pub fn reveal_file(path: &str) {
    if let Ok(mut child) = Command::new("open").args(["-R", path]).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Экран окна — 13 дюймов и меньше (MacBook Air: 13,3″ и 13,6″). Обычное окно там и так почти во весь
/// экран, поэтому оно открывается развёрнутым. Размер физический: в точках он зависит от
/// выбранного масштаба (тот же 13,3″ бывает 1440 и 1680 в ширину).
pub fn small_screen(w: &slint::Window) -> bool {
    use objc2::{msg_send, runtime::AnyObject, MainThreadMarker};
    use objc2_app_kit::NSScreen;
    use objc2_core_foundation::CGSize;
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayScreenSize(display: u32) -> CGSize;
    }
    let own = with_view(w, |view| view.window()?.screen()).flatten();
    let Some(screen) = own.or_else(|| NSScreen::mainScreen(MainThreadMarker::new()?)) else { return false };
    let mm = unsafe {
        let info: *mut AnyObject = msg_send![&*screen, deviceDescription];
        let key = objc2_foundation::NSString::from_str("NSScreenNumber");
        let number: *mut AnyObject = msg_send![info, objectForKey: &*key];
        if number.is_null() {
            return false;
        }
        let id: u32 = msg_send![number, unsignedIntValue];
        CGDisplayScreenSize(id)
    };
    // Монитор без данных о размере отдаёт нули.
    let inches = mm.width.hypot(mm.height) / 25.4;
    inches > 0.0 && inches < 13.8
}

/// Фокус клавиатуры на другом мониторе, чем окно: `mainScreen` — экран активного окна любого
/// приложения. Скрытое окно экрана не имеет.
pub fn focus_on_other_screen(w: &slint::Window) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;
    let Some(active) = MainThreadMarker::new().and_then(NSScreen::mainScreen) else { return false };
    with_view(w, |view| view.window()?.screen()).flatten().is_some_and(|own| own.frame() != active.frame())
}

pub fn trim_memory() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

/// Вернуть системе свободную память кучи. Живое не трогает и рабочий набор не сбрасывает,
/// поэтому годится и для обычного режима: после запуска и обложек glibc держит десятки
/// мегабайт уже освобождённого (на Linux — 74 МБ из 91).
pub fn compact_heap() {
    trim_memory();
}

pub fn release_memory() {
    trim_memory();
}

/// `AppleInterfaceStyle` есть только в тёмной теме.
pub fn system_light_theme() -> bool {
    let out = Command::new("defaults").args(["read", "-g", "AppleInterfaceStyle"]).stderr(Stdio::null()).output();
    !matches!(out, Ok(o) if String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("dark"))
}

/// Языки из настроек системы (`AppleLanguages`), затем LANG и т. п., если заданы.
pub fn preferred_languages() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(o) = Command::new("defaults").args(["read", "-g", "AppleLanguages"]).stderr(Stdio::null()).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        out.extend(
            text.lines()
                .map(|l| l.trim().trim_end_matches(',').trim_matches('"').replace('-', "_"))
                .filter(|l| !l.is_empty() && l != "(" && l != ")"),
        );
    }
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty());
    if let Some(v) = locale.filter(|v| v != "C" && v != "POSIX") {
        out.push(v);
    }
    out
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

pub fn config_base() -> PathBuf {
    home().join("Library").join("Application Support")
}

pub fn cache_base() -> PathBuf {
    home().join("Library").join("Caches")
}

pub fn music_dir() -> PathBuf {
    home().join("Music")
}

pub fn hostname() -> Option<String> {
    let out = Command::new("scutil").args(["--get", "ComputerName"]).stderr(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|n| !n.is_empty())
}

/// Имя для списка колонок: на macOS это то же имя компьютера.
pub fn device_name() -> Option<String> {
    hostname()
}

thread_local! {
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

fn with_clipboard(f: impl FnOnce(&mut arboard::Clipboard)) {
    CLIPBOARD.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = arboard::Clipboard::new().ok();
        }
        if let Some(c) = c.as_mut() {
            f(c);
        }
    });
}

pub fn copy_text(text: &str) {
    with_clipboard(|c| {
        let _ = c.set_text(text);
    });
}

pub fn copy_image(width: u32, height: u32, rgba: &[u8]) {
    with_clipboard(|c| {
        let image = arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba.into() };
        let _ = c.set_image(image);
    });
}

fn agent_file() -> PathBuf {
    home().join("Library").join("LaunchAgents").join(format!("{AGENT_LABEL}.plist"))
}

pub fn autostart_enabled() -> bool {
    agent_file().exists()
}

/// Исполняемый файл для автозапуска: внутри .app — сам .app, чтобы macOS открыла его как приложение.
fn launch_target() -> Option<(String, bool)> {
    let exe = std::env::current_exe().ok()?;
    let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    Some(match bundle {
        Some(app) => (app.to_string_lossy().into_owned(), true),
        None => (exe.to_string_lossy().into_owned(), false),
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn set_autostart(on: bool) -> bool {
    let file = agent_file();
    if !on {
        return std::fs::remove_file(&file).is_ok() || !file.exists();
    }
    let Some((target, is_app)) = launch_target() else { return false };
    let args = if is_app {
        format!("<string>/usr/bin/open</string><string>{}</string>", xml_escape(&target))
    } else {
        format!("<string>{}</string>", xml_escape(&target))
    };
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{AGENT_LABEL}</string>\n\
         <key>ProgramArguments</key><array>{args}</array>\n\
         <key>RunAtLoad</key><true/>\n\
         </dict></plist>\n"
    );
    file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&file, plist).is_ok()
}

pub fn refresh_autostart() {
    if autostart_enabled() {
        set_autostart(true);
    }
}

fn socket_path() -> PathBuf {
    std::env::temp_dir().join(format!("{APP_ID}-{}.sock", std::env::var("USER").unwrap_or_default()))
}

static LISTENER: Mutex<Option<UnixListener>> = Mutex::new(None);

pub fn claim_instance() -> bool {
    let path = socket_path();
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(&path).is_ok() {
                return false;
            }
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(_) => return true,
            }
        }
        Err(_) => return true,
    };
    *LISTENER.lock().unwrap() = Some(listener);
    true
}

pub fn wake_existing(link: Option<&str>) {
    super::wake::send(&socket_path(), link);
}

/// Звать `f` из фонового потока, когда второй запуск просит показать окно (`None`) или открыть ссылку.
pub fn on_wake(f: impl Fn(Option<String>) + Send + 'static) {
    if let Some(listener) = LISTENER.lock().unwrap().take() {
        super::wake::serve(listener, f);
    }
}

pub fn cleanup() {
    let _ = std::fs::remove_file(socket_path());
}
