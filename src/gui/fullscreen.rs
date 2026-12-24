//! Полноэкранный плеер и караоке-текст песни.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel};
use yamusic_core::api::lyrics_ext::Source as LyricsSource;
use yamusic_core::data::net_store::Data;
use yamusic_core::player::Cmd;

use super::{with_ctx, App, Ctx, LyricLine, MenuEntry};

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
        let visible = self.lyrics_visible();
        // Полный экран переключает режим и без нас, поэтому открытие текста замечаем здесь.
        let was_visible = std::mem::replace(&mut self.st.borrow_mut().lyrics.visible, visible);
        if !visible {
            return;
        }
        if !was_visible {
            self.retry_lyrics();
        }
        let forced = self.st.borrow().lyrics.forced;
        let Some((key, pickable)) = self.player.with_state(|s| s.track.as_ref().map(|t| (t.lyrics_key_in(forced), t.external_lyrics()))) else { return };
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
                let (lines, writers, source, found_at, synced) = match res.as_deref() {
                    Ok(Data::Lyrics(l)) if !l.synced.is_empty() => (l.synced.clone(), l.writers.clone(), l.source.clone(), l.provider.clone(), true),
                    Ok(Data::Lyrics(l)) => (
                        l.text.iter().map(|s| yamusic_core::api::SyncLine { from: -1.0, to: None, text: s.clone() }).collect(),
                        l.writers.clone(),
                        l.source.clone(),
                        l.provider.clone(),
                        false,
                    ),
                    _ => (Vec::new(), String::new(), String::new(), String::new(), false),
                };
                app.set_lyrics_writers(writers.into());
                // Откуда текст — видно сверху; у текста Яндекса `source` — правообладатель, он остаётся внизу ленты.
                // Источник выбран вручную и текста нет: подпись остаётся, чтобы выбрать другой, а вместо строк — сообщение.
                // Сторонний источник — по `provider`, не по правообладателю: у Яндекса бывает и «Musixmatch».
                let external = !found_at.is_empty();
                let provider = if external {
                    found_at
                } else if !lines.is_empty() {
                    LyricsSource::Yandex.name().to_string()
                } else {
                    forced.map(|f| f.name().to_string()).unwrap_or_default()
                };
                let empty = if lines.is_empty() && forced.is_some() { format!("У {provider} текста нет") } else { String::new() };
                app.set_lyrics_sources_pickable(pickable && !provider.is_empty());
                app.set_lyrics_empty(empty.into());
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
                app.set_lyrics_tr_choices(false);
                app.set_lyrics_tr_searchable(false);
                app.set_lyrics_tr_searching(false);
                app.set_lyrics_scrolled(!synced);
                app.set_lyrics_epoch(app.get_lyrics_epoch() + 1);
                self.update_lyric_current(self.player.with_state(|s| s.position));
                self.sync_translation();
            }
        }
    }

    /// Текст открыли снова: неудачный ответ забывается, и он запрашивается заново.
    fn retry_lyrics(&self) {
        let mut st = self.st.borrow_mut();
        let Some(net) = st.net.clone() else { return };
        net.forget_failed(true);
        // Показанный ключ пропал из кэша: без сброса пришедший текст не попал бы на экран.
        if st.lyrics.for_key.as_deref().is_some_and(|k| net.peek(k).is_none()) {
            st.lyrics.for_key = None;
            drop(st);
            self.ui().global::<App>().set_lyrics_empty("".into());
        }
    }

    pub(super) fn reset_lyrics(&self) {
        self.ui().global::<App>().set_lyrics_provider("".into());
        {
            let mut st = self.st.borrow_mut();
            if let Some(net) = &st.net {
                net.forget_failed(true);
            }
            st.lyrics.for_key = None;
            st.lyrics.lines.clear();
            st.lyrics.is_static = false;
            st.lyrics.target = -1;
            st.lyrics.wheel_timer = None;
            st.lyrics.tr_key = None;
            st.lyrics.tr = None;
            st.lyrics.replaced = false;
            // Выбор источника и источника перевода действует до смены трека; язык перевода остаётся.
            st.lyrics.forced = None;
            st.lyrics.tr_src = yamusic_core::api::lyrics_translate::TrSource::Auto;
            st.lyrics.tr_menu_wait = None;
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lyrics_sources_pickable(false);
        app.set_lyrics_empty("".into());
        app.set_lyrics(ModelRc::default());
        app.set_lyrics_tr_available(false);
        app.set_lyrics_tr_choices(false);
        app.set_lyrics_tr_searchable(false);
        app.set_lyrics_tr_searching(false);
        app.set_lyric_current(-1);
        app.set_lyric_target(-1);
        app.set_lyrics_scrolled(false);
        app.set_lyrics_epoch(app.get_lyrics_epoch() + 1);
    }

    /// Меню источников текста под подписью: Яндекс (если у трека свой текст), LRCLIB, Genius, NetEase и
    /// Musixmatch (с токеном). Текущий отмечен.
    pub(super) fn open_lyrics_source_menu(self: &Rc<Self>, x: f32, y: f32) {
        let Some(t) = self.player.with_state(|s| s.track.clone()) else { return };
        if !t.external_lyrics() {
            return;
        }
        let ui = self.ui();
        let current = ui.global::<App>().get_lyrics_provider();
        let items: Vec<MenuEntry> = LyricsSource::ALL
            .into_iter()
            .filter(|s| match s {
                LyricsSource::Yandex => t.lyrics,
                LyricsSource::Musixmatch => yamusic_core::api::musixmatch::has_token(),
                _ => true,
            })
            .map(|s| MenuEntry { checked: current == s.name(), ..self.menu_entry(&format!("lyr-src:{}", s.key()), s.name(), Image::default(), false) })
            .collect();
        self.show_menu(items, x, y, true);
        // Меню над тёмным текстом: тёмное, а не по теме страницы.
        ui.global::<App>().set_menu_themed(false);
    }

    /// Выбран источник текста из меню: грузится только он, до смены трека.
    pub(super) fn pick_lyrics_source(self: &Rc<Self>, key: &str) {
        let Some(source) = LyricsSource::from_key(key) else { return };
        let ui = self.ui();
        let shown = ui.global::<App>().get_lyrics_provider() == source.name();
        let forced = self.st.borrow().lyrics.forced;
        if forced == Some(source) || (forced.is_none() && shown) {
            return;
        }
        self.st.borrow_mut().lyrics.forced = Some(source);
        self.sync_lyrics();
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
    app.on_open_lyrics_source_menu(|x, y| with_ctx(|c| c.open_lyrics_source_menu(x, y)));
    app.on_lyrics_wheel(|| with_ctx(|c| c.lyrics_wheel()));
    app.on_lyrics_mouse(|| with_ctx(|c| c.lyrics_mouse()));
}
