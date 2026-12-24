//! «Сейчас играет» на macOS: медиаклавиши клавиатуры, кнопки AirPods и Bluetooth-наушников,
//! карточка в Пункте управления и на экране блокировки (MPRemoteCommandCenter и
//! MPNowPlayingInfoCenter из MediaPlayer.framework).

use super::MediaEvent;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AllocAnyThread;
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGSize;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSData, NSMutableDictionary, NSNumber, NSProcessInfo, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoMediaType,
    MPNowPlayingInfoPropertyDefaultPlaybackRate, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyMediaType, MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState,
    MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use yamusic_core::api::Track;
use yamusic_core::config::log;
use yamusic_core::player::{Player, Shared};

type Handler = Arc<dyn Fn(MediaEvent) + Send + Sync>;

/// Таймаут загрузки обложки.
const COVER_TIMEOUT: Duration = Duration::from_secs(15);

/// Подписаться на команды системы и запустить поток, который ведёт карточку «Сейчас играет».
/// Вызывать из главного потока: обработчики команд macOS зовёт в главном потоке.
pub fn spawn(player: Player, on_event: impl Fn(MediaEvent) + Send + Sync + 'static) {
    let on_event: Handler = Arc::new(on_event);
    let center = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
    unsafe {
        bind(&center.playCommand(), &on_event, || MediaEvent::Play);
        bind(&center.pauseCommand(), &on_event, || MediaEvent::Pause);
        bind(&center.stopCommand(), &on_event, || MediaEvent::Pause);
        bind(&center.togglePlayPauseCommand(), &on_event, || MediaEvent::PlayPause);
        bind(&center.nextTrackCommand(), &on_event, || MediaEvent::Next);
        bind(&center.previousTrackCommand(), &on_event, || MediaEvent::Prev);

        // Перемотка ползунком в Пункте управления: время приходит в самом событии.
        let seek = center.changePlaybackPositionCommand();
        let f = on_event.clone();
        let block = RcBlock::new(move |e: NonNull<MPRemoteCommandEvent>| {
            let e = e.cast::<MPChangePlaybackPositionCommandEvent>();
            f(MediaEvent::Seek(e.as_ref().positionTime().max(0.0) as f32));
            MPRemoteCommandHandlerStatus::Success
        });
        seek.setEnabled(true);
        let _ = seek.addTargetWithHandler(&block);
    }
    let started = std::thread::Builder::new().name("nowplaying".into()).spawn(move || run(player));
    if let Err(e) = started {
        log(format!("Сейчас играет: поток не запустился: {e}"));
    }
}

unsafe fn bind(cmd: &MPRemoteCommand, on_event: &Handler, event: fn() -> MediaEvent) {
    let f = on_event.clone();
    let block = RcBlock::new(move |_: NonNull<MPRemoteCommandEvent>| {
        f(event());
        MPRemoteCommandHandlerStatus::Success
    });
    cmd.setEnabled(true);
    let _ = cmd.addTargetWithHandler(&block);
}

/// Что показано в карточке, кроме позиции.
struct Meta {
    id: String,
    title: String,
    artist: String,
    album: String,
    duration: f32,
    art: Option<Retained<MPMediaItemArtwork>>,
    /// До какого времени ждать обложку; `None` — ждать нечего.
    art_until: Option<Instant>,
}

fn run(player: Player) {
    let center = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
    let (art_tx, art_rx) = mpsc::channel::<(String, Vec<u8>)>();
    let mut meta: Option<Meta> = None;
    let mut last_playing: Option<bool> = None;
    let mut last_pos: Option<(Instant, f32)> = None;
    let mut awake: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>> = None;
    // macOS отдаёт медиаклавиши приложению, которое последним сообщило «играет». Трек,
    // восстановленный на паузе, таким не был, и Play с клавиатуры запускал Музыку (rcd:
    // «Creating nowPlayingClient … com.apple.Music»). При первом треке один раз коротко
    // сообщаем «играет», потом настоящее состояние.
    let mut claimed = false;

    let mut seen = player.revision();
    loop {
        // Читаем под замком только нужные поля; трек клонируем лишь при смене.
        let (changed_track, playing, position, duration) = player.with_state(|s| {
            let id = s.track.as_ref().map(|t| t.id.as_str());
            let changed = if id != meta.as_ref().map(|m| m.id.as_str()) { Some(s.track.clone()) } else { None };
            (changed, s.playing, s.position, effective_duration(s))
        });
        let mut dirty = false;

        if let Some(track) = changed_track {
            meta = track.as_ref().map(|t| {
                // Секунда сверх таймаута запроса: ответ в последний момент тоже ждём.
                let art_until = fetch_cover(t, art_tx.clone()).then(|| Instant::now() + COVER_TIMEOUT + Duration::from_secs(1));
                Meta {
                    id: t.id.clone(),
                    title: if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) },
                    artist: t.artists.clone(),
                    album: t.album_title.clone(),
                    duration: 0.0,
                    art: None,
                    art_until,
                }
            });
            last_pos = None;
            dirty = true;
            if meta.is_none() {
                unsafe {
                    center.setNowPlayingInfo(None);
                    center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
                }
                last_playing = None;
            }
        }

        // Обложка скачивается в своём потоке; чужую (трек уже сменился) не ставим.
        while let Ok((art_id, bytes)) = art_rx.try_recv() {
            if let Some(m) = meta.as_mut().filter(|m| m.id == art_id) {
                m.art = artwork(&bytes);
                m.art_until = None;
                dirty = true;
            }
        }

        if let Some(m) = meta.as_mut() {
            if (duration - m.duration).abs() > 0.5 {
                m.duration = duration;
                dirty = true;
            }
            if last_playing != Some(playing) {
                last_playing = Some(playing);
                let state = if playing { MPNowPlayingPlaybackState::Playing } else { MPNowPlayingPlaybackState::Paused };
                unsafe { center.setPlaybackState(state) };
                dirty = true;
            }
            // Между обновлениями позицию ведёт сама система по скорости; заново сообщаем
            // только после перемотки или рассинхрона больше полутора секунд.
            let expected = last_pos.map(|(at, pos)| if playing { pos + at.elapsed().as_secs_f32() } else { pos });
            if expected.is_some_and(|e| (e - position).abs() > 1.5) {
                dirty = true;
            }
            if dirty {
                publish(&center, m, position, playing);
                last_pos = Some((Instant::now(), position));
            } else if last_pos.is_none() {
                last_pos = Some((Instant::now(), position));
            }
            if !std::mem::replace(&mut claimed, true) && !playing {
                unsafe { center.setPlaybackState(MPNowPlayingPlaybackState::Playing) };
                std::thread::sleep(Duration::from_millis(300));
                unsafe { center.setPlaybackState(MPNowPlayingPlaybackState::Paused) };
            }
        }

        keep_awake(&mut awake, meta.is_some() && playing);
        let art_pending = meta.as_ref().and_then(|m| m.art_until).is_some_and(|t| Instant::now() < t);
        seen = player.wait_change(seen, wait_for(playing, art_pending));
    }
}

/// Сколько ждать изменения состояния. Позиция его не двигает, поэтому на игре просыпаемся раз в
/// 1,5 с ради проверки рассинхрона; на паузе спим долго, а пока ждём обложку, часто.
fn wait_for(playing: bool, art_pending: bool) -> Duration {
    if playing {
        Duration::from_millis(1500)
    } else if art_pending {
        Duration::from_millis(500)
    } else {
        Duration::from_secs(10)
    }
}

/// App Nap: пока звук играет, система не притормаживает процесс со скрытым окном (иначе
/// звук может заикаться). На паузе отпускаем, и приложение снова может уснуть. Mac при
/// этом засыпает как обычно: режим UserInitiatedAllowingIdleSystemSleep.
fn keep_awake(awake: &mut Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>, playing: bool) {
    if playing == awake.is_some() {
        return;
    }
    let info = NSProcessInfo::processInfo();
    match awake.take() {
        Some(activity) => unsafe { info.endActivity(&activity) },
        None => {
            let reason = NSString::from_str("Воспроизведение музыки");
            *awake = Some(info.beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &reason));
        }
    }
}

fn publish(center: &MPNowPlayingInfoCenter, m: &Meta, position: f32, playing: bool) {
    let info = NSMutableDictionary::<NSString, AnyObject>::new();
    let put = |key: &NSString, value: &AnyObject| info.insert(key, value);
    unsafe {
        put(MPMediaItemPropertyTitle, &NSString::from_str(&m.title));
        put(MPMediaItemPropertyArtist, &NSString::from_str(&m.artist));
        if !m.album.is_empty() {
            put(MPMediaItemPropertyAlbumTitle, &NSString::from_str(&m.album));
        }
        if m.duration > 0.0 {
            put(MPMediaItemPropertyPlaybackDuration, &NSNumber::new_f64(m.duration as f64));
        }
        let pos = if m.duration > 0.0 { position.clamp(0.0, m.duration) } else { position.max(0.0) };
        put(MPNowPlayingInfoPropertyElapsedPlaybackTime, &NSNumber::new_f64(pos as f64));
        put(MPNowPlayingInfoPropertyPlaybackRate, &NSNumber::new_f64(if playing { 1.0 } else { 0.0 }));
        put(MPNowPlayingInfoPropertyDefaultPlaybackRate, &NSNumber::new_f64(1.0));
        put(MPNowPlayingInfoPropertyMediaType, &NSNumber::new_usize(MPNowPlayingInfoMediaType::Audio.0));
        if let Some(art) = &m.art {
            put(MPMediaItemPropertyArtwork, art);
        }
        center.setNowPlayingInfo(Some(&info));
    }
}

fn effective_duration(s: &Shared) -> f32 {
    if s.duration > 0.0 {
        s.duration
    } else {
        s.track.as_ref().map_or(0.0, |t| t.duration_ms as f32 / 1000.0)
    }
}

/// Скачать обложку в фоне и отдать её циклу карточки; `false` — у трека её нет.
fn fetch_cover(t: &Track, tx: mpsc::Sender<(String, Vec<u8>)>) -> bool {
    let Some(url) = t.cover_url(600) else { return false };
    let id = t.id.clone();
    std::thread::spawn(move || {
        let bytes = yamusic_core::net::http()
            .get(&url)
            .timeout(COVER_TIMEOUT)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.bytes())
            .map_err(|e| e.to_string());
        match bytes {
            Ok(b) => {
                let _ = tx.send((id, b.to_vec()));
            }
            Err(e) => log(format!("Сейчас играет: обложка не скачалась: {e}")),
        }
    });
    true
}

fn artwork(bytes: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let data = NSData::with_bytes(bytes);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    let size = image.size();
    // Система просит картинку нужного ей размера; отдаём ту же, она масштабирует сама.
    let block = RcBlock::new(move |_: CGSize| NonNull::from(&*image));
    let art = unsafe { MPMediaItemArtwork::initWithBoundsSize_requestHandler(MPMediaItemArtwork::alloc(), size, &block) };
    Some(art)
}

#[cfg(test)]
mod tests {
    use super::wait_for;
    use std::time::Duration;

    #[test]
    fn paused_without_a_pending_cover_sleeps_long() {
        assert_eq!(wait_for(true, true), Duration::from_millis(1500));
        assert_eq!(wait_for(false, true), Duration::from_millis(500));
        assert_eq!(wait_for(false, false), Duration::from_secs(10));
    }
}
