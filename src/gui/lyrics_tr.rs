//! Готовый перевод текста песни (Genius): запрос после текста, показ под строками оригинала
//! или вместо него. Включение живёт на сеанс (`App.lyrics-tr-on`), в настройки не пишется.

use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, VecModel};
use yamusic_core::api::lyrics_translate as lt;
use yamusic_core::data::net_store::Data;

use super::{with_ctx, App, Ctx, LyricLine};

impl Ctx {
    /// Перевод запрашивается после текста и только пока текст на экране.
    pub(super) fn sync_translation(self: &Rc<Self>) {
        if !self.lyrics_visible() {
            return;
        }
        // Перевод — тоже сторонний сервис: под тем же выключателем, что и поиск текстов.
        if !yamusic_core::api::LYRICS_EXT.load(std::sync::atomic::Ordering::Relaxed) {
            if self.st.borrow().lyrics.tr.is_some() {
                {
                    let mut st = self.st.borrow_mut();
                    st.lyrics.tr = None;
                    st.lyrics.tr_key = None;
                }
                self.ui().global::<App>().set_lyrics_tr_available(false);
                self.apply_translation();
            }
            return;
        }
        let Some(t) = self.player.with_state(|s| s.track.clone()) else { return };
        let texts: Vec<String> = self.st.borrow().lyrics.lines.iter().map(|l| l.text.clone()).collect();
        let langs = lt::langs_for(&texts);
        if t.is_nonmusic() || texts.iter().all(|l| l.trim().is_empty()) || langs.is_empty() {
            return;
        }
        let Some(net) = self.st.borrow().net.clone() else { return };
        let artist = t.artist_list.first().map(|a| a.name.clone()).unwrap_or_else(|| t.artists.clone());
        let key = format!("lyrics-tr:{}\u{1f}{}\u{1f}{}", langs.join(","), artist, t.title);
        if self.st.borrow().lyrics.tr_key.as_deref() == Some(key.as_str()) {
            return;
        }
        let Some(res) = net.get(&key) else { return };
        let tr = match res.as_deref() {
            Ok(Data::Translation(Some(tr))) => Some(tr.clone()),
            _ => None,
        };
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_lyrics_tr_available(tr.is_some());
        app.set_lyrics_tr_source(tr.as_ref().map(|t| format!("{}, {}", t.source, lt::lang_name(&t.lang))).unwrap_or_default().into());
        {
            let mut st = self.st.borrow_mut();
            st.lyrics.tr_key = Some(key);
            st.lyrics.tr = tr;
        }
        self.apply_translation();
    }

    /// Собрать ленту заново: оригинал, оригинал с переводом под строками или один перевод.
    pub(super) fn apply_translation(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        let on = app.get_lyrics_tr_on();
        let (rows, is_static, replaced) = {
            let st = self.st.borrow();
            let l = &st.lyrics;
            let line = |t: &str, time: f32, tr: &str| LyricLine { text: t.into(), time, tr: tr.into() };
            match l.tr.as_ref().filter(|_| on) {
                None => (l.lines.iter().map(|s| line(&s.text, s.from, "")).collect::<Vec<_>>(), l.orig_static, false),
                Some(tr) => {
                    let orig: Vec<String> = l.lines.iter().map(|s| s.text.clone()).collect();
                    match lt::align(&orig, &tr.lines) {
                        Some(a) => (l.lines.iter().zip(&a).map(|(s, t)| line(&s.text, s.from, t)).collect(), l.orig_static, false),
                        None => (lt::plain(&tr.lines).iter().map(|t| line(t, -1.0, "")).collect(), true, true),
                    }
                }
            }
        };
        let was_replaced = self.st.borrow().lyrics.replaced;
        {
            let mut st = self.st.borrow_mut();
            st.lyrics.is_static = is_static;
            st.lyrics.replaced = replaced;
            st.lyrics.target = -1;
        }
        app.set_lyrics(ModelRc::from(Rc::new(VecModel::from(rows))));
        if replaced != was_replaced {
            app.set_lyrics_scrolled(is_static);
            app.set_lyrics_epoch(app.get_lyrics_epoch() + 1);
        }
        self.update_lyric_current(self.player.with_state(|s| s.position));
    }
}

pub(super) fn bind(app: &App) {
    app.on_toggle_lyrics_tr(|| {
        with_ctx(|c| {
            let ui = c.ui();
            let app = ui.global::<App>();
            app.set_lyrics_tr_on(!app.get_lyrics_tr_on());
            c.apply_translation();
        })
    });
}
