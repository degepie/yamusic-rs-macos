//! Полноэкранный плеер и караоке-текст песни.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use yamusic_core::data::net_store::Data;
use yamusic_core::player::Cmd;

use super::{with_ctx, App, Ctx, LyricLine};

/// Сторонние источники текста (`Lyrics.source` у них — имя сервиса, а не правообладатель).
const EXTERNAL_LYRICS: &[&str] = &["LRCLIB", "Genius", "NetEase", "Musixmatch"];

impl Ctx {
    // ---------- полноэкранный плеер ----------

    pub(super) fn open_fullscreen(self: &Rc<Self>, mode: i32) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if self.player.state().track.is_none() {
            return;
        }
        app.set_fs_mode(mode);
        app.set_fullscreen(true);
        app.set_menu_open(false);
        app.set_eq_open(false);
        self.load_cover_big();
        self.sync_lyrics();
    }

    pub(super) fn load_cover_big(self: &Rc<Self>) {
        let Some(t) = self.player.state().track else { return };
        let size = self.size_for(400.0);
        let Some(url) = t.cover_url(size) else { return };
        let w = self.ui.clone();
        let id = t.id.clone();
        self.images.get(&url, size, move |img| {
            with_ctx(|c| {
                if c.st.borrow().track_id.as_deref() == Some(id.as_str()) {
                    if let Some(ui) = w.upgrade() {
                        ui.global::<App>().set_cover_big(img.clone());
                    }
                }
            })
        });
    }

    /// Текст песни на экране: полноэкранный плеер в режиме текста (только современное оформление)
    /// или панель в обычном окне; спрятанное и свёрнутое окно не считается. От этого зависят
    /// загрузка текста и 50-мс тик строк.
    pub(super) fn lyrics_visible(&self) -> bool {
        let ui = self.ui();
        let app = ui.global::<App>();
        let w = ui.window();
        if !w.is_visible() || w.is_minimized() {
            return false;
        }
        if app.get_fullscreen() {
            app.get_fs_mode() == 2 && !app.get_classic()
        } else {
            app.get_lyrics_panel() && !app.get_mini()
        }
    }

    /// Текст песни грузится, только когда его показывают.
    pub(super) fn sync_lyrics(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if !self.lyrics_visible() {
            return;
        }
        let Some(key) = self.player.with_state(|s| s.track.as_ref().map(|t| t.lyrics_key())) else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        match net.get(&key) {
            None => app.set_lyrics_loading(true),
            Some(res) => {
                app.set_lyrics_loading(false);
                if self.st.borrow().lyrics.for_key.as_deref() == Some(key.as_str()) {
                    self.sync_translation();
                    return;
                }
                self.st.borrow_mut().lyrics.for_key = Some(key);
                let (lines, writers, source, synced) = match res.as_deref() {
                    Ok(Data::Lyrics(l)) if !l.synced.is_empty() => (l.synced.clone(), l.writers.clone(), l.source.clone(), true),
                    Ok(Data::Lyrics(l)) => (
                        l.text.iter().map(|s| yamusic_core::api::SyncLine { from: -1.0, to: None, text: s.clone() }).collect(),
                        l.writers.clone(),
                        l.source.clone(),
                        false,
                    ),
                    _ => (Vec::new(), String::new(), String::new(), false),
                };
                app.set_lyrics_writers(writers.into());
                // Откуда текст — видно сверху; у текста Яндекса `source` — правообладатель, он остаётся внизу ленты.
                let external = EXTERNAL_LYRICS.contains(&source.as_str());
                let provider = if external { source.clone() } else if lines.is_empty() { String::new() } else { "Яндекс Музыка".to_string() };
                app.set_lyrics_provider(provider.into());
                app.set_lyrics_source(if external { String::new() } else { source }.into());
                app.set_lyrics(ModelRc::from(Rc::new(VecModel::from(
                    lines.iter().map(|l| LyricLine { text: l.text.clone().into(), time: l.from, tr: "".into() }).collect::<Vec<_>>(),
                ))));
                {
                    let mut st = self.st.borrow_mut();
                    st.lyrics.lines = lines;
                    st.lyrics.is_static = !synced;
                    st.lyrics.orig_static = !synced;
                    st.lyrics.replaced = false;
                    st.lyrics.tr_key = None;
                    st.lyrics.tr = None;
                    st.lyrics.target = -1;
                }
                app.set_lyrics_tr_available(false);
                app.set_lyrics_scrolled(!synced);
                app.set_lyrics_epoch(app.get_lyrics_epoch() + 1);
                self.update_lyric_current(self.player.with_state(|s| s.position));
                self.sync_translation();
            }
        }
    }

    pub(super) fn reset_lyrics(&self) {
        self.ui().global::<App>().set_lyrics_provider("".into());
        {
            let mut st = self.st.borrow_mut();
            st.lyrics.for_key = None;
            st.lyrics.lines.clear();
            st.lyrics.is_static = false;
            st.lyrics.target = -1;
            st.lyrics.wheel_timer = None;
            st.lyrics.tr_key = None;
            st.lyrics.tr = None;
            st.lyrics.replaced = false;
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lyrics(ModelRc::default());
        app.set_lyrics_tr_available(false);
        app.set_lyric_current(-1);
        app.set_lyric_target(-1);
        app.set_lyrics_scrolled(false);
        app.set_lyrics_epoch(app.get_lyrics_epoch() + 1);
    }

    /// Стадия и текущая строка, как у SyncLyricsScroller: до первой строки — точки,
    /// за 3 с до неё — отсчёт, после конца последней — финал.
    pub(super) fn update_lyric_current(&self, pos: f32) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let mut st = self.st.borrow_mut();
        if st.lyrics.is_static || st.lyrics.lines.is_empty() {
            app.set_lyric_state(2);
            app.set_lyric_current(-1);
            return;
        }
        let start = st.lyrics.lines[0].from;
        let end = st.lyrics.lines.last().and_then(|l| l.to);
        let state = if start >= 3.0 && start - pos > 0.0 && start - pos <= 3.0 {
            1
        } else if start > 0.0 && start > pos {
            0
        } else if end.is_some_and(|e| pos > e) {
            3
        } else {
            2
        };
        let active = if (start > 0.0 && pos < start) || end.is_some_and(|e| pos > e) {
            None
        } else {
            st.lyrics.lines.iter().position(|l| pos >= l.from && l.to.is_none_or(|to| to >= pos))
        };
        if let Some(i) = active {
            st.lyrics.target = i as i32;
        }
        if state != 2 {
            st.lyrics.target = -1;
        }
        app.set_lyric_state(state);
        app.set_lyric_counter(if state == 1 { (start - pos).ceil() as i32 } else { 0 });
        app.set_lyric_current(active.map(|i| i as i32).unwrap_or(-1));
        app.set_lyric_target(st.lyrics.target);
    }

    /// Колесо над текстом: все строки видны и кликабельны, через 3 с без прокрутки — обратно.
    pub(super) fn lyrics_wheel(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lyrics_upper(false);
        app.set_lyrics_scrolled(true);
        if self.st.borrow().lyrics.is_static {
            return;
        }
        let w = self.ui.clone();
        let t = Timer::default();
        t.start(TimerMode::SingleShot, Duration::from_secs(3), move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<App>().set_lyrics_scrolled(false);
            }
        });
        self.st.borrow_mut().lyrics.wheel_timer = Some(t);
    }

    /// Мышь двигалась: на 3 с видны строки выше текущей.
    pub(super) fn lyrics_mouse(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if app.get_lyrics_scrolled() {
            return;
        }
        app.set_lyrics_upper(true);
        if let Some(t) = &self.st.borrow().lyrics.mouse_timer {
            t.restart();
            return;
        }
        let w = self.ui.clone();
        let t = Timer::default();
        t.start(TimerMode::SingleShot, Duration::from_secs(3), move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<App>().set_lyrics_upper(false);
            }
        });
        self.st.borrow_mut().lyrics.mouse_timer = Some(t);
    }
}

/// Привязать колбэки полноэкранного плеера и прокрутки текста.
pub(super) fn bind(app: &App) {
    app.on_open_fullscreen(|m| with_ctx(|c| c.open_fullscreen(m)));
    app.on_set_lyrics_panel(|on| {
        with_ctx(|c| {
            c.ui().global::<App>().set_lyrics_panel(on);
            if on {
                c.sync_lyrics();
                c.update_lyric_current(c.player.with_state(|s| s.position));
            }
        })
    });
    app.on_seek_lyric(|i| {
        with_ctx(|c| {
            if c.st.borrow().lyrics.replaced {
                return;
            }
            let t = c.st.borrow().lyrics.lines.get(i.max(0) as usize).map(|l| l.from);
            if let Some(t) = t.filter(|t| *t >= 0.0) {
                c.player.send(Cmd::Seek(t + 0.01));
                c.st.borrow_mut().lyrics.wheel_timer = None;
                c.ui().global::<App>().set_lyrics_scrolled(false);
                c.update_lyric_current(t + 0.01);
            }
        })
    });
    app.on_lyrics_wheel(|| with_ctx(|c| c.lyrics_wheel()));
    app.on_lyrics_mouse(|| with_ctx(|c| c.lyrics_mouse()));
}
