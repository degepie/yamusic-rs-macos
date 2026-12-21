//! macOS: окно с видеоклипом. Картинку и кнопки (пауза, перемотка, громкость, полный экран, картинка
//! в картинке) рисует родной AVPlayerView. AVKit и AVFoundation загружаются при первом клипе, а не
//! линкуются: плеер, который клипы не смотрит, не платит за них ни памятью, ни временем запуска.
//!
//! Окно одно: новый клип заменяет прежний. Закрытие окна останавливает видео и отпускает плеер и вид
//! целиком; пустая оболочка окна остаётся и переиспользуется в следующий раз.

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{class, msg_send, sel, MainThreadMarker};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSRect, NSString, NSURL};
use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
}

/// Как идёт загрузка видео в плеере.
#[derive(Debug, PartialEq)]
pub enum Load {
    Loading,
    Ready,
    Failed(String),
}

struct Open {
    /// AVPlayerView; плеер лежит внутри него.
    view: Retained<AnyObject>,
    on_close: Box<dyn Fn()>,
}

#[derive(Default)]
struct State {
    window: Option<Retained<NSWindow>>,
    open: Option<Open>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// AVFoundation и AVKit подгружаются один раз; false — системы без AVKit.
fn frameworks() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    *LOADED.get_or_init(|| {
        [c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation", c"/System/Library/Frameworks/AVKit.framework/AVKit"]
            .iter()
            .all(|path| !unsafe { dlopen(path.as_ptr(), 1) }.is_null())
    })
}

fn class_named(name: &std::ffi::CStr) -> Result<&'static AnyClass, String> {
    AnyClass::get(name).ok_or_else(|| "видеоплеер недоступен".to_string())
}

/// Показать клип из `url` в окне. `on_close` вызывается, когда окно закрыли; заменённый клип его не вызывает.
/// Только из главного потока.
pub fn show(url: &str, title: &str, on_close: impl Fn() + 'static) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("видео открывается только из главного потока")?;
    if !frameworks() {
        return Err("видеоплеер недоступен".into());
    }
    let (player_cls, view_cls) = (class_named(c"AVPlayer")?, class_named(c"AVPlayerView")?);
    let url = NSURL::URLWithString(&NSString::from_str(url)).ok_or("ссылка на видео не подошла")?;
    let player: Retained<AnyObject> = unsafe { msg_send![player_cls, playerWithURL: &*url] };

    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let window = match &state.window {
            Some(w) => w.clone(),
            None => {
                let w = make_window(mtm);
                state.window = Some(w.clone());
                w
            }
        };
        window.setTitle(&NSString::from_str(title));
        // Тот же вид с новым плеером: старый останавливается и освобождается.
        let view = match state.open.take() {
            Some(open) => {
                stop(&open.view);
                open.view
            }
            None => {
                let frame = window.contentLayoutRect();
                let alloc: Allocated<AnyObject> = unsafe { msg_send![view_cls, alloc] };
                let view: Retained<AnyObject> = unsafe { msg_send![alloc, initWithFrame: frame] };
                unsafe {
                    // controlsStyle: 1 — inline, родная панель внизу.
                    let _: () = msg_send![&*view, setControlsStyle: 1isize];
                    let _: () = msg_send![&*view, setShowsFullScreenToggleButton: true];
                    // Иначе вид сам пишет в «Сейчас играет» и забирает медиаклавиши: ими управляет nowplaying.rs.
                    let _: () = msg_send![&*view, setUpdatesNowPlayingInfoCenter: false];
                    // Width|Height sizable: вид тянется за окном.
                    let _: () = msg_send![&*view, setAutoresizingMask: 18usize];
                    let can_pip: bool = msg_send![&*view, respondsToSelector: sel!(setAllowsPictureInPicturePlayback:)];
                    if can_pip {
                        let _: () = msg_send![&*view, setAllowsPictureInPicturePlayback: true];
                    }
                    window.setContentView(Some(&*(Retained::as_ptr(&view) as *const NSView)));
                }
                view
            }
        };
        unsafe {
            let _: () = msg_send![&*view, setPlayer: &*player];
            let _: () = msg_send![&*player, play];
        }
        state.open = Some(Open { view, on_close: Box::new(on_close) });
        window.makeKeyAndOrderFront(None);
        Ok(())
    })
}

fn make_window(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable;
    let rect = NSRect::new(CGPoint::new(0.0, 0.0), CGSize::new(960.0, 540.0));
    let window = unsafe { NSWindow::initWithContentRect_styleMask_backing_defer(mtm.alloc(), rect, style, NSBackingStoreType::Buffered, false) };
    unsafe {
        // Окно держим мы: по умолчанию AppKit отпустил бы его сам при закрытии, и мы отпустили бы дважды.
        window.setReleasedWhenClosed(false);
    }
    window.setMinSize(CGSize::new(480.0, 270.0));
    window.setContentAspectRatio(CGSize::new(16.0, 9.0));
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
    window.center();

    // Закрытие любым способом (кнопка, ⌘W): плеер останавливается, оболочка окна остаётся.
    let center: Retained<AnyObject> = unsafe { msg_send![class!(NSNotificationCenter), defaultCenter] };
    let name = NSString::from_str("NSWindowWillCloseNotification");
    let block = RcBlock::new(|_: NonNull<AnyObject>| closed());
    let _observer: Option<Retained<AnyObject>> = unsafe {
        msg_send![&*center, addObserverForName: &*name, object: &*window, queue: std::ptr::null::<AnyObject>(), usingBlock: &*block]
    };
    window
}

/// Остановить плеер вида и отпустить его.
fn stop(view: &AnyObject) {
    unsafe {
        let player: Option<Retained<AnyObject>> = msg_send![view, player];
        if let Some(p) = player {
            let _: () = msg_send![&*p, pause];
            let _: () = msg_send![&*p, replaceCurrentItemWithPlayerItem: std::ptr::null::<AnyObject>()];
        }
        let _: () = msg_send![view, setPlayer: std::ptr::null::<AnyObject>()];
    }
}

fn closed() {
    let open = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(w) = &s.window {
            w.setContentView(None);
        }
        s.open.take()
    });
    // Колбэк вне заимствования: из него можно открыть следующий клип.
    if let Some(open) = open {
        stop(&open.view);
        (open.on_close)();
    }
}

/// Закрыть окно клипа (колбэк закрытия сработает, как при нажатии на кнопку).
pub fn close() {
    let window = STATE.with(|s| s.borrow().window.clone());
    if let Some(w) = window {
        w.close();
    }
}

/// Открыт ли клип сейчас.
pub fn is_open() -> bool {
    STATE.with(|s| s.borrow().open.is_some())
}

/// Состояние загрузки клипа; `None`, если окно не открыто.
pub fn load() -> Option<Load> {
    STATE.with(|s| {
        let s = s.borrow();
        let view = &s.open.as_ref()?.view;
        unsafe {
            let player: Option<Retained<AnyObject>> = msg_send![&**view, player];
            let item: Option<Retained<AnyObject>> = msg_send![&*player?, currentItem];
            let item = item?;
            let status: isize = msg_send![&*item, status];
            Some(match status {
                1 => Load::Ready,
                2 => {
                    let err: Option<Retained<AnyObject>> = msg_send![&*item, error];
                    let text: Option<Retained<NSString>> = match err {
                        Some(e) => msg_send![&*e, localizedDescription],
                        None => None,
                    };
                    Load::Failed(text.map(|t| t.to_string()).unwrap_or_default())
                }
                _ => Load::Loading,
            })
        }
    })
}
