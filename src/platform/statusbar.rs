//! Значок в строке меню macOS: меню с текущим треком, обложкой и кнопками плеера.
//! Содержимое собирается заново при каждом открытии (NSMenuDelegate menuNeedsUpdate:).

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSColor, NSFont, NSImage, NSImageScaling, NSImageView, NSLineBreakMode, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar,
    NSStatusItem, NSTextField, NSVariableStatusItemLength, NSView,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSData, NSString};
use std::cell::RefCell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Show,
    PlayPause,
    Prev,
    Next,
    Quit,
}

/// Что показать в меню.
pub struct MenuState {
    /// Название и исполнители трека, если он есть.
    pub track: Option<(String, String)>,
    /// Обложка текущего трека (байты картинки), когда уже скачана.
    pub cover: Option<Vec<u8>>,
    pub playing: bool,
}

struct Bar {
    _item: Retained<NSStatusItem>,
    playing: std::cell::Cell<bool>,
    _timer: slint::Timer,
    _menu: Retained<NSMenu>,
    target: Retained<Target>,
    on_event: Box<dyn Fn(Event)>,
    state: Box<dyn Fn() -> MenuState>,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
}

const EVENTS: [Event; 5] = [Event::Show, Event::PlayPause, Event::Prev, Event::Next, Event::Quit];

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "YamusicRsStatusTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            fill(menu);
        }
    }

    impl Target {
        #[unsafe(method(onItem:))]
        fn on_item(&self, item: &NSMenuItem) {
            let Some(&e) = EVENTS.get(item.tag() as usize) else { return };
            // Обработчик может сам обратиться к BAR (например, выход): вызываем без заимствования.
            let f = BAR.with(|b| b.borrow().as_ref().map(|b| &*b.on_event as *const dyn Fn(Event)));
            if let Some(f) = f {
                unsafe { (*f)(e) };
            }
        }
    }
);

/// Поставить значок. Вызывать из главного потока.
/// `playing` спрашивается дважды в секунду: от него зависит, какой значок показан.
pub fn install(on_event: impl Fn(Event) + 'static, state: impl Fn() -> MenuState + 'static, playing: impl Fn() -> bool + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        button.setToolTip(Some(&NSString::from_str(env!("APP_NAME"))));
    }
    set_icon(&item, mtm, false);
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    item.setMenu(Some(&menu));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
        let now = playing();
        BAR.with(|b| {
            if let Some(bar) = b.borrow().as_ref().filter(|bar| bar.playing.get() != now) {
                bar.playing.set(now);
                set_icon(&bar._item, mtm, now);
            }
        });
    });
    BAR.with(|b| {
        *b.borrow_mut() = Some(Bar {
            _item: item,
            playing: std::cell::Cell::new(false),
            _timer: timer,
            _menu: menu,
            target,
            on_event: Box::new(on_event),
            state: Box::new(state),
        })
    });
}

/// Значок из Resources бандла (trayTemplate / trayPlayingTemplate, @2x подбирается сам);
/// вне бандла (cargo run) — системная нота.
fn set_icon(item: &NSStatusItem, mtm: MainThreadMarker, playing: bool) {
    let Some(button) = item.button(mtm) else { return };
    let name = if playing { "trayPlayingTemplate" } else { "trayTemplate" };
    let icon = NSImage::imageNamed(&NSString::from_str(name)).or_else(|| {
        NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str("music.note"), None)
    });
    if let Some(icon) = icon {
        icon.setTemplate(true);
        icon.setSize(CGSize::new(22.0, 22.0));
        button.setImage(Some(&icon));
    }
}

/// Убрать значок перед выходом.
pub fn remove() {
    BAR.with(|b| {
        if let Some(bar) = b.borrow_mut().take() {
            NSStatusBar::systemStatusBar().removeStatusItem(&bar._item);
        }
    });
}

fn fill(menu: &NSMenu) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let s = BAR.with(|b| b.borrow().as_ref().map(|b| (b.state)()));
    let Some(s) = s else { return };
    let target = BAR.with(|b| b.borrow().as_ref().map(|b| b.target.clone()));
    let Some(target) = target else { return };
    menu.removeAllItems();

    let add = |title: &str, event: Option<Event>, enabled: bool| -> Retained<NSMenuItem> {
        let action = event.map(|_| sel!(onItem:));
        let it = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), action, &NSString::new())
        };
        if let Some(e) = event {
            unsafe { it.setTarget(Some(&target)) };
            it.setTag(EVENTS.iter().position(|x| *x == e).unwrap_or(0) as isize);
        }
        it.setEnabled(enabled);
        menu.addItem(&it);
        it
    };

    match &s.track {
        // Картинки у обычных пунктов меню новые macOS не рисуют, поэтому шапка — свой вид.
        Some((title, artists)) => {
            let head = add(title, None, true);
            head.setView(Some(&header(mtm, title, artists, s.cover.as_deref())));
        }
        None => {
            add("Ничего не играет", None, false);
        }
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let has = s.track.is_some();
    let symbol = |it: &NSMenuItem, name: &str| {
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None) {
            it.setImage(Some(&img));
        }
    };
    symbol(&add(if s.playing { "Пауза" } else { "Слушать" }, Some(Event::PlayPause), has), if s.playing { "pause.fill" } else { "play.fill" });
    symbol(&add("Следующий трек", Some(Event::Next), has), "forward.fill");
    symbol(&add("Предыдущий трек", Some(Event::Prev), has), "backward.fill");
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(&format!("Открыть {}", env!("APP_NAME")), Some(Event::Show), true);
    add(&format!("Выйти из {}", env!("APP_NAME")), Some(Event::Quit), true);
}

const W: f64 = 280.0;
const H: f64 = 60.0;
const ART: f64 = 44.0;
const PAD: f64 = 14.0;

/// Шапка меню: обложка, название и исполнители.
fn header(mtm: MainThreadMarker, title: &str, artists: &str, cover: Option<&[u8]>) -> Retained<NSView> {
    let rect = |x: f64, y: f64, w: f64, h: f64| CGRect::new(CGPoint::new(x, y), CGSize::new(w, h));
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, W, H));
    let mut text_x = PAD;
    if let Some(img) = cover.and_then(|b| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(b))) {
        let iv = NSImageView::imageViewWithImage(&img, mtm);
        iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        iv.setFrame(rect(PAD, (H - ART) / 2.0, ART, ART));
        view.addSubview(&iv);
        text_x = PAD + ART + 10.0;
    }
    let label = |text: &str, font: Retained<NSFont>, color: Retained<NSColor>, y: f64| {
        let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        l.setFont(Some(&font));
        l.setTextColor(Some(&color));
        l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        l.setFrame(rect(text_x, y, W - text_x - PAD, 18.0));
        view.addSubview(&l);
    };
    label(title, NSFont::boldSystemFontOfSize(13.0), NSColor::labelColor(), H / 2.0 + 1.0);
    label(artists, NSFont::systemFontOfSize(12.0), NSColor::secondaryLabelColor(), H / 2.0 - 18.0);
    view
}
