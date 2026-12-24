//! Видеоклипы: на macOS — окно с родным плеером, на остальных системах — страница плеера в браузере.

use std::rc::Rc;

use yamusic_core::api::clips::Clip;
#[cfg(target_os = "macos")]
use yamusic_core::player::Cmd;

use super::{with_ctx, Ctx};

#[cfg(target_os = "macos")]
thread_local! {
    /// Играла ли музыка, когда открыли первый клип: после закрытия окна она продолжается только тогда.
    static RESUME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Номер последнего выбранного клипа: окно одно, и ответ по прежнему выбору его не занимает.
    static REQUEST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Опрос загрузки видео: живёт, пока плеер не готов или не отказал, и кончается сам.
    static WATCH: slint::Timer = slint::Timer::default();
}

/// Что отдать плееру: поток HLS (macOS) или страницу плеера для браузера.
#[cfg(target_os = "macos")]
fn clip_target(api: &yamusic_core::api::Api, clip: &Clip) -> Result<String, String> {
    api.clip_hls(&clip.player_id)
}

#[cfg(not(target_os = "macos"))]
fn clip_target(_: &yamusic_core::api::Api, clip: &Clip) -> Result<String, String> {
    yamusic_core::api::clips::player_page(&clip.player_id)
}

impl Ctx {
    /// Открыть клип. Поток запрашивается перед каждым показом: подписанная ссылка живёт недолго.
    /// `/plays` за клип не шлём.
    pub(super) fn play_clip(self: &Rc<Self>, id: String) {
        let Some(net) = self.st.borrow().net.clone() else { return };
        let api = net.api.clone();
        #[cfg(target_os = "macos")]
        let request = {
            REQUEST.set(REQUEST.get() + 1);
            REQUEST.get()
        };
        std::thread::spawn(move || {
            let res = api.clip(&id).and_then(|clip| clip_target(&api, &clip).map(|url| (clip, url)));
            let _ = slint::invoke_from_event_loop(move || {
                // На остальных системах каждый клик открывает свою вкладку браузера.
                #[cfg(target_os = "macos")]
                if REQUEST.get() != request {
                    return;
                }
                with_ctx(|c| match res {
                    Ok((clip, url)) => c.show_clip(&clip, &url),
                    Err(e) => c.toast(format!("Не удалось открыть клип: {e}")),
                })
            });
        });
    }

    #[cfg(not(target_os = "macos"))]
    fn show_clip(self: &Rc<Self>, _clip: &Clip, url: &str) {
        crate::platform::sys::open_url(url);
    }

    #[cfg(target_os = "macos")]
    fn show_clip(self: &Rc<Self>, clip: &Clip, url: &str) {
        use crate::platform::clip;
        let title = if clip.artists.is_empty() { clip.title.clone() } else { format!("{} — {}", clip.artists, clip.title) };
        // Новый клип заменяет прежний: музыка уже на паузе, и запомненное «играла» не затираем.
        let first = !clip::is_open();
        let weak = self.ui.clone();
        let shown = clip::show(url, &title, move || {
            if weak.upgrade().is_none() {
                return;
            }
            with_ctx(|c| c.clip_closed());
        });
        if let Err(e) = shown {
            return self.toast(format!("Не удалось открыть клип: {e}"));
        }
        if first {
            let playing = self.player.state().playing;
            RESUME.set(playing);
            if playing {
                self.player.send(Cmd::PlayPause);
            }
        }
        self.watch_clip();
    }

    /// Окно клипа закрыли: музыка продолжается, только если играла до клипа.
    #[cfg(target_os = "macos")]
    fn clip_closed(self: &Rc<Self>) {
        WATCH.with(|t| t.stop());
        if RESUME.replace(false) {
            self.player.send(Cmd::Resume);
        }
    }

    /// Следит за загрузкой видео первые секунды: отказ — тост и закрытое окно.
    #[cfg(target_os = "macos")]
    fn watch_clip(self: &Rc<Self>) {
        use crate::platform::clip::{self, Load};
        use std::time::{Duration, Instant};
        let started = Instant::now();
        WATCH.with(|t| {
            t.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
                let stop = match clip::load() {
                    Some(Load::Loading) => started.elapsed() > Duration::from_secs(30),
                    Some(Load::Failed(why)) => {
                        yamusic_core::config::log(format!("клип: плеер не открыл видео: {why}"));
                        with_ctx(|c| c.toast("Не удалось загрузить видео"));
                        clip::close();
                        true
                    }
                    Some(Load::Ready) | None => true,
                };
                if stop {
                    WATCH.with(|t| t.stop());
                }
            })
        });
    }
}
