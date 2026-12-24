//! Готовый перевод текста песни (Musixmatch, запасной — Genius): запрос после текста, показ под строками
//! оригинала или вместо него. Кнопка «Перевод» видна, пока поиск возможен (`App.lyrics-tr-searchable`), а сам
//! поиск идёт, только когда перевод включён (`App.lyrics-tr-on`): без нажатия лимиты сервисов не тратятся.
//! Включение и язык живут на сеанс (`App.lyrics-tr-on`, `lyrics.tr_lang`), в настройки не пишутся;
//! источник перевода, как и источник текста, — до смены трека.

use std::rc::Rc;

use slint::{ComponentHandle, Image, ModelRc, VecModel};
use yamusic_core::api::lyrics_ext::Meta;
use yamusic_core::api::lyrics_translate as lt;
use yamusic_core::api::lyrics_translate::TrSource;
use yamusic_core::api::Track;
use yamusic_core::data::net_store::Data;

use super::{with_ctx, App, Ctx, LyricLine, MenuEntry};
use crate::platform::sys;

/// Сколько пунктов (языков и источников) помещается в меню перевода, не считая «Автоматически».
const MENU_MAX: usize = 14;

/// Метаданные трека для поиска перевода: исполнитель берётся из строки, если списка исполнителей нет.
fn tr_meta(t: &Track) -> Meta {
    let mut m = Meta::from_track(t);
    if m.artists.is_empty() && !t.artists.is_empty() {
        m.artists.push(t.artists.clone());
    }
    m
}

/// Поиск песни на lyrsense.com (запрос «исполнитель название» находит нужную страницу).
fn lyrsense_search(query: &str) -> String {
    reqwest::Url::parse_with_params("https://lyrsense.com/search", &[("s", query.trim())]).map(String::from).unwrap_or_default()
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

impl Ctx {
    /// Перевод запрашивается после текста, только пока текст на экране и перевод включён кнопкой.
    pub(super) fn sync_translation(self: &Rc<Self>) {
        self.search_translation();
        self.poll_tr_choices();
    }

    fn search_translation(self: &Rc<Self>) {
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
            let ui = self.ui();
            let app = ui.global::<App>();
            app.set_lyrics_tr_choices(false);
            app.set_lyrics_tr_searchable(false);
            app.set_lyrics_tr_searching(false);
            return;
        }
        self.poll_tr_menu();
        let ui = self.ui();
        let app = ui.global::<App>();
        // Без копий: вызов идёт с каждым тиком, а перевод обычно выключен.
        let Some(nonmusic) = self.player.with_state(|s| s.track.as_ref().map(|t| t.is_nonmusic())) else { return };
        // Кнопка видна, когда поиск возможен; сам запрос — только при включённом переводе.
        let searchable = !nonmusic && !self.st.borrow().lyrics.lines.iter().all(|l| l.text.trim().is_empty());
        app.set_lyrics_tr_searchable(searchable);
        // «Перевод…» гаснет на каждом выходе, кроме ожидания ответа: иначе свойство мигало бы каждый тик.
        if !searchable || !app.get_lyrics_tr_on() {
            return app.set_lyrics_tr_searching(false);
        }
        let Some(t) = self.player.with_state(|s| s.track.clone()) else { return };
        let texts: Vec<String> = self.st.borrow().lyrics.lines.iter().map(|l| l.text.clone()).collect();
        // Язык, выбранный в меню, первым; если перевода на него нет — языки по умолчанию.
        let mut langs: Vec<String> = self.st.borrow().lyrics.tr_lang.iter().cloned().collect();
        for l in lt::langs_for(&texts) {
            if !langs.iter().any(|x| x == l) {
                langs.push(l.to_string());
            }
        }
        if langs.is_empty() {
            return app.set_lyrics_tr_searching(false);
        }
        let Some(net) = self.st.borrow().net.clone() else { return app.set_lyrics_tr_searching(false) };
        let src = self.st.borrow().lyrics.tr_src;
        let refs: Vec<&str> = langs.iter().map(String::as_str).collect();
        let key = lt::request_key(&tr_meta(&t), &refs, src);
        if self.st.borrow().lyrics.tr_key.as_deref() == Some(key.as_str()) {
            return app.set_lyrics_tr_searching(false);
        }
        let Some(res) = net.get(&key) else { return app.set_lyrics_tr_searching(true) };
        let tr = match res.as_deref() {
            Ok(Data::Translation(Some(tr))) => Some(tr.clone()),
            _ => None,
        };
        // Выбранного вручную источника перевода не оказалось (сбой, пауза): обратно на автоматический порядок.
        if tr.is_none() && src != TrSource::Auto {
            self.st.borrow_mut().lyrics.tr_src = TrSource::Auto;
            return self.search_translation();
        }
        app.set_lyrics_tr_searching(false);
        app.set_lyrics_tr_available(tr.is_some());
        app.set_lyrics_tr_source(tr.as_ref().map(|t| format!("{}, {}", t.source, lt::lang_label(&t.lang))).unwrap_or_default().into());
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
                    match tr.align_to(&orig) {
                        Some(a) => (l.lines.iter().zip(&a).map(|(s, t)| line(&s.text, s.from, t)).collect(), l.orig_static, false),
                        // Musixmatch сопоставляет построчно: ни одной общей строки — это чужой перевод
                        // (заглушка сервиса), показывать его вместо текста нельзя.
                        None if !tr.pairs.is_empty() => (l.lines.iter().map(|s| line(&s.text, s.from, "")).collect(), l.orig_static, false),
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

impl Ctx {
    /// Меню языков и источников перевода: список языков у обоих сервисов грузится по первому нажатию
    /// (Genius и Musixmatch уже кэшируют поиск, лишних запросов почти нет) и открывает меню, когда придёт.
    pub(super) fn open_lyrics_tr_menu(self: &Rc<Self>, x: f32, y: f32) {
        self.st.borrow_mut().lyrics.tr_menu_wait = Some((x, y));
        self.poll_tr_menu();
    }

    /// Перевода на языки по умолчанию нет: список языков (он же для меню) грузится заранее, один раз на трек
    /// (net_store держит его по ключу), и, если он не пуст, клик по кнопке «Перевод» открывает меню языков.
    /// Пока список грузится, кнопка в состоянии поиска («Перевод…»), а не «Перевода нет».
    fn poll_tr_choices(self: &Rc<Self>) {
        let searched = {
            let st = self.st.borrow();
            st.lyrics.tr_key.is_some() && st.lyrics.tr.is_none()
        };
        let mut choices = false;
        let mut pending = false;
        if searched {
            let t = self.player.with_state(|s| s.track.clone());
            let net = self.st.borrow().net.clone();
            if let (Some(t), Some(net)) = (t, net) {
                match net.get(&lt::options_key(&tr_meta(&t))) {
                    Some(res) => choices = matches!(res.as_deref(), Ok(Data::TrOptions(o)) if !o.musixmatch.is_empty() || !o.genius.is_empty()),
                    None => pending = true,
                }
            }
        }
        let ui = self.ui();
        let app = ui.global::<App>();
        if app.get_lyrics_tr_choices() != choices {
            app.set_lyrics_tr_choices(choices);
        }
        if pending {
            app.set_lyrics_tr_searching(true);
        }
    }

    /// Ответ «перевода нет» не держится до перезапуска: Musixmatch так отвечает и на переведённые
    /// треки, а следующий запрос перевод отдаёт. Повторное включение перевода спрашивает заново.
    fn forget_missing_translation(&self) {
        let (key, net) = {
            let st = self.st.borrow();
            (st.lyrics.tr_key.clone().filter(|_| st.lyrics.tr.is_none()), st.net.clone())
        };
        let (Some(key), Some(net)) = (key, net) else { return };
        net.forget(&key);
        if let Some(t) = self.player.with_state(|s| s.track.clone()) {
            net.forget(&lt::options_key(&tr_meta(&t)));
        }
        self.st.borrow_mut().lyrics.tr_key = None;
    }

    fn poll_tr_menu(self: &Rc<Self>) {
        let Some((x, y)) = self.st.borrow().lyrics.tr_menu_wait else { return };
        let Some(t) = self.player.with_state(|s| s.track.clone()) else { return };
        let Some(net) = self.st.borrow().net.clone() else { return };
        let Some(res) = net.get(&lt::options_key(&tr_meta(&t))) else { return };
        self.st.borrow_mut().lyrics.tr_menu_wait = None;
        // Список языков не загрузился — меню всё равно с пунктом lyrsense.
        match res.as_deref() {
            Ok(Data::TrOptions(o)) => self.show_tr_menu(o, x, y),
            _ => self.show_tr_menu(&lt::Options::default(), x, y),
        }
    }

    fn show_tr_menu(self: &Rc<Self>, o: &lt::Options, x: f32, y: f32) {
        let (explicit, current) = {
            let st = self.st.borrow();
            (st.lyrics.tr_lang.is_some() || st.lyrics.tr_src != TrSource::Auto, st.lyrics.tr.clone())
        };
        let texts: Vec<String> = self.st.borrow().lyrics.lines.iter().map(|l| l.text.clone()).collect();
        // Языки: сначала те, что выбраны по умолчанию для этого текста, потом остальные по названию.
        let mut langs: Vec<String> = Vec::new();
        for l in o.musixmatch.iter().chain(&o.genius) {
            if !langs.contains(l) {
                langs.push(l.clone());
            }
        }
        let defaults = lt::langs_for(&texts);
        langs.sort_by_key(|l| (defaults.iter().position(|d| d == l).unwrap_or(usize::MAX), lt::lang_name(l).is_empty(), lt::lang_label(l)));
        let entry = |id: String, text: String, checked: bool| MenuEntry { checked, ..self.menu_entry(&id, &text, Image::default(), false) };
        let mut items = vec![entry("lyr-tr:auto".into(), "Автоматически".into(), !explicit)];
        for lang in langs {
            let (mx, genius) = (o.musixmatch.contains(&lang), o.genius.contains(&lang));
            let name = capital(&lt::lang_label(&lang));
            let is_current = |source: &str| explicit && current.as_ref().is_some_and(|c| c.lang == lang && (source.is_empty() || c.source == source));
            if mx && genius {
                items.push(entry(format!("lyr-tr:{lang}:mxm"), format!("{name} — Musixmatch"), is_current("Musixmatch")));
                items.push(entry(format!("lyr-tr:{lang}:genius"), format!("{name} — Genius"), is_current("Genius")));
            } else {
                items.push(entry(format!("lyr-tr:{lang}:any"), name, is_current("")));
            }
        }
        items.truncate(MENU_MAX);
        // Переводы lyrsense.com: их правила не разрешают программам брать текст, поэтому только ссылка на поиск в браузере.
        items.push(entry("lyr-tr:lyrsense".into(), "Найти перевод на lyrsense".into(), false));
        self.show_menu(items, x, y, true);
        self.ui().global::<App>().set_menu_themed(false);
    }

    /// Выбран пункт меню перевода: `auto` или `{язык}:{any|mxm|genius}`.
    pub(super) fn pick_translation(self: &Rc<Self>, arg: &str) {
        if arg == "lyrsense" {
            if let Some(t) = self.player.with_state(|s| s.track.clone()) {
                let m = tr_meta(&t);
                sys::open_url(&lyrsense_search(&format!("{} {}", m.artists.first().map_or("", String::as_str), m.title)));
            }
            return;
        }
        let (lang, src) = match arg.split_once(':') {
            None if arg == "auto" => (None, TrSource::Auto),
            Some((l, "mxm")) => (Some(l.to_string()), TrSource::Musixmatch),
            Some((l, "genius")) => (Some(l.to_string()), TrSource::Genius),
            Some((l, "any")) => (Some(l.to_string()), TrSource::Auto),
            _ => return,
        };
        {
            let mut st = self.st.borrow_mut();
            st.lyrics.tr_lang = lang;
            st.lyrics.tr_src = src;
            st.lyrics.tr_key = None;
        }
        // Выбрал язык — значит, хочет видеть перевод.
        self.ui().global::<App>().set_lyrics_tr_on(true);
        self.sync_translation();
    }
}

pub(super) fn bind(app: &App) {
    app.on_open_lyrics_tr_menu(|x, y| with_ctx(|c| c.open_lyrics_tr_menu(x, y)));
    app.on_toggle_lyrics_tr(|| {
        with_ctx(|c| {
            let ui = c.ui();
            let app = ui.global::<App>();
            let on = !app.get_lyrics_tr_on();
            app.set_lyrics_tr_on(on);
            c.apply_translation();
            // Включили — поиск начинается сразу (результат применится в sync_translation).
            if on {
                c.forget_missing_translation();
                c.sync_translation();
            }
        })
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn lyrsense_search_url() {
        assert_eq!(super::lyrsense_search(" Imagine Dragons Believer "), "https://lyrsense.com/search?s=Imagine+Dragons+Believer");
        assert_eq!(super::lyrsense_search("Zélie ptn de bpm"), "https://lyrsense.com/search?s=Z%C3%A9lie+ptn+de+bpm");
    }
}
