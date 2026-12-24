//! MPRIS на Linux: медиаклавиши, плеер в панели GNOME и KDE, playerctl. Сервер D-Bus живёт
//! в своём потоке на однопоточном исполнителе: `mpris_server::Player` не Send. Состояние,
//! как и у статуса Discord, он берёт у плеера сам, а команды отдаёт в поток интерфейса.

use yamusic_core::api::Track;
use yamusic_core::config::log;
use yamusic_core::player::{Player, Repeat, Shared};
use async_io::Timer;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player as Server, Time, TrackId};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

/// Команда от системы. Время — в секундах.
pub enum Event {
    PlayPause,
    Play,
    Pause,
    Next,
    Prev,
    Seek(f32),
    SeekBy(f32),
    Volume(f32),
    /// Повтор: выключен, весь список, один трек.
    Repeat(Repeat),
    /// Перемешивание очереди.
    Shuffle(bool),
    Raise,
    Quit,
}

/// Поднять сервер. Без сессионной шины D-Bus (WSL, голый оконный менеджер) приложение
/// просто работает без MPRIS, причина остаётся в логе.
pub fn spawn(player: Player, on_event: impl Fn(Event) + Send + 'static) {
    let started = std::thread::Builder::new().name("mpris".into()).spawn(move || {
        if let Err(e) = async_io::block_on(run(player, on_event)) {
            log(format!("MPRIS: {e}"));
        }
    });
    if let Err(e) = started {
        log(format!("MPRIS: поток не запустился: {e}"));
    }
}

async fn run(player: Player, on_event: impl Fn(Event) + 'static) -> mpris_server::zbus::Result<()> {
    let server = Server::builder("yamusic_rs")
        .identity(env!("APP_NAME"))
        .desktop_entry("yamusic-rs")
        .can_raise(true)
        .can_quit(true)
        .can_play(true)
        .can_pause(true)
        .can_seek(true)
        .build()
        .await?;

    let on_event = Rc::new(on_event);
    let send = |e: fn() -> Event| {
        let f = on_event.clone();
        move |_: &Server| f(e())
    };
    server.connect_play_pause(send(|| Event::PlayPause));
    server.connect_play(send(|| Event::Play));
    server.connect_pause(send(|| Event::Pause));
    server.connect_stop(send(|| Event::Pause));
    server.connect_next(send(|| Event::Next));
    server.connect_previous(send(|| Event::Prev));
    server.connect_raise(send(|| Event::Raise));
    server.connect_quit(send(|| Event::Quit));
    let f = on_event.clone();
    server.connect_seek(move |_, offset| f(Event::SeekBy(secs(offset))));
    let f = on_event.clone();
    server.connect_set_position(move |_, _, pos| f(Event::Seek(secs(pos))));
    let f = on_event.clone();
    server.connect_set_volume(move |_, v| f(Event::Volume(v.clamp(0.0, 1.0) as f32)));
    let f = on_event.clone();
    server.connect_set_loop_status(move |_, status| f(Event::Repeat(repeat_of(status))));
    let f = on_event.clone();
    server.connect_set_shuffle(move |_, on| f(Event::Shuffle(on)));

    futures_lite::future::or(server.run(), follow(&server, &player)).await;
    Ok(())
}

/// Будильник из потоков в async-цикл без новых зависимостей: `wake` из любого потока,
/// `wait` в исполнителе zbus. Флаг «разбудили» не теряется, если `wake` случился до `wait`.
struct Wake {
    state: Mutex<(bool, Option<Waker>)>,
}

impl Wake {
    fn wake(&self) {
        let mut st = self.state.lock().unwrap();
        st.0 = true;
        if let Some(w) = st.1.take() {
            w.wake();
        }
    }

    async fn wait(&self) {
        std::future::poll_fn(|cx| {
            let mut st = self.state.lock().unwrap();
            if std::mem::take(&mut st.0) {
                Poll::Ready(())
            } else {
                st.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

/// Что цикл берёт у плеера за один заход под замком (трек клонируется только при смене).
struct Snap {
    id: Option<String>,
    /// Трек сменился с прошлого захода: сам трек (или его отсутствие).
    changed: Option<Option<Track>>,
    status: PlaybackStatus,
    playing: bool,
    volume: f32,
    repeat: Repeat,
    shuffle: bool,
    position: f32,
    duration: f32,
}

/// Переносит состояние плеера в свойства MPRIS по событию (`Player::wait_change` в отдельном
/// потоке будит цикл), а не по таймеру. Сигналы об изменениях сервер шлёт сам, но только когда
/// значение действительно поменялось.
async fn follow(server: &Server, player: &Player) {
    let wake = Arc::new(Wake { state: Mutex::new((false, None)) });
    {
        // Мост Condvar → async: поток живёт, пока жив цикл (счётчик Arc), и будит его на каждое изменение.
        let wake = wake.clone();
        let player = player.clone();
        let _ = std::thread::Builder::new().name("mpris-wake".into()).spawn(move || {
            let mut seen = player.revision();
            while Arc::strong_count(&wake) > 1 {
                let now = player.wait_change(seen, Duration::from_secs(10));
                if now != seen {
                    seen = now;
                    wake.wake();
                }
            }
        });
    }
    let mut track: Option<String> = None;
    // Обложка текущего трека: (id трека, канал из потока загрузки). Качаем в фоне,
    // чтобы сеть не задерживала метаданные и обработку D-Bus.
    let mut art: Option<(String, mpsc::Receiver<Option<Vec<u8>>>)> = None;
    // Где была позиция при прошлой проверке: скачок больше пары секунд — это перемотка,
    // о ней клиентам нужно сообщить сигналом Seeked.
    let mut last: Option<(Instant, f32)> = None;
    loop {
        let s = player.with_state(|s| {
            let id = s.track.as_ref().map(|t| t.id.clone());
            let changed = if id != track { Some(s.track.clone()) } else { None };
            Snap { id, changed, status: status(s), playing: s.playing, volume: s.volume, repeat: s.repeat, shuffle: s.shuffle, position: s.position, duration: s.duration }
        });
        if let Some(cur) = s.changed {
            // Сначала метаданные без обложки: контроллер не ждёт сеть.
            let metadata = cur.as_ref().map_or_else(Metadata::new, |t| metadata(t, s.duration, None));
            let has = cur.is_some();
            let _ = server.set_metadata(metadata).await;
            let _ = server.set_can_go_next(has).await;
            let _ = server.set_can_go_previous(has).await;
            art = match cur {
                Some(t) if t.cover_url(400).is_some() => {
                    let art_id = t.id.clone();
                    let (tx, rx) = mpsc::channel();
                    let wake = wake.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(cover_file(&t));
                        wake.wake();
                    });
                    Some((art_id, rx))
                }
                _ => None,
            };
            track = s.id.clone();
            last = None;
        }
        // Обложка скачалась — публикуем метаданные ещё раз, если трек не сменился.
        if let Some((id, rx)) = art.take() {
            match rx.try_recv() {
                Ok(found) => {
                    if let Some(t) = player.with_state(|st| st.track.clone()).filter(|t| t.id == id) {
                        // Пишем файл только здесь: опоздавшая загрузка прошлого трека стёрла бы обложку текущего.
                        let path = found.and_then(|b| save_cover(&yamusic_core::config::cache_dir(), &t.id, &b));
                        let _ = server.set_metadata(metadata(&t, s.duration, path.as_deref())).await;
                    }
                }
                Err(TryRecvError::Empty) => art = Some((id, rx)),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        let _ = server.set_playback_status(s.status).await;
        let _ = server.set_volume(f64::from(s.volume)).await;
        // Свойства меняются только когда поменялось значение — сервер сам сравнивает.
        let _ = server.set_loop_status(loop_status(s.repeat)).await;
        let _ = server.set_shuffle(s.shuffle).await;
        // Position в mpris-server хранится в Cell и отдаётся по Get как есть (вычислять по запросу
        // нельзя без своей реализации интерфейса), поэтому пока играет, освежаем её раз в секунду:
        // это запись в Cell без трафика D-Bus. Сигнала об изменении у Position нет.
        server.set_position(time(s.position));
        let expected = last.map(|(at, pos)| if s.playing { pos + at.elapsed().as_secs_f32() } else { pos });
        if expected.is_some_and(|e| (e - s.position).abs() > 2.0) {
            let _ = server.seeked(time(s.position)).await;
        }
        last = Some((Instant::now(), s.position));
        // Ждём события; на игре дополнительно просыпаемся раз в секунду ради Position.
        // На паузе позиция стоит, её сдвигает только перемотка, а она будит через ревизию.
        if s.playing {
            futures_lite::future::or(wake.wait(), async {
                Timer::after(Duration::from_secs(1)).await;
            })
            .await;
        } else {
            wake.wait().await;
        }
    }
}

fn status(s: &Shared) -> PlaybackStatus {
    match (&s.track, s.playing) {
        (None, _) => PlaybackStatus::Stopped,
        (Some(_), true) => PlaybackStatus::Playing,
        (Some(_), false) => PlaybackStatus::Paused,
    }
}

fn metadata(t: &Track, duration: f32, art: Option<&Path>) -> Metadata {
    let title = if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) };
    let mut b = Metadata::builder().trackid(track_id(&t.id)).title(title).artist([t.artists.clone()]);
    if !t.album_title.is_empty() {
        b = b.album(t.album_title.clone());
    }
    if duration > 0.0 {
        b = b.length(time(duration));
    } else if t.duration_ms > 0 {
        b = b.length(Time::from_millis(t.duration_ms as i64));
    }
    if let Some(uri) = art.and_then(art_uri) {
        b = b.art_url(uri);
    }
    b.build()
}

/// Путь объекта D-Bus для трека: в нём допустимы только буквы, цифры и `_`.
fn track_id(id: &str) -> TrackId {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    TrackId::try_from(format!("/io/github/spolzermod/yamusic_rs/track/t{safe}")).unwrap_or(TrackId::NO_TRACK)
}

/// Повтор плеера → свойство MPRIS.
fn loop_status(repeat: Repeat) -> LoopStatus {
    match repeat {
        Repeat::Off => LoopStatus::None,
        Repeat::All => LoopStatus::Playlist,
        Repeat::One => LoopStatus::Track,
    }
}

/// Свойство MPRIS → повтор плеера.
fn repeat_of(status: LoopStatus) -> Repeat {
    match status {
        LoopStatus::None => Repeat::Off,
        LoopStatus::Playlist => Repeat::All,
        LoopStatus::Track => Repeat::One,
    }
}

/// Скачать обложку для контроллеров.
fn cover_file(t: &Track) -> Option<Vec<u8>> {
    let url = t.cover_url(400)?;
    let bytes = yamusic_core::net::http()
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .ok()?;
    Some(bytes.to_vec())
}

/// GNOME показывает `mpris:artUrl` только из `file://`, https-ссылку он не скачивает.
/// Кладём картинку в кэш приложения, перезаписывая файл.
fn save_cover(dir: &Path, id: &str, bytes: &[u8]) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    // Имя с id трека: контроллеры кэшируют картинку по адресу, и при том же имени
    // новая обложка могла не обновиться. Старые файлы убираем, чтобы кэш не рос.
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("mpris-cover") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let path = dir.join(format!("mpris-cover-{safe}"));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// `file://`-адрес для MPRIS: контроллеры ждут корректный URI (с экранированием), а не путь.
fn art_uri(path: &Path) -> Option<String> {
    reqwest::Url::from_file_path(path).ok().map(|u| u.to_string())
}

fn time(secs: f32) -> Time {
    Time::from_micros((secs.max(0.0) * 1_000_000.0) as i64)
}

fn secs(t: Time) -> f32 {
    t.as_micros() as f32 / 1_000_000.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn loop_status_round_trip() {
        use yamusic_core::player::Repeat;
        use mpris_server::LoopStatus;
        for r in [Repeat::Off, Repeat::All, Repeat::One] {
            assert_eq!(super::repeat_of(super::loop_status(r)), r);
        }
        for st in [LoopStatus::None, LoopStatus::Playlist, LoopStatus::Track] {
            assert_eq!(super::loop_status(super::repeat_of(st)), st);
        }
    }

    #[test]
    fn art_uri_is_file_scheme() {
        let uri = super::art_uri(std::path::Path::new("/tmp/cover art.png")).expect("uri");
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(!uri.contains(' '), "{uri}");
    }

    #[test]
    fn only_the_last_saved_cover_stays() {
        let dir = std::env::temp_dir().join(format!("yamusic-rs-cover-{}", std::process::id()));
        let first = super::save_cover(&dir, "1", b"a").unwrap();
        let second = super::save_cover(&dir, "2:3", b"b").unwrap();
        assert!(!first.exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"b");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn track_id() {
        let ok = |id: &str| super::track_id(id) != mpris_server::TrackId::NO_TRACK;
        assert!(ok("12345"));
        assert!(ok("12345:678"));
        assert!(ok(""));
    }
}
