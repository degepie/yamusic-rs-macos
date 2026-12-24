use super::*;
use super::loading::load_track;
use crate::player::queue::ListPlay;
use crate::player::remote::{Event, Link};
use crate::player::{After, Player, RemoteLink};
use std::collections::VecDeque;
use std::io::Cursor;

#[test]
fn failed_download_does_not_finish_or_repeat_the_track() {
    for repeat in [Repeat::Off, Repeat::One] {
        let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        engine.q.repeat = repeat;
        engine.q.current = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "track"}));
        engine.current_buf = Some(Buf::failed_for_test());
        engine.loaded = true;
        engine.finish_track();
        assert_eq!(engine.errors_in_row, 1);
        assert!(engine.q.history.is_empty());
        assert!(engine.sh().error.as_ref().unwrap().0.contains("загрузка прервалась"));
    }
}

#[test]
fn play_retries_the_track_that_failed_to_load() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    e.q.current = Some(t(1));
    e.q.queue = (2..=9).map(t).collect();
    e.paused = false;
    for _ in 0..5 {
        e.on_load_error("сеть".into());
    }
    assert!(e.standing() && !e.paused && !e.sh().loading);
    let gen = e.gen;
    e.cmd(Cmd::Resume);
    assert!(e.gen > gen && e.sh().loading && !e.paused);
    assert_eq!(e.errors_in_row, 0);
}

#[test]
fn after_failed_loads_a_new_wave_does_not_bring_the_old_track_back() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    e.q.current = Some(t(1));
    e.q.queue = (2..=9).map(t).collect();
    e.paused = false;
    for _ in 0..5 {
        e.on_load_error("сеть".into());
    }
    assert!(e.standing() && !e.paused && !e.sh().loading);
    let gen = e.gen;
    e.cmd(Cmd::Wave(Source::Wave));
    e.cmd(Cmd::Resume);
    assert_eq!(e.gen, gen);
    assert!(!e.standing());
    // Первая попытка сорвалась, порция пришла по повтору (replace = false): волна всё равно играет.
    let tracks = vec![crate::api::parse_track(&serde_json::json!({"id": 50, "title": "w"})).unwrap()];
    e.on_batch(crate::api::Batch { tracks, liked: Vec::new(), batch_id: String::new(), session: String::new(), seeds: Vec::new() }, false);
    assert_eq!(e.q.current.as_ref().map(|t| t.id.as_str()), Some("50"));
    assert!(e.sh().loading);
}

#[test]
fn after_failed_loads_next_plays_without_an_extra_play() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    e.q.current = Some(t(1));
    e.q.history.push(t(100));
    e.q.queue = (2..=9).map(t).collect();
    e.paused = false;
    for _ in 0..5 {
        e.on_load_error("сеть".into());
    }
    assert!(e.standing() && !e.paused && !e.sh().loading);
    e.cmd(Cmd::Prev);
    assert!(!e.standing() && e.sh().loading, "назад");
    e.errors_in_row = 4;
    e.on_load_error("сеть".into());
    assert!(e.standing());
    e.cmd(Cmd::Next);
    assert!(!e.standing() && e.sh().loading, "дальше");
    // Остановил человек: после неудачи «Дальше» остаётся на паузе.
    e.paused = true;
    e.errors_in_row = 4;
    e.on_load_error("сеть".into());
    e.cmd(Cmd::Next);
    assert!(e.paused);
}

#[test]
fn excellent_quality_opens_flac_and_falls_back_to_playable_mp3() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    for (codec, valid_audio, expected) in [("flac-mp4", true, "FLAC"), ("mp3", true, "MP3"), ("flac-mp4", false, "MP3")] {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let api = Api::local_server(base.clone());
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                let (mut client, _) = server.accept().unwrap();
                let mut reader = BufReader::new(&client);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = if path.starts_with("/get-file-info?") {
                    let (format, file) = if path.contains("quality=lossless") { (codec, "first") } else { ("mp3", "lossy") };
                    serde_json::json!({"result": {"downloadInfo": {"codec": format, "url": format!("{base}/{file}")}}})
                        .to_string()
                        .into_bytes()
                } else if path.starts_with("/tracks/7/download-info") {
                    br#"{"result":[]}"#.to_vec()
                } else if path == "/first" && valid_audio {
                    include_bytes!("../../../tests/fixtures/flac24.m4a").to_vec()
                } else {
                    assert!(matches!(path.as_str(), "/first" | "/lossy"));
                    include_bytes!("../../../tests/fixtures/silence.mp3").to_vec()
                };
                write!(client, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                client.write_all(&body).unwrap();
                let done = path == "/lossy" || (path == "/first" && expected == "FLAC");
                requests.push(path);
                if done {
                    return requests;
                }
            }
        });
        let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "track"})).unwrap();
        let (_, mut decoder, label) = load_track(&api, &track, 0).unwrap();
        assert_eq!(label, expected);
        assert!(decoder.next().is_some());
        let requests = worker.join().unwrap();
        assert!(requests[0].contains("quality=lossless"));
        assert_eq!(requests.iter().any(|p| p.contains("download-info")), expected == "MP3");
    }
}

#[test]
fn superseded_prefetch_starts_a_new_worker() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut engine = Engine::new(tx, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    engine.api = Some(Api::local_server(format!("http://{}", server.local_addr().unwrap())));
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "track"})).unwrap();
    let key = PrefetchKey::current(&track.id);
    engine.prefetching = Some(PrefetchKey { id: key.id.clone(), quality: key.quality.wrapping_add(1) });
    engine.q.queue.push_back(track);
    engine.sh().duration = 10.0;
    engine.prefetch_next();
    assert!(engine.prefetching.as_ref() == Some(&key));
    let worker = thread::spawn(move || {
        let (mut client, _) = server.accept().unwrap();
        let mut reader = BufReader::new(&client);
        let mut path = String::new();
        reader.read_line(&mut path).unwrap();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                break;
            }
        }
        write!(client, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        path
    });
    let msg = rx.recv_timeout(Duration::from_secs(10)).expect("нет результата новой предзагрузки");
    assert!(matches!(msg, Msg::Prefetch { key: ref got, .. } if *got == key));
    let path = worker.join().unwrap();
    if key.quality == 0 {
        assert!(path.contains("quality=lossless"));
    } else {
        assert!(path.contains("/tracks/7/download-info"));
    }
}

#[test]
fn changing_quality_discards_ready_and_inflight_prefetch() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "track"})).unwrap();
    let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
    let audio = || (buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into());
    let mut key = PrefetchKey::current(&track.id);
    key.quality = key.quality.wrapping_add(1);
    engine.q.queue.push_back(track.clone());
    engine.q.current = Some(track);
    engine.prefetch = Some((key.clone(), audio()));
    engine.loaded = true;
    engine.paused = false;
    engine.crossfade = Duration::from_secs(1);
    engine.sh().duration = 10.0;
    engine.held_pos = Some(9.5);
    assert!(!engine.crossfade_due(), "кроссфейд принял трек в прежнем качестве");
    engine.start_current();
    assert!(engine.prefetch.is_none() && engine.current_buf.is_none() && engine.sh().error.is_none(), "устаревший трек передан в плеер");
    engine.prefetching = Some(key.clone());
    engine.handle(Msg::Prefetch { request: engine.prefetch_request.wrapping_sub(1), key: key.clone(), res: Ok(audio()) });
    assert!(engine.prefetching.is_some() && engine.prefetch.is_none());
    engine.handle(Msg::Prefetch { request: engine.prefetch_request, key, res: Ok(audio()) });
    assert!(engine.prefetching.is_none() && engine.prefetch.is_none() && engine.current_buf.is_none());
}

#[test]
fn login_retries_after_network_error() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.api = Some(Api::new(""));
    e.handle(Msg::Account(0, Err("сеть: operation timed out".into())));
    assert!(matches!(e.sh().status, Status::Failed(_)));
    assert!(e.api.is_some());
    let (at, n) = e.account_retry.expect("повтор назначен");
    assert_eq!(n, 1);
    assert!(at > Instant::now() + Duration::from_millis(1500));
    e.handle(Msg::Account(0, Err("сеть: connection refused".into())));
    assert_eq!(e.sh().status, Status::Connecting);
    assert_eq!(e.account_retry.map(|(_, n)| n), Some(2));
    e.handle(Msg::Account(0, Err("HTTP 502 Bad Gateway: <html>".into())));
    assert!(e.api.is_some());
    assert_eq!(e.account_retry.map(|(_, n)| n), Some(3));
    e.handle(Msg::Account(0, Err("нет доступа (HTTP 401) — токен не подошёл или истёк.".into())));
    assert!(e.account_retry.is_none() && e.api.is_none());
    assert_eq!(account_retry_delay(1), Duration::from_secs(2));
    assert_eq!(account_retry_delay(5), Duration::from_secs(30));
    assert_eq!(account_retry_delay(9), Duration::from_secs(60));
}

#[test]
fn account_answer_that_arrives_after_logout_is_dropped() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.cmd(Cmd::Logout);
    let acc = crate::api::Account { uid: "old".into(), login: "old".into(), has_plus: false };
    e.handle(Msg::Account(0, Ok(acc)));
    assert_eq!(e.sh().status, Status::LoggedOut);
    assert!(e.uid.is_empty());
}

#[test]
fn wave_skip_keeps_tracks_returned_by_back() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| {
        let mut t = crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
        t.batch_id = "b".into();
        t
    };
    e.wave.session = "s".into();
    e.q.queue = VecDeque::from([t(2), t(3), t(9)]);
    e.q.returned = 2;
    e.play_from_queue();
    e.refresh_wave();
    assert_eq!(e.q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["3"]);
}

#[test]
fn enqueued_list_keeps_its_order() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    let ids = |e: &Engine| e.q.queue.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    e.q.queue.push_back(t(1));
    e.cmd(Cmd::Enqueue { tracks: vec![t(2), t(3)], next: true });
    assert_eq!(ids(&e), ["2", "3", "1"]);
    e.cmd(Cmd::Enqueue { tracks: vec![t(4), t(5)], next: false });
    assert_eq!(ids(&e), ["2", "3", "1", "4", "5"]);
}

#[test]
fn closing_while_restored_track_loads_keeps_ynison_position() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track", "durationMs": 120000})).unwrap();
    engine.apply_resume(Resume { source: Source::Wave, tracks: vec![track], index: 0, position: 37.5 });
    assert!(!engine.loaded);
    let now = engine.ynison_now().unwrap();
    assert_eq!(now.progress_ms, 37_500);
}

#[test]
fn seek_keeps_latest_position_until_audio_acknowledges_it() {
    let (tx, rx) = mpsc::channel();
    let mut e = Engine::new(tx.clone(), Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let player = Player { tx, shared: e.shared.clone(), likes: e.likes.clone(), dislikes: e.dislikes.clone(), changes: Default::default(), eq: e.eq.clone() };
    e.loaded = true;
    e.held_pos = Some(10.0);
    e.sh().track = crate::api::parse_track(&serde_json::json!({"id": 1, "title": "seek"}));
    e.sh().duration = 100.0;

    for seconds in [80.0, 20.0] {
        assert_eq!(player.seek(seconds), Some(seconds));
        e.sync();
        assert_eq!(player.state().position, seconds);
    }
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(e.held_pos, Some(10.0));
    assert_eq!(player.state().position, 20.0);
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(e.held_pos, Some(20.0));
    e.held_pos = Some(21.0);
    e.sync();
    assert_eq!(player.state().position, 21.0);

    player.seek(90.0);
    e.gen += 1;
    e.held_pos = Some(0.0);
    e.handle(rx.recv().unwrap());
    e.sync();
    assert_eq!(player.state().position, 0.0);
}

#[test]
fn dislike_survives_an_earlier_like_reply() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track"})).unwrap();
    e.q.current = Some(track.clone());
    e.toggle_like(track, None);
    e.cmd(Cmd::Dislike(None));
    e.handle(Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq: 1, kind: Reaction::Like, remove: false, result: Ok(()) });
    assert!(!e.likes.lock().unwrap().contains("7"));
    assert!(e.dislikes.lock().unwrap().contains("7"));
    e.handle(Msg::Likes("account".into(), Ok(vec!["7".into()])));
    assert!(!e.likes.lock().unwrap().contains("7"));
    e.handle(Msg::ReactionFinished {
        uid: "account".into(),
        id: "7".into(),
        seq: 2,
        kind: Reaction::Dislike,
        remove: false,
        result: Err("offline".into()),
    });
    assert!(e.likes.lock().unwrap().contains("7"));
    assert!(!e.dislikes.lock().unwrap().contains("7"));
}

#[test]
fn queued_likes_keep_the_last_saved_state_on_error() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let (bg, _jobs) = mpsc::channel();
    e.bg = bg;
    e.api = Some(Api::new(""));
    e.uid = "account".into();
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track"})).unwrap();
    let reply = |seq, remove, result| Msg::ReactionFinished { uid: "account".into(), id: "7".into(), seq, kind: Reaction::Like, remove, result };
    e.toggle_like(track.clone(), None);
    e.toggle_like(track.clone(), None);
    e.handle(reply(1, false, Ok(())));
    assert!(!e.likes.lock().unwrap().contains("7"));
    e.handle(reply(2, true, Err("offline".into())));
    assert!(e.likes.lock().unwrap().contains("7"));
    e.toggle_like(track, None);
    e.handle(reply(3, true, Ok(())));
    e.handle(Msg::Likes("account".into(), Ok(vec!["7".into(), "9".into()])));
    let likes = e.likes.lock().unwrap();
    assert!(!likes.contains("7"));
    assert!(likes.contains("9"));
}

/// `ALLOW_EXPLICIT` общий на весь процесс: тесты, которые его меняют, идут по очереди.
static EXPLICIT: Mutex<()> = Mutex::new(());

#[test]
fn explicit_filter_survives_repeat_and_previous() {
    let _flag = EXPLICIT.lock().unwrap_or_else(|e| e.into_inner());
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let blocked = crate::api::parse_track(&serde_json::json!({"id":1,"title":"E","explicit":true})).unwrap();
    let allowed = crate::api::parse_track(&serde_json::json!({"id":2,"title":"A"})).unwrap();
    let previous = crate::api::ALLOW_EXPLICIT.swap(false, std::sync::atomic::Ordering::Relaxed);
    engine.q.list = Some(ListPlay { deferred: VecDeque::new(), all: vec![blocked.clone(), allowed.clone()], after: After::Loop });
    engine.q.repeat = Repeat::All;
    engine.play_from_queue();
    let repeated = engine.q.current.take().map(|t| t.id);
    engine.q.history = vec![allowed, blocked];
    engine.prev();
    let previous_track = engine.q.current.take().unwrap().id;
    let explicit = engine.q.list.as_ref().unwrap().all[0].clone();
    engine.q.list.as_mut().unwrap().all = vec![explicit.clone()];
    engine.q.list.as_mut().unwrap().after = After::Wave(Source::Wave);
    engine.q.repeat = Repeat::Off;
    engine.q.queue = VecDeque::from([explicit]);
    engine.play_from_queue();
    engine.set_allow_explicit(true);
    engine.cmd(Cmd::PlayPause);
    let resumed = engine.q.current.take().map(|t| t.id);
    crate::api::ALLOW_EXPLICIT.store(false, std::sync::atomic::Ordering::Relaxed);
    let kept = engine.q.list.as_ref().unwrap().all[0].clone();
    let mut other = kept.clone();
    other.id = "3".into();
    engine.q.current = Some(kept.clone());
    engine.cmd(Cmd::PlayList { source: Source::Wave, tracks: vec![other, kept], start: 1, after: After::Loop });
    let still = engine.q.current.as_ref().map(|t| t.id.clone());
    let told = engine.sh().error.is_some();
    crate::api::ALLOW_EXPLICIT.store(previous, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(still.as_deref(), Some("1"));
    assert!(told);
    assert_eq!(resumed.as_deref(), Some("1"));
    assert_eq!(repeated.as_deref(), Some("2"));
    assert_eq!(previous_track, "2");
}

#[test]
fn wave_drops_list_repeat_and_keeps_track_repeat() {
    let mut engine = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    engine.q.repeat = Repeat::All;
    engine.cmd(Cmd::Wave(Source::Wave));
    let after_list = engine.q.repeat;
    engine.cmd(Cmd::Repeat(Repeat::One));
    engine.cmd(Cmd::Wave(Source::Seed { station: "activity:road-trip".into(), header: String::new(), title: String::new() }));
    assert_eq!(after_list, Repeat::Off);
    assert_eq!(engine.q.repeat, Repeat::One);
}

/// Сетевой тест: ссылка на поток → скачивание → декодирование (без токена — 30-сек превью).
#[test]
#[ignore]
fn stream_and_decode() {
    let api = Api::new("");
    let link = api.stream_url("57703", 0).expect("stream url");
    let bytes = api.fetch_bytes(&link.url).expect("download");
    assert!(bytes.len() > 50_000);
    let dec = Decoded::open(Cursor::new(bytes)).expect("decode");
    let samples = dec.take(44100).count();
    assert!(samples > 1000);
}

#[test]
fn release_keeps_position_for_seek_and_resume() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.loaded = true;
    e.held_pos = Some(12.0);
    e.release_output();
    assert!(e.audio.is_none());
    assert_eq!(e.held_pos, Some(12.0));
    e.handle(Msg::Cmd(Cmd::Seek(30.0)));
    assert!(e.audio.is_none());
    assert_eq!(e.held_pos, Some(30.0));
}

#[test]
fn play_before_ynison_answer_starts_the_restored_track() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track", "durationMs": 120000})).unwrap();
    e.resume_pending = true;
    e.cmd(Cmd::Resume);
    assert!(!e.paused);
    assert!(e.q.current.is_none());
    e.handle(Msg::Resume(0, Ok(Some(Resume { source: Source::Wave, tracks: vec![track], index: 0, position: 37.5 }))));
    assert_eq!(e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"));
    assert!(!e.paused);
    assert!(!e.resume_pending);
}

#[test]
fn ynison_answer_before_login_waits_for_it() {
    let engine = || {
        let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        // Как после `Cmd::Login`, только без запросов в сеть.
        e.api = Some(Api::new(""));
        e.resume_pending = true;
        e.early_resume = Some(None);
        let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track"})).unwrap();
        e.handle(Msg::Resume(0, Ok(Some(Resume { source: Source::Wave, tracks: vec![track], index: 0, position: 37.5 }))));
        assert!(e.q.current.is_none() && e.resume_pending, "входа ещё нет");
        e
    };

    let mut e = engine();
    // Дальше трек стал бы скачиваться.
    e.api = None;
    e.handle(Msg::Account(0, Ok(crate::api::Account { uid: "1".into(), login: "u".into(), has_plus: true })));
    assert_eq!(e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"));
    assert!(e.early_resume.is_none() && !e.resume_pending);

    let mut e = engine();
    e.handle(Msg::Account(0, Err("сеть: operation timed out".into())));
    assert!(e.early_resume.is_none() && !e.resume_pending, "после неудачи спросим заново");
    e.handle(Msg::Resume(0, Ok(None)));
    assert!(e.q.current.is_none() && !e.wave.fetching, "прежний ответ не принимается");
}

/// Пульт: движок со «связью» в виде канала. Что ушло бы в сокет — в `sent`, фоновые задачи (`/plays`, фидбек) — в `jobs`.
struct Rig {
    e: Engine,
    sent: mpsc::Receiver<serde_json::Value>,
    jobs: mpsc::Receiver<Job>,
}

impl Rig {
    fn new() -> Rig {
        let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        let (bg, jobs) = mpsc::channel();
        e.bg = bg;
        e.api = Some(Api::new(""));
        e.uid = "account".into();
        let (link, sent) = Link::detached(1);
        e.link = Some(link);
        e.link_seq = 1;
        e.remote_id = "me-r".into();
        e.devices_open = true;
        let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Local", "durationMs": 100_000})).unwrap();
        e.q.current = Some(track.clone());
        e.wave.begin_listen(&e.q.source, "account", &track, true, false);
        Rig { e, sent, jobs }
    }

    fn state(&mut self, active: Option<&str>, paused: bool) {
        let item = |id: &str| serde_json::json!({ "playable_id": id, "playable_type": "TRACK", "title": format!("t{id}") });
        let device = |id: &str, volume: f64, steps: u32, offline: bool| {
            serde_json::json!({
                "info": { "device_id": id, "title": format!("Устройство {id}"), "type": "IOS" },
                "capabilities": { "can_be_player": true, "volume_granularity": steps },
                "volume_info": { "volume": volume },
                "is_offline": offline,
            })
        };
        let mut devices = vec![device("me-r", 0.0, 0, false), device("phone", 0.5, 20, false), device("tv", 0.1, 0, true)];
        if active == Some("gone") {
            devices.remove(1);
        }
        let state = serde_json::json!({
            "player_state": {
                "status": { "paused": paused, "progress_ms": 10_000, "duration_ms": 200_000, "playback_speed": 1.0 },
                "player_queue": {
                    "entity_type": "PLAYLIST", "entity_id": "1:2", "current_playable_index": 1,
                    "playable_list": [item("1"), item("2"), item("3"), item("4")],
                },
            },
            "devices": devices,
            "active_device_id_optional": active,
        });
        let st = crate::api::ynison::parse_state(&state, &["me-r"]).unwrap();
        self.e.handle(Msg::Remote { link: 1, event: Event::State(Box::new(st)) });
    }

    fn cmd(&mut self, c: Cmd) {
        self.e.handle(Msg::Cmd(c));
    }

    fn drain(&self) -> Vec<serde_json::Value> {
        self.sent.try_iter().collect()
    }

    /// Устройство «phone» играет, мы им управляем.
    fn controlling() -> Rig {
        let mut r = Rig::new();
        r.state(Some("phone"), false);
        r.cmd(Cmd::PlayOn(Some("phone".into())));
        r.e.sync();
        assert!(r.e.remote.is_some());
        r
    }
}

fn action(msg: &serde_json::Value) -> &str {
    ["update_active_device", "update_playing_status", "update_player_state", "update_volume_info"]
        .into_iter()
        .find(|k| msg.get(*k).is_some())
        .expect("неизвестное сообщение")
}

#[test]
fn device_list_follows_the_open_list_and_ignores_foreign_links() {
    let mut r = Rig::new();
    r.e.handle(Msg::Remote { link: 99, event: Event::Offline });
    assert_eq!(r.e.sh().remote_link, RemoteLink::Off, "чужое соединение не слушаем");
    r.state(None, true);
    {
        let s = r.e.sh();
        assert_eq!(s.remote_link, RemoteLink::Online);
        let names: Vec<_> = s.devices.iter().map(|d| d.title.as_str()).collect();
        assert_eq!(names, ["Устройство phone", "Устройство tv"], "себя в списке нет");
        assert!(s.remote.is_none());
    }
    r.e.handle(Msg::Remote { link: 1, event: Event::Offline });
    assert_eq!(r.e.sh().remote_link, RemoteLink::Retrying);
    r.cmd(Cmd::Devices(false));
    assert!(r.e.link.is_none() && r.e.snap.is_none(), "список закрыт — соединения нет");
    let s = r.e.sh();
    assert!(s.devices.is_empty() && s.remote_link == RemoteLink::Off);
}

#[test]
fn without_remote_control_commands_stay_local() {
    let mut r = Rig::new();
    r.state(Some("phone"), false);
    r.e.paused = false;
    r.cmd(Cmd::PlayPause);
    assert!(r.e.paused, "пауза применилась здесь");
    r.cmd(Cmd::Next);
    assert!(r.drain().is_empty(), "устройству ничего не ушло");
    assert!(r.jobs.try_recv().is_ok(), "локальный пропуск отчитался в /plays");
}

#[test]
fn taking_over_a_playing_device_keeps_its_queue_and_shows_its_track() {
    let mut r = Rig::new();
    r.state(Some("phone"), false);
    r.e.paused = false;
    r.e.volume = 0.6;
    r.cmd(Cmd::PlayOn(Some("phone".into())));
    assert!(r.drain().is_empty(), "очередь устройства не трогаем");
    assert!(r.e.paused, "здесь звук остановлен");
    r.e.snap.as_mut().unwrap().at -= Duration::from_secs(5);
    r.e.sync();
    let s = r.e.sh().clone();
    assert_eq!(s.remote, Some(crate::player::RemoteDevice { id: "phone".into(), title: "Устройство phone".into() }));
    assert_eq!(s.track.as_ref().map(|t| t.title.as_str()), Some("t2"), "до ответа API — название из очереди");
    assert!(s.playing && !s.paused && !s.loading);
    assert!((s.position - 15.0).abs() < 0.5, "позиция досчитана от получения: {}", s.position);
    assert_eq!(s.duration, 200.0);
    assert_eq!(s.volume, 0.5);
    assert_eq!(s.upcoming.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["3", "4"]);
    assert_eq!(r.e.volume, 0.6, "громкость приложения не тронута");
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"), "локальный трек остался");
    drop(s);
    r.cmd(Cmd::Devices(false));
    assert!(r.e.link.is_some(), "пока управляем, соединение держится");
}

#[test]
fn handing_over_the_local_queue_pauses_here_and_waits_for_the_device() {
    let mut r = Rig::new();
    r.state(None, true);
    r.e.paused = false;
    r.e.loaded = true;
    r.cmd(Cmd::PlayOn(Some("phone".into())));
    assert!(r.e.paused);
    let msgs = r.drain();
    assert_eq!(msgs.iter().map(action).collect::<Vec<_>>(), ["update_player_state", "update_active_device", "update_playing_status"]);
    let queue = &msgs[0]["update_player_state"]["player_state"]["player_queue"];
    assert_eq!(queue["playable_list"][0]["playable_id"], "7");
    assert_eq!(msgs[1]["update_active_device"]["device_id_optional"], "phone");
    assert_eq!(msgs[2]["update_playing_status"]["playing_status"]["paused"], false);
    // Устройство ещё не стало активным: команды некуда слать, а Shared остаётся локальным.
    r.cmd(Cmd::Next);
    r.cmd(Cmd::Seek(5.0));
    assert!(r.drain().is_empty());
    r.e.sync();
    assert!(r.e.sh().track.as_ref().is_none_or(|t| t.id != "2"), "чужой трек до ответа не показываем");
    r.state(Some("phone"), false);
    r.e.sync();
    assert_eq!(r.e.sh().track.as_ref().map(|t| t.id.as_str()), Some("2"));
    assert!(r.e.remote.as_ref().is_some());
}

#[test]
fn silent_device_ends_remote_mode_after_the_wait() {
    let mut r = Rig::new();
    r.state(None, true);
    r.cmd(Cmd::PlayOn(Some("phone".into())));
    r.drain();
    assert!(r.e.remote_deadline().is_some());
    r.e.remote.as_mut().unwrap().expire();
    r.e.check_remote();
    assert!(r.e.remote.is_none() && r.e.paused);
    assert!(r.e.sh().error.as_ref().unwrap().0.contains("не ответило"));
}

#[test]
fn remote_commands_go_to_the_device_and_nothing_to_plays() {
    let mut r = Rig::controlling();
    r.cmd(Cmd::PlayPause);
    r.e.sync();
    assert!(r.e.sh().paused && !r.e.sh().playing, "пауза видна сразу, не после ответа");
    r.cmd(Cmd::Resume);
    r.cmd(Cmd::Resume);
    r.cmd(Cmd::Next);
    r.cmd(Cmd::Prev);
    r.cmd(Cmd::Seek(30.0));
    r.e.sync();
    assert!((r.e.sh().position - 30.0).abs() < 0.5);
    r.cmd(Cmd::Volume(0.83));
    r.cmd(Cmd::Jump(1));
    let msgs = r.drain();
    let kinds: Vec<_> = msgs.iter().map(action).collect();
    assert_eq!(
        kinds,
        ["update_playing_status", "update_playing_status", "update_player_state", "update_playing_status", "update_playing_status", "update_volume_info", "update_player_state"],
        "лишний Resume ничего не шлёт, «назад» после 4 с — в начало трека"
    );
    assert_eq!(msgs[0]["update_playing_status"]["playing_status"]["paused"], true);
    assert_eq!(msgs[1]["update_playing_status"]["playing_status"]["paused"], false);
    assert_eq!(msgs[2]["update_player_state"]["player_state"]["player_queue"]["current_playable_index"], 2);
    assert_eq!(msgs[3]["update_playing_status"]["playing_status"]["progress_ms"], 0);
    assert_eq!(msgs[4]["update_playing_status"]["playing_status"]["progress_ms"], 30_000);
    assert_eq!((msgs[5]["update_volume_info"]["device_id"].clone(), msgs[5]["update_volume_info"]["volume_info"]["volume"].clone()), ("phone".into(), 0.85.into()));
    assert_eq!(msgs[6]["update_player_state"]["player_state"]["player_queue"]["current_playable_index"], 3);
    assert!(r.jobs.try_recv().is_err(), "ни /plays, ни фидбека волны, ни прогресса");
    assert!(r.e.paused && r.e.volume == 0.6 && r.e.audio.is_none());
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"));
    assert!(r.e.ynison_due.is_none());
    r.e.publish();
    assert!(r.jobs.try_recv().is_err(), "своё состояние не публикуем");
}

#[test]
fn queue_edges_do_not_move_the_device() {
    let mut r = Rig::controlling();
    r.cmd(Cmd::Jump(5));
    assert!(r.drain().is_empty(), "такой строки в очереди нет");
    r.e.snap.as_mut().unwrap().st.index = Some(3);
    r.cmd(Cmd::Next);
    assert!(r.drain().is_empty());
    assert!(r.e.sh().error.as_ref().unwrap().0.contains("ничего нет"));
    r.e.snap.as_mut().unwrap().st.index = Some(0);
    r.e.snap.as_mut().unwrap().st.progress_ms = 0;
    r.cmd(Cmd::Prev);
    let msgs = r.drain();
    assert_eq!(msgs.len(), 1, "перед первым треком «назад» — в начало");
    assert_eq!(msgs[0]["update_playing_status"]["playing_status"]["progress_ms"], 0);
}

#[test]
fn shuffle_repeat_and_enqueue_do_not_touch_the_local_queue_in_remote_mode() {
    let mut r = Rig::controlling();
    let (shuffle, queue) = (r.e.q.shuffle, r.e.q.queue.len());
    let t = crate::api::parse_track(&serde_json::json!({"id": 10, "title": "x", "durationMs": 60_000})).unwrap();
    r.cmd(Cmd::Shuffle(true));
    r.cmd(Cmd::Repeat(Repeat::All));
    r.cmd(Cmd::Enqueue { tracks: vec![t], next: true });
    assert!(r.drain().is_empty(), "устройству ничего не ушло");
    assert_eq!((r.e.q.shuffle, r.e.q.repeat, r.e.q.queue.len()), (shuffle, Repeat::Off, queue));
}

#[test]
fn a_new_list_replaces_the_queue_on_the_device() {
    let mut r = Rig::controlling();
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 60_000})).unwrap();
    let source = Source::List { kind: crate::player::ListKind::Album, id: "5".into(), title: "A".into() };
    r.cmd(Cmd::PlayList { source, tracks: vec![t(10), t(11), t(12)], start: 1, after: After::Loop });
    let msgs = r.drain();
    assert_eq!(msgs.len(), 1);
    let state = &msgs[0]["update_player_state"]["player_state"];
    assert_eq!((state["player_queue"]["entity_type"].clone(), state["player_queue"]["entity_id"].clone()), ("ALBUM".into(), "5".into()));
    assert_eq!(state["player_queue"]["current_playable_index"], 1);
    assert_eq!(state["player_queue"]["playable_list"].as_array().unwrap().len(), 3);
    assert_eq!(state["status"]["paused"], false);
    assert!(r.e.q.list.is_none() && r.e.q.queue.is_empty(), "локальная очередь не тронута");
}

#[test]
fn wave_is_started_here_and_the_device_is_stopped() {
    let mut r = Rig::controlling();
    r.cmd(Cmd::Wave(Source::Wave));
    let msgs = r.drain();
    assert_eq!(msgs.iter().map(action).collect::<Vec<_>>(), ["update_playing_status"]);
    assert_eq!(msgs[0]["update_playing_status"]["playing_status"]["paused"], true);
    assert!(r.e.remote.is_none() && r.e.sh().remote.is_none());
    assert!(!r.e.paused, "волна начинается здесь");
}

#[test]
fn losing_the_device_leaves_remote_mode_paused_here() {
    for (event, what) in [("gone", "пропало"), ("tv", "недоступно")] {
        let mut r = Rig::controlling();
        r.drain();
        if event == "gone" {
            r.state(Some("gone"), false);
        } else {
            r.cmd(Cmd::PlayOn(Some("tv".into())));
            assert!(r.e.sh().error.as_ref().unwrap().0.contains(what));
            assert!(r.e.remote.as_ref().is_some_and(|c| c.title() == "Устройство phone"), "в недоступное не переходим");
            continue;
        }
        assert!(r.e.remote.is_none());
        assert!(r.e.paused, "музыку самовольно не включаем");
        assert!(r.e.sh().error.as_ref().unwrap().0.contains(what));
        assert_eq!(r.e.sh().track.as_ref().map(|t| t.id.as_str()), Some("7"), "Shared снова про локальный трек");
        assert!(r.e.sh().remote.is_none() && r.e.sh().upcoming.is_empty());
    }
}

#[test]
fn another_client_taking_over_ends_remote_mode() {
    let mut r = Rig::controlling();
    r.state(Some("tv"), false);
    assert!(r.e.remote.is_none() && r.e.paused);
    assert!(r.e.sh().error.as_ref().unwrap().0.contains("больше не играет"));
}

#[test]
fn lost_connection_ends_remote_mode_and_closes_the_link() {
    let mut r = Rig::controlling();
    r.e.handle(Msg::Remote { link: 1, event: Event::Gone("Нет связи с устройствами".into()) });
    assert!(r.e.remote.is_none() && r.e.link.is_none() && !r.e.devices_open);
    assert!(r.e.paused);
    assert_eq!(r.e.sh().remote_link, RemoteLink::Off);
    assert_eq!(r.e.sh().error.as_ref().unwrap().0, "Нет связи с устройствами");
    r.cmd(Cmd::PlayPause);
    assert!(!r.e.paused, "команды снова локальные");
}

#[test]
fn offline_link_refuses_commands_instead_of_sending_stale_ones() {
    let mut r = Rig::controlling();
    r.e.handle(Msg::Remote { link: 1, event: Event::Offline });
    r.cmd(Cmd::Next);
    assert!(r.drain().is_empty());
    assert!(r.e.sh().error.as_ref().unwrap().0.contains("Нет связи"));
}

#[test]
fn leaving_while_controlling_keeps_the_device_playing() {
    let mut r = Rig::controlling();
    r.drain();
    let (done, wait) = mpsc::channel();
    r.cmd(Cmd::Leave(done));
    assert!(wait.try_recv().is_ok(), "на выход отвечаем сразу");
    assert!(r.drain().is_empty() && r.jobs.try_recv().is_err());
}

#[test]
fn handing_back_stops_the_device_and_continues_its_track_here() {
    let mut r = Rig::controlling();
    r.drain();
    r.e.api = None;
    r.cmd(Cmd::PlayOn(None));
    let msgs = r.drain();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["update_playing_status"]["playing_status"]["paused"], true);
    assert!(r.e.remote.is_none() && r.e.paused);
    assert_eq!(r.e.sh().track.as_ref().map(|t| t.id.as_str()), Some("7"));
    // Ответ с треками устройства: играет именно он, с того же места.
    let track = crate::api::parse_track(&serde_json::json!({"id": 2, "title": "tb", "durationMs": 200_000})).unwrap();
    r.e.handle(Msg::Handback(r.e.handback_request, Ok(Some(Resume { source: Source::Wave, tracks: vec![track], index: 0, position: 12.5 }))));
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("2"));
    assert!(!r.e.paused);
    assert_eq!(r.e.resume_at.as_ref().map(|(id, p)| (id.as_str(), *p)), Some(("2", 12.5)));
    assert!(!r.e.sh().resumed);
}

#[test]
fn handing_back_without_a_device_does_nothing() {
    let mut r = Rig::new();
    r.state(None, true);
    r.cmd(Cmd::PlayOn(None));
    assert!(r.drain().is_empty() && r.e.q.current.is_some());
}

#[test]
fn stale_audio_batch_and_resume_do_not_start_playback_in_remote_mode() {
    let mut r = Rig::controlling();
    r.e.q.current = None;
    r.e.wave.fetching = true;
    let gen = r.e.wave.batch_gen;
    r.e.handle(Msg::Batch { res: Err("сеть".into()), replace: false, gen });
    assert!(r.e.q.current.is_none() && !r.e.wave.fetching);
    r.e.handle(Msg::Resume(0, Ok(None)));
    assert!(r.e.q.current.is_none());
    r.e.fetch_batch();
    assert!(!r.e.wave.fetching, "подбор волны в режиме пульта не начинается");
}

#[test]
fn local_load_finished_in_remote_mode_leaves_the_shown_device_track() {
    let mut r = Rig::controlling();
    let next = crate::api::parse_track(&serde_json::json!({"id": 8, "title": "Next"})).unwrap();
    r.e.q.queue.push_back(next.clone());
    let shown = r.e.sh().track.as_ref().map(|t| t.id.clone());
    r.e.handle(Msg::Audio { gen: r.e.gen, res: Err("сеть".into()) });
    r.e.sync();
    assert_eq!(r.e.sh().track.as_ref().map(|t| t.id.clone()), shown);
    assert_eq!(r.e.q.queue.len(), 1);
    r.e.exit_remote(None);
    assert!(!r.e.sh().loading, "загрузка не идёт");
    let gen = r.e.gen;
    r.cmd(Cmd::Resume);
    assert!(r.e.gen > gen && r.e.sh().loading);

    // Без выхода на паузе трек принимается только там, где она отпускает карту.
    if super::output::RELEASE_IDLE {
        let mut r = Rig::controlling();
        let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
        let format = r.e.sh().format.clone();
        r.e.play_loaded((buf.clone(), Decoded::open(buf.reader()).unwrap(), "MP3".into()));
        assert_eq!(r.e.sh().format, format);
        r.e.exit_remote(None);
        assert_eq!(r.e.sh().format, "MP3");
    }
}

#[test]
fn seek_requests_follow_the_remote_track() {
    let (tx, rx) = mpsc::channel();
    let mut r = Rig::controlling();
    r.e.tx = tx.clone();
    let player = Player { tx, shared: r.e.shared.clone(), likes: r.e.likes.clone(), dislikes: r.e.dislikes.clone(), changes: Default::default(), eq: r.e.eq.clone() };
    r.drain();
    assert_eq!(player.seek(60.0), Some(60.0), "перемотка видна ползунку сразу");
    r.e.handle(rx.recv().unwrap());
    let msgs = r.drain();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["update_playing_status"]["playing_status"]["progress_ms"], 60_000);
    r.e.sync();
    assert!((player.state().position - 60.0).abs() < 0.5);
    // Запоздавшая перемотка прошлого трека устройству не уходит.
    player.seek(90.0);
    r.e.remote_gen += 1;
    r.e.handle(rx.recv().unwrap());
    assert!(r.drain().is_empty());
}

// ---- Приёмник ----

/// Кадр Ynison глазами приёмника «me»: кто активен, кто и в какой версии менял очередь и статус.
struct Frame {
    active: Option<&'static str>,
    paused: bool,
    index: usize,
    progress: u64,
    queue_by: &'static str,
    queue_v: u64,
    status_by: &'static str,
    status_v: u64,
    volume: f64,
    volume_by: &'static str,
    entity: &'static str,
    repeat: &'static str,
    ids: &'static [&'static str],
    kind: &'static str,
}

impl Default for Frame {
    fn default() -> Self {
        Frame { active: None, paused: true, index: 1, progress: 10_000, queue_by: "phone", queue_v: 1, status_by: "phone", status_v: 1, volume: 0.5, volume_by: "", entity: "1:2", repeat: "NONE", ids: &["1", "2", "3", "4"], kind: "PLAYLIST" }
    }
}

impl Rig {
    /// Приёмник включён, соединение — приёмника под id «me».
    fn receiver() -> Rig {
        let mut r = Rig::new();
        r.e.remote_id = "me".into();
        r.e.devices_open = false;
        r.e.receiver = Some(receiver::Receiver::new("Мак".into()));
        r.e.link.as_mut().unwrap().receiver = true;
        r
    }

    fn frame(&mut self, f: Frame) {
        let item = |id: &str| serde_json::json!({ "playable_id": id, "playable_type": "TRACK", "title": format!("t{id}") });
        let state = serde_json::json!({
            "player_state": {
                "status": {
                    "paused": f.paused, "progress_ms": f.progress.to_string(), "duration_ms": "200000", "playback_speed": 1.0,
                    "version": { "device_id": f.status_by, "version": f.status_v.to_string() },
                },
                "player_queue": {
                    "entity_type": f.kind, "entity_id": f.entity, "current_playable_index": f.index,
                    "playable_list": f.ids.iter().map(|i| item(i)).collect::<Vec<_>>(),
                    "options": { "repeat_mode": f.repeat },
                    "version": { "device_id": f.queue_by, "version": f.queue_v.to_string() },
                },
            },
            "devices": [
                { "info": { "device_id": "me", "title": "Мак", "type": "WEB" }, "volume_info": { "volume": f.volume, "version": { "device_id": f.volume_by } } },
                { "info": { "device_id": "phone", "title": "Телефон", "type": "IOS" }, "capabilities": { "can_be_player": true } },
            ],
            "active_device_id_optional": f.active,
        });
        let st = crate::api::ynison::parse_state(&state, &["me-r", "me"]).unwrap();
        self.e.handle(Msg::Remote { link: 1, event: Event::State(Box::new(st)) });
    }

    /// Первый кадр (база) и конец окна после подключения.
    fn base(&mut self, f: Frame) {
        self.frame(f);
        self.e.receiver.as_mut().unwrap().settled();
    }

    /// Телефон выбрал нас и ответ API на присланную очередь пришёл: играем трек «2» с телефона.
    fn phone_plays_here(&mut self) {
        self.base(Frame::default());
        self.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
        let (playing, paused) = self.e.receiver.as_mut().unwrap().requested.take().expect("очередь запрошена у API");
        assert!(!paused);
        assert_eq!((playing.track_ids.len(), playing.index), (4, 1));
        let tracks: Vec<_> = (1..=4).map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap()).collect();
        let request = self.e.receiver.as_ref().unwrap().request_for_test();
        let res = Ok(Some(Resume { source: Source::List { kind: crate::player::ListKind::Playlist, id: "1:2".into(), title: String::new() }, tracks, index: 1, position: 10.0 }));
        self.e.handle(Msg::Received { request, paused: false, refresh: false, res });
        self.drain();
    }
}

#[test]
fn receiver_first_frame_only_remembers_even_if_we_are_active_and_playing() {
    let mut r = Rig::receiver();
    r.frame(Frame { active: Some("me"), paused: false, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
    assert!(r.e.paused && r.e.q.current.as_ref().is_some_and(|t| t.id == "7"), "локальное не тронуто");
    // Следующий кадр, пока не прошли две секунды после подключения, тоже только база.
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 5, status_v: 5, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
    assert!(r.drain().is_empty());
}

#[test]
fn phone_choosing_us_starts_its_queue_from_its_position() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("2"));
    assert!(!r.e.paused, "играем сразу");
    assert_eq!(r.e.resume_at.as_ref().map(|(id, p)| (id.as_str(), *p)), Some(("2", 10.0)));
    assert!(r.drain().is_empty(), "по команде телефона серверу ничего не пишем");
}

#[test]
fn phone_choosing_us_on_pause_loads_the_track_paused() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 2, status_v: 2, ..Frame::default() });
    let (_, paused) = r.e.receiver.as_mut().unwrap().requested.take().unwrap();
    assert!(paused);
}

#[test]
fn pause_resume_seek_and_volume_from_the_phone_are_executed() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    let active = |status_v, paused, progress| Frame { active: Some("me"), paused, progress, queue_v: 2, status_v, ..Frame::default() };
    r.frame(active(3, true, 10_000));
    assert!(r.e.paused, "пауза с телефона");
    r.frame(active(4, false, 10_000));
    assert!(!r.e.paused, "продолжение");
    r.frame(active(5, false, 90_000));
    assert_eq!(r.e.resume_at.as_ref().map(|(_, p)| *p), Some(90.0), "перемотка дальше порога");
    r.frame(Frame { volume: 0.35, volume_by: "phone", ..active(5, false, 90_000) });
    assert!((r.e.volume - 0.35).abs() < 1e-6);
    assert!(r.drain().is_empty(), "эхо своих действий серверу не уходит");
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none(), "тот же трек не запрашивается заново");
}

#[test]
fn small_drift_and_stale_retransmission_are_not_a_seek() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.resume_at = Some(("2".into(), 10.0));
    let active = |status_v, progress| Frame { active: Some("me"), paused: false, progress, queue_v: 2, status_v, ..Frame::default() };
    r.frame(active(3, 11_000));
    assert_eq!(r.e.resume_at.as_ref().map(|(_, p)| *p), Some(10.0), "1 с — не перемотка");
    r.e.loaded = true;
    r.frame(active(4, 11_000));
    assert!(r.drain().is_empty());
}

#[test]
fn our_own_echo_is_not_a_command() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    // Сервер пересылает наш статус без автора: узнаём по тому, что мы только что слали.
    r.e.paused = true;
    r.e.receiver_report(true);
    let sent = r.drain();
    assert_eq!(sent.len(), 1);
    let progress = sent[0]["update_playing_status"]["playing_status"]["progress_ms"].as_u64().unwrap();
    r.e.paused = false;
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 2, status_by: "", status_v: 0, progress, ..Frame::default() });
    assert!(!r.e.paused, "пересланный сервером статус без автора, совпавший с нашим, не команда");
    // Версии с нашим автором: свои очередь и статус.
    r.frame(Frame { active: Some("me"), paused: false, queue_by: "me", queue_v: 9, status_by: "me", status_v: 9, progress: 30_000, ..Frame::default() });
    r.e.paused = false;
    r.frame(Frame { active: Some("me"), paused: true, queue_by: "me", queue_v: 10, status_by: "me", status_v: 10, progress: 30_000, ..Frame::default() });
    assert!(!r.e.paused, "своя пауза из эха не исполняется");
}

#[test]
fn local_pause_and_seek_are_reported_while_we_are_active() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    r.e.receiver.as_mut().unwrap().settled();
    r.e.paused = true;
    r.e.receiver_report(false);
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_playing_status"]);
    assert_eq!(sent[0]["update_playing_status"]["playing_status"]["paused"], true);
    assert_eq!(sent[0]["activity_interception_type"], "DO_NOT_INTERCEPT_BY_DEFAULT");
    // Повтор того же состояния сервер уже знает.
    r.e.receiver.as_mut().unwrap().settled();
    r.e.receiver_report(false);
    assert!(r.drain().is_empty());
}

#[test]
fn finished_track_reports_the_end_and_then_the_next_index() {
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("me"), queue_by: "me", status_by: "me", ..Frame::default() });
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let source = Source::List { kind: crate::player::ListKind::Playlist, id: "1:2".into(), title: String::new() };
    r.cmd(Cmd::PlayList { source, tracks: vec![t(1), t(2), t(3), t(4)], start: 1, after: After::Loop });
    r.drain();
    r.e.receiver.as_mut().unwrap().mark_synced_for_test("2");
    r.e.finish_track();
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("3"));
    r.e.receiver_report(false);
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_playing_status", "update_player_state"]);
    let end = &sent[0]["update_playing_status"]["playing_status"];
    assert_eq!((end["progress_ms"].clone(), end["duration_ms"].clone(), end["paused"].clone()), (200_000.into(), 200_000.into(), false.into()));
    let queue = &sent[1]["update_player_state"]["player_state"]["player_queue"];
    assert_eq!(queue["current_playable_index"], 2);
    assert_eq!(queue["playable_list"].as_array().unwrap().len(), 4);
}

#[test]
fn losing_the_active_role_pauses_silently_but_local_play_is_left_alone() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.frame(Frame { active: Some("tv"), paused: false, queue_v: 3, queue_by: "tv", status_v: 3, status_by: "tv", ..Frame::default() });
    assert!(r.e.paused, "играли как приёмник — пауза");
    assert!(r.drain().is_empty(), "в общее состояние ничего не пишем");
    r.e.receiver_report(true);
    assert!(r.drain().is_empty(), "и позже тоже");

    // Активного не стало при живой связи (сервер убирает поле): телефон снял нас — пауза, роль не берём.
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.frame(Frame { active: None, paused: false, queue_v: 3, status_v: 3, ..Frame::default() });
    assert!(r.e.paused, "роль сняли — пауза");
    r.e.receiver_report(true);
    assert!(!r.drain().iter().any(|m| action(m) == "update_active_device"), "и обратно её не просим");

    // Играли своё, пока активен был другой: его смена роли нас не касается.
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("tv"), ..Frame::default() });
    r.e.paused = false;
    r.frame(Frame { active: Some("phone"), queue_v: 3, status_v: 3, ..Frame::default() });
    assert!(!r.e.paused);
    assert!(r.drain().is_empty());
}

#[test]
fn local_play_takes_the_role_only_when_nobody_is_active() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.paused = false;
    r.e.loaded = true;
    r.e.receiver_report(false);
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_player_state", "update_playing_status"]);
    assert_eq!(sent[0]["activity_interception_type"], "INTERCEPT_IF_NO_ONE_ACTIVE");
    assert_eq!(sent[0]["update_player_state"]["player_state"]["player_queue"]["playable_list"][0]["playable_id"], "7");
    assert_eq!(sent[1]["activity_interception_type"], "INTERCEPT_IF_NO_ONE_ACTIVE");
    r.e.receiver_report(false);
    assert!(r.drain().is_empty(), "один раз на трек");

    let mut r = Rig::receiver();
    r.base(Frame { active: Some("phone"), paused: false, ..Frame::default() });
    r.e.paused = false;
    r.e.loaded = true;
    r.e.receiver_report(false);
    r.e.receiver_report(true);
    assert!(r.drain().is_empty(), "активно другое устройство: роль не отбираем, его очередь не затираем");
}

#[test]
fn publish_goes_through_the_receiver_link_and_opens_no_second_connection() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.paused = false;
    r.e.loaded = true;
    r.e.publish();
    assert!(r.jobs.try_recv().is_err(), "отдельное соединение под тем же id вытеснило бы приёмник");
    assert_eq!(r.drain().len(), 2);
    let (done, wait) = mpsc::channel();
    r.cmd(Cmd::Leave(done));
    assert!(wait.try_recv().is_ok());
    assert!(r.jobs.try_recv().is_err());
    assert!(r.e.link.is_none(), "при выходе связь закрывается");
    assert!(matches!(r.sent.try_recv(), Ok(_) | Err(mpsc::TryRecvError::Disconnected)));
}

#[test]
fn local_volume_is_reported_with_our_own_id() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.volume = 0.2;
    r.e.receiver.as_mut().unwrap().settled();
    r.e.receiver_tick();
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_volume_info"]);
    assert_eq!(sent[0]["update_volume_info"]["device_id"], "me");
    assert_eq!(sent[0]["update_volume_info"]["volume_info"]["volume"], 0.2);
    r.e.receiver.as_mut().unwrap().settled();
    r.e.receiver_tick();
    assert!(r.drain().is_empty(), "тот же уровень не повторяем");
}

#[test]
fn controlling_another_device_mutes_the_receiver_until_we_are_chosen() {
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("phone"), paused: false, ..Frame::default() });
    r.cmd(Cmd::PlayOn(Some("phone".into())));
    assert!(r.e.remote.is_some());
    assert!(r.drain().is_empty(), "устройство уже играет — его очередь не трогаем");
    r.frame(Frame { active: Some("phone"), paused: false, queue_v: 4, status_v: 4, progress: 50_000, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
    r.cmd(Cmd::Next);
    let sent = r.drain();
    assert!(sent[0]["rid"].as_str().unwrap().starts_with("me-"), "команды пульта идут под тем же id: {sent:?}");
    // Телефон выбрал нас: режим пульта закрывается, очередь телефона запрашивается.
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 5, status_v: 5, ..Frame::default() });
    assert!(r.e.remote.is_none(), "вышли из режима пульта");
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some());
}

#[test]
fn any_role_we_did_not_ask_for_ends_remote_mode_and_plays() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.paused = false;
    r.e.loaded = true;
    r.cmd(Cmd::PlayOn(Some("phone".into())));
    assert!(r.e.remote.is_some());
    // Активным стали мы, хотя просили не мы: чей бы ни был автор, это выбор телефона.
    r.frame(Frame { active: Some("me"), paused: false, queue_by: "me", queue_v: 8, status_by: "me", status_v: 8, ..Frame::default() });
    assert!(r.e.remote.is_none());
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some());
}

#[test]
fn disabling_the_receiver_and_logout_close_the_link_cleanly() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    r.cmd(Cmd::Receiver(None));
    assert!(r.e.receiver.is_none() && r.e.link.is_none(), "связь закрыта");
    assert!(!r.e.paused, "выключение настройки музыку не останавливает");
    assert!(matches!(r.sent.try_recv(), Err(mpsc::TryRecvError::Disconnected)), "поток увидит закрытие и закроет сокет");
    assert_eq!(r.e.sh().remote_link, RemoteLink::Off);

    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.cmd(Cmd::Logout);
    assert!(r.e.link.is_none() && r.e.receiver.is_some(), "приёмник остаётся включённым до нового входа");
    assert!(matches!(r.sent.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
}

#[test]
fn link_stays_closed_after_the_token_is_refused() {
    let mut r = Rig::receiver();
    r.e.handle(Msg::Remote { link: 1, event: Event::Gone("нет доступа".into()) });
    assert!(r.e.link.is_none() && r.e.link_refused);
    r.e.update_link();
    assert!(r.e.link.is_none() || !r.e.link.as_ref().unwrap().receiver, "второй раз приёмником не открываемся");
}

#[test]
fn lost_connection_makes_the_next_frame_a_base_again() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.handle(Msg::Remote { link: 1, event: Event::Offline });
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none(), "после переподключения сохранённое состояние не играем");
}

// ---- Правки после ревью ----

#[test]
fn opening_the_list_shows_known_devices_at_once_and_closing_clears_them() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    assert!(r.e.sh().devices.is_empty(), "список закрыт — устройства не заполняются");
    r.cmd(Cmd::Devices(true));
    assert_eq!(r.e.sh().devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["phone"]);
    r.cmd(Cmd::Devices(false));
    assert!(r.e.sh().devices.is_empty());
    assert!(r.e.link.is_some(), "связь приёмника остаётся");
}

#[test]
fn local_play_beside_a_paused_device_takes_the_role_explicitly_and_the_echo_is_not_a_command() {
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("phone"), paused: true, ..Frame::default() });
    r.e.loaded = true;
    // Просто играет здесь, человек не включал: чужую паузу не трогаем.
    r.e.paused = false;
    r.e.receiver_report(false);
    assert!(r.drain().is_empty());
    r.e.paused = true;
    r.cmd(Cmd::Resume);
    r.e.paused = false;
    r.e.receiver_report(false);
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_player_state", "update_active_device", "update_playing_status"]);
    assert_eq!(sent[1]["update_active_device"]["device_id_optional"], "me");
    // Сервер сделал нас активными: это наш запрос, а не выбор телефона.
    r.frame(Frame { active: Some("me"), paused: false, queue_by: "me", queue_v: 7, status_by: "me", status_v: 7, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
    assert!(!r.e.paused);
}

#[test]
fn a_playing_foreign_device_is_left_alone() {
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("phone"), paused: false, ..Frame::default() });
    r.e.paused = false;
    r.e.loaded = true;
    r.e.receiver_report(true);
    assert!(r.drain().is_empty());
}

#[test]
fn after_a_blink_the_other_device_wins_but_a_free_role_comes_back() {
    // Пока связи не было, игру забрало другое устройство: пауза.
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.handle(Msg::Remote { link: 1, event: Event::Offline });
    r.e.paused = false;
    r.frame(Frame { active: Some("tv"), paused: false, queue_by: "tv", status_by: "tv", queue_v: 4, status_v: 4, ..Frame::default() });
    assert!(r.e.paused);
    // Сервер сбросил активное устройство: музыку не останавливаем, роль возвращаем после окна.
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    r.e.handle(Msg::Remote { link: 1, event: Event::Offline });
    r.frame(Frame { active: None, paused: true, queue_by: "server", status_by: "server-paused-on-active-device-disconnecting", queue_v: 4, status_v: 4, ..Frame::default() });
    assert!(!r.e.paused, "музыку не останавливаем");
    assert!(r.drain().is_empty(), "в окне после подключения ничего не отправляем");
    r.e.receiver.as_mut().unwrap().window_over();
    r.e.receiver_tick();
    let sent: Vec<_> = r.drain().into_iter().filter(|m| m.get("update_volume_info").is_none()).collect();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_player_state", "update_active_device", "update_playing_status"]);
    assert_eq!(sent[1]["update_active_device"]["device_id_optional"], "me");
}

#[test]
fn choosing_us_inside_the_window_is_not_lost() {
    let mut r = Rig::receiver();
    r.frame(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none(), "в окне только запоминаем");
    r.e.paused = false;
    r.e.loaded = true;
    r.e.receiver_report(true);
    assert!(r.drain().is_empty(), "и ничего не отправляем");
    r.e.receiver.as_mut().unwrap().window_over();
    r.e.receiver_tick();
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some(), "после окна сравнили с первым кадром");
}

#[test]
fn repeat_and_shuffle_come_with_a_new_queue_but_not_with_pause_or_seek() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, repeat: "ALL", ..Frame::default() });
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    let tracks: Vec<_> = (1..=4).map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap()).collect();
    let source = Source::List { kind: crate::player::ListKind::Playlist, id: "1:2".into(), title: String::new() };
    r.e.handle(Msg::Received { request, paused: false, refresh: false, res: Ok(Some(Resume { source, tracks, index: 1, position: 10.0 })) });
    assert_eq!(r.e.q.repeat, Repeat::All, "повтор очереди применился со стартом");
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 2, status_v: 3, repeat: "ONE", ..Frame::default() });
    assert!(r.e.paused);
    assert_eq!(r.e.q.repeat, Repeat::All, "пауза повтор не трогает");
    // Наш отчёт пишет настоящий повтор.
    r.e.paused = false;
    r.e.receiver.as_mut().unwrap().mark_synced_for_test("other");
    r.e.receiver_report(false);
    let sent = r.drain();
    assert_eq!(sent[0]["update_player_state"]["player_state"]["player_queue"]["options"]["repeat_mode"], "ALL");
}

#[test]
fn another_list_with_the_same_track_refreshes_the_queue_without_interrupting_it() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 3, status_v: 2, entity: "9:9", ..Frame::default() });
    let (playing, _) = r.e.receiver.as_mut().unwrap().requested.take().expect("новая очередь запрошена");
    assert_eq!(playing.entity_id, "9:9");
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let source = Source::List { kind: crate::player::ListKind::Playlist, id: "9:9".into(), title: String::new() };
    r.e.handle(Msg::Received { request, paused: false, refresh: true, res: Ok(Some(Resume { source, tracks: vec![t(8), t(2), t(9)], index: 1, position: 0.0 })) });
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("2"), "играющий трек не тронут");
    assert_eq!(r.e.q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["9", "8"]);
    assert!(!r.e.paused && r.e.resume_at.is_some() || r.e.loaded);
}

#[test]
fn cancelled_request_drops_the_loading_flag() {
    let mut r = Rig::receiver();
    r.e.q.current = None;
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    assert!(r.e.sh().loading);
    r.frame(Frame { active: Some("tv"), paused: false, queue_by: "tv", status_by: "tv", queue_v: 3, status_v: 3, ..Frame::default() });
    assert!(!r.e.sh().loading, "ушли на другое устройство");

    let mut r = Rig::receiver();
    r.e.q.current = None;
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    r.cmd(Cmd::Receiver(None));
    assert!(!r.e.sh().loading, "приёмник выключен");
}

#[test]
fn failed_queue_does_not_publish_our_old_one_until_the_user_plays_here() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    r.e.handle(Msg::Received { request, paused: false, refresh: false, res: Err("сеть".into()) });
    r.drain();
    r.e.paused = false;
    r.e.loaded = true;
    r.e.receiver_report(true);
    assert!(r.drain().is_empty(), "старая очередь в общее состояние не уходит");
    r.cmd(Cmd::PlayPause);
    r.e.paused = true;
    r.e.receiver_report(true);
    assert!(r.drain().is_empty(), "пауза — не включение музыки");
    r.cmd(Cmd::Resume);
    r.e.receiver_report(true);
    assert_eq!(r.drain().iter().map(action).next(), Some("update_player_state"), "человек включил сам — можно");
}

#[test]
fn queue_is_ours_only_while_the_server_has_the_same_track() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    // На сервере другой трек (версии те же, команды нет): наша очередь с ним не совпадает.
    r.frame(Frame { active: Some("me"), paused: false, index: 2, queue_v: 2, status_v: 2, ..Frame::default() });
    r.e.receiver_report(true);
    assert_eq!(r.drain().iter().map(action).next(), Some("update_player_state"));
}

#[test]
fn our_volume_echo_without_an_author_does_not_move_the_slider() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.volume = 0.2;
    r.e.receiver.as_mut().unwrap().settled();
    r.e.receiver_tick();
    r.drain();
    r.frame(Frame { volume: 0.5, volume_by: "", queue_v: 1, status_v: 1, ..Frame::default() });
    assert!((r.e.volume - 0.2).abs() < 1e-6, "старое значение без автора сразу после нашей отправки — эхо");
    r.frame(Frame { volume: 0.7, volume_by: "phone", ..Frame::default() });
    assert!((r.e.volume - 0.7).abs() < 1e-6);
}

#[test]
fn queue_edit_without_entity_change_refreshes_the_queue() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    // «Играть следующим»: сущность та же, список другой.
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 3, status_v: 2, ids: &["1", "2", "9", "3", "4"], ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some(), "правка очереди принята");
    // Тот же список с новой версией — только параметры, запроса нет.
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 3, status_v: 2, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
}

#[test]
fn same_track_with_a_new_radio_restarts_from_the_current_position() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 3, status_v: 2, entity: "station:x", kind: "RADIO", ..Frame::default() });
    let (playing, paused) = r.e.receiver.as_mut().unwrap().requested.take().expect("станция запрошена заново");
    assert_eq!((playing.entity_type.as_str(), playing.index), ("RADIO", 1));
    assert!(!paused);
}

#[test]
fn server_authored_pause_is_not_a_phone_command() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 2, status_v: 3, status_by: "server-paused-on-active-device-disconnecting", ..Frame::default() });
    assert!(!r.e.paused);
}

#[test]
fn pause_from_the_phone_while_the_queue_loads_is_not_lost() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    // Пока ждём API, телефон нажал паузу: кадр про тот же трек старой музыкой не управляет.
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 2, status_v: 3, progress: 30_000, ..Frame::default() });
    assert_eq!(r.e.receiver.as_ref().unwrap().request_for_test(), request, "запрос не перезапущен");
    let tracks: Vec<_> = (1..=4).map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap()).collect();
    let res = Ok(Some(Resume { source: Source::List { kind: crate::player::ListKind::Playlist, id: "1:2".into(), title: String::new() }, tracks, index: 1, position: 10.0 }));
    r.e.handle(Msg::Received { request, paused: false, refresh: false, res });
    assert!(r.e.paused, "пауза из свежего кадра");
    assert_eq!(r.e.resume_at.as_ref().map(|(_, p)| *p as u32), Some(30));
}

#[test]
fn role_taken_by_another_device_in_the_connect_window_pauses_the_reclaimed_music() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    let rx = r.e.receiver.as_mut().unwrap();
    rx.offline();
    r.frame(Frame { active: None, paused: true, queue_v: 2, status_v: 2, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().reclaim_for_test());
    r.frame(Frame { active: Some("tv"), paused: false, queue_by: "tv", queue_v: 3, status_by: "tv", status_v: 3, ..Frame::default() });
    r.e.receiver.as_mut().unwrap().window_over();
    r.e.receiver_tick();
    assert!(r.e.paused, "чужая роль в окне — пауза");
    assert!(!r.drain().iter().any(|m| action(m) == "update_active_device"));
}

#[test]
fn active_receiver_reports_at_once_and_seeks_are_coalesced() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = true;
    r.e.paused = false;
    r.cmd(Cmd::PlayPause);
    assert!(r.e.ynison_due.is_some_and(|d| d <= Instant::now() + Duration::from_millis(30)), "пауза — отчёт в этом же тике");
    r.e.tick();
    assert!(r.drain().iter().any(|m| action(m) == "update_playing_status"));
    r.cmd(Cmd::Seek(50.0));
    let due = r.e.ynison_due.expect("перемотка запланирована");
    assert!(due > Instant::now() + Duration::from_millis(100) && due < Instant::now() + Duration::from_millis(400), "ползунок склеивается в 250 мс");
    // Приёмник не активен: прежняя секунда.
    let mut r = Rig::new();
    r.e.paused = false;
    r.e.loaded = true;
    r.cmd(Cmd::PlayPause);
    assert!(r.e.ynison_due.is_some_and(|d| d >= Instant::now() + Duration::from_millis(800)));
}

#[test]
fn phone_switching_to_a_known_track_goes_locally_without_the_api() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    let ids = |r: &Rig| r.e.q.current.as_ref().map(|t| t.id.clone());
    // Вперёд: «4» уже стоит в нашей очереди.
    r.frame(Frame { active: Some("me"), paused: false, index: 3, queue_v: 3, status_v: 3, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none(), "запроса к API нет");
    assert_eq!(ids(&r).as_deref(), Some("4"));
    // Назад: «3» теперь в истории.
    r.frame(Frame { active: Some("me"), paused: false, index: 2, queue_v: 4, status_v: 4, ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none());
    assert_eq!(ids(&r).as_deref(), Some("3"));
    // Неизвестный трек (другой список) по-прежнему идёт через API.
    r.frame(Frame { active: Some("me"), paused: false, index: 2, queue_v: 5, status_v: 5, entity: "9:9", ..Frame::default() });
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some());
}

#[test]
fn radio_tail_from_the_phone_plays_first() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 100_000})).unwrap();
    e.apply_resume(Resume { source: Source::Wave, tracks: vec![t(7), t(8), t(9)], index: 0, position: 0.0 });
    assert_eq!(e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"));
    assert_eq!(e.q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["8", "9"]);
}

#[test]
fn seek_beyond_the_downloaded_part_does_not_block_the_engine() {
    let mut r = Rig::new();
    r.e.loaded = true;
    r.e.paused = false;
    r.e.sh().duration = 100.0;
    let buf = crate::audio::stream::Buf::partial_for_test(1_000_000, 10_000_000);
    r.e.current_buf = Some(buf.clone());
    r.cmd(Cmd::Seek(90.0));
    assert_eq!(r.e.seek_wait, Some(90.0), "ждёт байтов");
    assert_eq!(r.e.pos(), 90.0, "показываем место, куда перематываем");
    r.cmd(Cmd::Volume(0.3));
    assert_eq!(r.e.volume, 0.3, "громкость выполняется сразу");
    r.cmd(Cmd::Seek(5.0));
    assert!(r.e.seek_wait.is_none(), "докачанное место — сразу");
    r.cmd(Cmd::Seek(90.0));
    buf.grow_for_test(9_900_000);
    r.e.tick();
    assert!(r.e.seek_wait.is_none(), "после докачки перематываем");
    assert!(r.e.ynison_due.is_some(), "и сообщаем позицию");
}

#[test]
fn back_cancels_a_seek_waiting_for_the_download() {
    let mut r = Rig::new();
    r.e.loaded = true;
    r.e.paused = false;
    r.e.sh().duration = 100.0;
    let buf = crate::audio::stream::Buf::partial_for_test(1_000_000, 10_000_000);
    r.e.current_buf = Some(buf.clone());
    r.cmd(Cmd::Seek(90.0));
    r.cmd(Cmd::Prev);
    assert!(r.e.seek_wait.is_none());
    assert!(r.e.pos() != 90.0);
    buf.grow_for_test(9_900_000);
    r.e.tick();
    assert!(r.e.pos() != 90.0, "после докачки на старое место не прыгаем");
}

#[test]
fn output_is_not_reopened_at_an_undownloaded_position() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    assert_eq!(e.restore_from(90.0), 90.0);
    e.seek_wait = Some(90.0);
    assert_eq!(e.restore_from(90.0), 0.0);
}

#[test]
fn active_receiver_prepares_the_next_track_at_once() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.sh().duration = 200.0;
    r.e.sh().position = 1.0;
    assert!(r.e.prefetch_due());
    let r = Rig::new();
    r.e.sh().duration = 200.0;
    r.e.sh().position = 1.0;
    assert!(!r.e.prefetch_due(), "без приёмника — за 45 секунд до конца");
}

// ── Колонки Яндекса ──

use crate::api::glagol::{self, Station};
use crate::player::station::Event as SEvent;
use crate::player::DeviceKind;

fn speaker_frame(track: &str) -> glagol::Frame {
    glagol::Frame {
        playing: true,
        track_id: track.into(),
        title: format!("t{track}"),
        artist: "a".into(),
        progress_ms: 5_000,
        duration_ms: 100_000,
        entity_type: "RADIO".into(),
        entity_id: "user:onyourwave".into(),
        next: Some("8".into()),
        prev: None,
        volume: 0.4,
    }
}

fn command(msg: &serde_json::Value) -> &str {
    msg["command"].as_str().unwrap_or("?")
}

impl Rig {
    /// Колонка «m» («Мини») в списке, токен колонок есть, сети нет.
    fn with_station() -> Rig {
        let mut r = Rig::new();
        r.e.api = None;
        r.e.speakers = Some("y0_test".into());
        r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
        r
    }

    /// То, что ушло колонке.
    fn out(&self) -> Vec<serde_json::Value> {
        self.e.station_sent.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default()
    }

    fn speaker(&mut self, event: SEvent) {
        let link = self.e.station_seq;
        self.e.handle(Msg::Station { link, event });
    }

    fn speaker_frame(&mut self, f: glagol::Frame) {
        self.speaker(SEvent::State(Box::new(f)));
    }

    fn pick_station(&mut self) {
        self.cmd(Cmd::PlayOn(Some("station:m".into())));
    }

    /// Здесь играет «7» (с места `at`), выбрали колонку, и она показала этот трек.
    fn at_station(at: f32) -> Rig {
        let mut r = Rig::with_station();
        r.e.loaded = true;
        r.e.paused = false;
        r.e.held_pos = Some(at);
        r.pick_station();
        r.speaker_frame(speaker_frame("7"));
        r.e.sync();
        assert!(r.e.station_mode(), "колонка показала наш трек: управляем ею");
        r.out();
        r
    }

    fn error(&self) -> Option<String> {
        self.e.sh().error.as_ref().map(|(e, _)| e.clone())
    }

    /// Копия Shared: блокировку в одном выражении дважды не берём.
    fn shown(&self) -> Shared {
        self.e.sh().clone()
    }
}

#[test]
fn station_list_is_fetched_with_the_menu_and_lives_beside_ynison_devices() {
    let mut r = Rig::with_station();
    r.e.stations.clear();
    r.state(None, true);
    let ynison_ids = |r: &Rig| r.shown().devices.iter().filter(|d| !d.id.starts_with("station:")).map(|d| d.id.clone()).collect::<Vec<_>>();
    let before = ynison_ids(&r);
    assert!(!before.is_empty());
    r.cmd(Cmd::Devices(true));
    assert_eq!(r.e.stations_asked, 1, "список колонок запрошен при открытии меню");
    let list = vec![(Station::for_test("m", "Мини"), true), (Station::for_test("l", "Лайт"), false)];
    r.e.handle(Msg::Stations(Ok(list.clone())));
    let shown = r.shown().devices;
    let mini = shown.iter().find(|d| d.id == "station:m").expect("колонка в списке");
    assert_eq!((mini.kind, mini.can_play, mini.offline, mini.can_set_volume()), (DeviceKind::Speaker, true, false, true));
    assert!(shown.iter().find(|d| d.id == "station:l").unwrap().offline, "не отвечает — не в сети");
    assert_eq!(ynison_ids(&r), before);
    // Кадры Ynison идут постоянно и колонок не стирают.
    r.state(Some("phone"), false);
    r.state(Some("phone"), true);
    assert!(r.shown().devices.iter().any(|d| d.id == "station:m"));
    // Ошибка списка остальным не мешает и в окно не выходит.
    r.e.handle(Msg::Stations(Err("колонки: сеть".into())));
    assert!(r.error().is_none());
    assert_eq!(ynison_ids(&r), before);
    assert!(r.shown().devices.iter().any(|d| d.id == "station:m"));
    // Отказ по токену — окно.
    r.e.handle(Msg::Stations(Err(glagol::DENIED.into())));
    assert!(r.error().is_some_and(|e| e.contains("подключите их заново")));
    // Закрыли меню — списка нет; открыли — колонки сразу те, что были.
    r.cmd(Cmd::Devices(false));
    assert!(r.shown().devices.is_empty());
    r.cmd(Cmd::Devices(true));
    assert!(r.shown().devices.iter().any(|d| d.id == "station:m"));
    // «Отключить колонки»: список очищается.
    r.cmd(Cmd::Speakers(None));
    assert!(!r.shown().devices.iter().any(|d| d.id.starts_with("station:")));
}

#[test]
fn choosing_a_station_keeps_our_sound_until_it_shows_our_track() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.paused = false;
    r.e.held_pos = Some(30.0);
    r.pick_station();
    let sent = r.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0], serde_json::json!({ "command": "playMusic", "type": "radio", "id": "user:onyourwave", "startFromId": "7" }));
    assert!(r.e.pending.is_some() && r.e.remote.is_none() && !r.e.paused, "пока играем как играли");
    // Колонка ещё играет своё.
    r.speaker_frame(speaker_frame("99"));
    assert!(r.e.pending.is_some() && !r.e.paused);
    assert!(r.out().is_empty(), "своё на колонке не трогаем");
    // Показала наш трек: звук здесь остановлен, она — на месте, где мы были, и одним seek.
    r.speaker_frame(speaker_frame("7"));
    assert!(r.e.station_mode() && r.e.paused && r.e.pending.is_none());
    let sent = r.out();
    assert_eq!(sent, [serde_json::json!({ "command": "rewind", "position": 30.0 })]);
    r.speaker_frame(speaker_frame("7"));
    assert!(r.out().is_empty(), "перемотка один раз");
    r.e.sync();
    let s = r.shown();
    assert_eq!(s.remote.as_ref().map(|d| (d.id.as_str(), d.title.as_str())), Some(("station:m", "Мини")));
    assert!(s.playing && s.track.as_ref().is_some_and(|t| t.id == "7"));
    assert!(r.error().is_none());
    assert_eq!(s.remote_source, Some(Source::Wave), "заголовок в плеере остаётся: «Моя волна»");
    r.cmd(Cmd::PlayOn(None));
    assert_eq!(r.shown().remote_source, None);
}

#[test]
fn a_short_start_is_not_rewound_and_a_pause_does_not_stop_the_station() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.held_pos = Some(1.5);
    assert!(r.e.paused, "у нас была пауза");
    r.pick_station();
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["playMusic"], "колонка всё равно играет");
    r.speaker_frame(speaker_frame("7"));
    assert!(r.e.station_mode());
    assert!(r.out().is_empty(), "до двух секунд не перематываем");
}

#[test]
fn silent_station_ends_the_wait_and_our_sound_goes_on() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.paused = false;
    r.pick_station();
    r.e.pending.as_mut().unwrap().deadline = Instant::now();
    r.e.check_remote();
    assert!(r.e.pending.is_none() && r.e.remote.is_none() && !r.e.paused);
    assert_eq!(r.error().as_deref(), Some("«Мини» не ответила"));
    // Запоздалый кадр уже ничего не меняет.
    r.speaker_frame(speaker_frame("7"));
    assert!(!r.e.station_mode() && !r.e.paused);
}

#[test]
fn station_that_cannot_be_reached_leaves_our_sound_alone() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.paused = false;
    r.pick_station();
    r.speaker(SEvent::Gone("Компьютер не видит «Мини» в сети".into()));
    assert!(r.e.pending.is_none() && !r.e.paused);
    assert_eq!(r.error().as_deref(), Some("Компьютер не видит «Мини» в сети"));
    // Недоступную колонку и не начинаем.
    r.e.stations[0].1 = false;
    r.pick_station();
    assert!(r.e.pending.is_none());
    assert_eq!(r.error().as_deref(), Some("«Мини» сейчас недоступна"));
}

#[test]
fn what_we_hand_over_follows_the_source() {
    let source = |kind, id: &str| Source::List { kind, id: id.into(), title: String::new() };
    let cases = [
        (source(crate::player::ListKind::Playlist, "1:2"), serde_json::json!({ "command": "playMusic", "type": "playlist", "id": "1:2", "startFromId": "7" })),
        (source(crate::player::ListKind::Tracks, ""), serde_json::json!({ "command": "playMusic", "type": "track", "id": "7" })),
        (source(crate::player::ListKind::Likes, ""), serde_json::json!({ "command": "playMusic", "type": "playlist", "id": "account:3", "startFromId": "7" })),
    ];
    for (src, expected) in cases {
        let mut r = Rig::with_station();
        r.e.q.source = src;
        r.pick_station();
        assert_eq!(r.out(), [expected]);
    }
}

#[test]
fn taking_over_a_station_that_plays_its_own_music_touches_nothing() {
    let mut r = Rig::with_station();
    r.e.q.current = None;
    r.pick_station();
    assert!(r.out().is_empty(), "ей ничего не отправляем");
    r.speaker_frame(speaker_frame("99"));
    assert!(r.e.station_mode() && r.out().is_empty());
    assert_eq!(r.e.station_ours(), Some(false));
    r.e.sync();
    assert_eq!(r.shown().track.as_ref().map(|t| t.id.clone()).as_deref(), Some("99"));
    // Если на ней ничего нет, брать нечего.
    let mut r = Rig::with_station();
    r.e.q.current = None;
    r.pick_station();
    r.speaker_frame(glagol::Frame::default());
    assert!(!r.e.station_mode() && r.e.pending.is_none());
    assert_eq!(r.error().as_deref(), Some("На «Мини» ничего не играет"));
}

#[test]
fn remote_commands_go_to_the_station_and_nowhere_else() {
    let mut r = Rig::at_station(0.0);
    r.drain();
    r.cmd(Cmd::PlayPause);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
    r.cmd(Cmd::PlayPause);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["play"]);
    r.cmd(Cmd::Seek(61.5));
    assert_eq!(r.out(), [serde_json::json!({ "command": "rewind", "position": 61.5 })]);
    r.cmd(Cmd::Volume(0.3));
    assert_eq!(r.out(), [serde_json::json!({ "command": "setVolume", "volume": 0.3 })]);
    r.cmd(Cmd::Next);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["next"]);
    // «Дальше в очереди» — единственная строка, и это «дальше».
    r.e.age_station(Duration::from_secs(2));
    r.speaker_frame(speaker_frame("7"));
    r.e.sync();
    assert_eq!(r.shown().upcoming.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["8"]);
    r.cmd(Cmd::Jump(0));
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["next"]);
    // Назад: дальше четырёх секунд — в начало, а предыдущего трека колонка не показала.
    r.e.age_station(Duration::from_secs(2));
    r.speaker_frame(glagol::Frame { progress_ms: 10_000, ..speaker_frame("7") });
    r.cmd(Cmd::Prev);
    assert_eq!(r.out(), [serde_json::json!({ "command": "rewind", "position": 0.0 })]);
    r.e.age_station(Duration::from_secs(2));
    r.speaker_frame(glagol::Frame { progress_ms: 1_000, prev: Some("6".into()), ..speaker_frame("7") });
    r.cmd(Cmd::Prev);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["prev"]);
    // В Ynison и в плеере — ничего: ни публикаций, ни /plays.
    assert!(r.drain().is_empty() && r.jobs.try_recv().is_err());
    assert!(r.error().is_none());
}

#[test]
fn a_list_and_a_wave_started_here_play_on_the_station() {
    let mut r = Rig::at_station(0.0);
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let source = Source::List { kind: crate::player::ListKind::Album, id: "5".into(), title: String::new() };
    r.cmd(Cmd::PlayList { source, tracks: vec![t(1), t(2)], start: 1, after: After::Loop });
    assert_eq!(r.out(), [serde_json::json!({ "command": "playMusic", "type": "album", "id": "5", "startFromId": "2" })]);
    r.cmd(Cmd::Wave(Source::Seed { station: "genre:rock".into(), header: String::new(), title: String::new() }));
    assert_eq!(r.out().iter().map(|m| m["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>(), ["genre:rock"]);
    assert!(r.e.station_mode());
    // Настройка волны играется здесь: колонка получает паузу, режим закрывается.
    r.cmd(Cmd::TuneWave(vec!["setting:x".into()]));
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
    assert!(!r.e.station_mode());
}

#[test]
fn a_frame_that_contradicts_our_fresh_command_does_not_pull_the_slider_back() {
    let mut r = Rig::at_station(0.0);
    r.cmd(Cmd::PlayPause);
    r.cmd(Cmd::Seek(50.0));
    r.out();
    r.e.sync();
    let s = r.shown();
    assert!(s.paused && (s.position - 50.0).abs() < 1.0);
    // Ответ на команду приходит со старым состоянием: играет и в 5-й секунде.
    r.speaker_frame(speaker_frame("7"));
    r.e.sync();
    let s = r.shown();
    assert!(s.paused && (s.position - 50.0).abs() < 1.0, "старый кадр проигнорирован");
    // Через секунду кадр уже слушаем.
    r.e.age_station(Duration::from_millis(1500));
    r.speaker_frame(speaker_frame("7"));
    r.e.sync();
    let s = r.shown();
    assert!(s.playing && (s.position - 5.0).abs() < 1.0);
    // Не противоречащий кадр принимается сразу.
    r.cmd(Cmd::Volume(0.9));
    r.speaker_frame(glagol::Frame { volume: 0.9, ..speaker_frame("7") });
    r.e.sync();
    assert_eq!(r.shown().volume, 0.9);
}

#[test]
fn position_runs_between_frames() {
    let mut r = Rig::at_station(0.0);
    r.e.age_station(Duration::from_secs(10));
    r.e.sync();
    let p = r.shown().position;
    assert!((14.0..16.0).contains(&p), "5 с из кадра и 10 с с тех пор: {p}");
}

#[test]
fn losing_the_station_connection_refuses_commands_and_never_restarts_music() {
    let mut r = Rig::at_station(0.0);
    r.speaker(SEvent::Offline);
    r.e.sync();
    assert!(r.shown().station_offline && r.e.station_mode());
    assert!(r.shown().remote_retrying());
    r.cmd(Cmd::PlayPause);
    assert!(r.out().is_empty(), "устаревшие команды не копим");
    assert_eq!(r.error().as_deref(), Some("Нет связи с колонкой"));
    // Связь вернулась, а на колонке уже другое и на паузе: ничего ей не отправляем.
    r.speaker_frame(glagol::Frame { playing: false, ..speaker_frame("99") });
    assert!(r.out().is_empty());
    assert!(!r.shown().station_offline);
    // Не получилось вернуться — выходим в паузу здесь.
    r.speaker(SEvent::Gone("Яндекс не пустил к колонке: подключите колонки заново".into()));
    assert!(!r.e.station_mode() && r.e.paused);
    assert_eq!(r.error().as_deref(), Some("Яндекс не пустил к колонке: подключите колонки заново"));
}

#[test]
fn rejected_command_is_shown_and_the_link_stays() {
    let mut r = Rig::at_station(0.0);
    r.speaker(SEvent::Rejected("busy".into()));
    assert!(r.e.station_mode());
    assert!(r.error().is_some_and(|e| e.contains("busy")));
}

#[test]
fn foreign_station_events_are_ignored() {
    let mut r = Rig::at_station(0.0);
    let link = r.e.station_seq + 5;
    r.e.handle(Msg::Station { link, event: SEvent::Gone("чужое".into()) });
    assert!(r.e.station_mode() && r.error().is_none());
}

#[test]
fn the_ynison_link_going_away_does_not_end_station_mode() {
    let mut r = Rig::at_station(0.0);
    r.e.handle(Msg::Remote { link: 1, event: Event::Gone("нет связи".into()) });
    assert!(r.e.station_mode(), "у колонки своё соединение");
    r.state(Some("phone"), false);
    assert!(r.e.station_mode(), "и своя очередь");
}

#[test]
fn handing_back_pauses_the_station_and_continues_the_same_track_here() {
    let mut r = Rig::at_station(30.0);
    r.e.held_pos = None;
    r.e.age_station(Duration::from_secs(2));
    r.speaker_frame(glagol::Frame { progress_ms: 40_000, ..speaker_frame("7") });
    r.e.age_station(Duration::from_secs(2));
    r.cmd(Cmd::PlayOn(None));
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
    assert!(!r.e.station_mode() && !r.e.paused);
    let (id, at) = r.e.resume_at.clone().unwrap();
    assert_eq!(id, "7");
    assert!((at - 42.0).abs() < 0.5, "место колонки с учётом хода: {at}");
    assert_eq!(r.shown().remote, None);
}

#[test]
fn handing_back_goes_to_a_queued_or_played_track_locally_and_asks_the_api_for_a_foreign_one() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    // Трек колонки стоит в нашей очереди.
    let mut r = Rig::at_station(0.0);
    r.e.q.queue.extend([t(8), t(9)]);
    r.speaker_frame(speaker_frame("9"));
    r.cmd(Cmd::PlayOn(None));
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("9"));
    assert!(!r.e.paused && r.e.handback_asked.is_none(), "без API");
    // Трек колонки уже в истории.
    let mut r = Rig::at_station(0.0);
    r.e.q.history.push(t(3));
    r.speaker_frame(speaker_frame("3"));
    r.cmd(Cmd::PlayOn(None));
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("3"));
    assert!(!r.e.paused && r.e.handback_asked.is_none());
    // Чужой трек из списка колонки: один, без списка, — дальше по нему пойдёт волна.
    let mut r = Rig::at_station(0.0);
    r.e.api = Some(Api::new(""));
    r.speaker_frame(glagol::Frame { entity_type: "PLAYLIST".into(), entity_id: "1:2".into(), ..speaker_frame("55") });
    r.cmd(Cmd::PlayOn(None));
    let asked = r.e.handback_asked.take().expect("трек запрошен у API");
    assert_eq!((asked.entity_type.as_str(), asked.entity_id.as_str(), asked.track_ids.clone(), asked.index), ("VARIOUS", "", vec!["55".to_string()], 0));
    assert!(r.shown().loading);
}

#[test]
fn leaving_and_disconnecting_speakers_close_the_link_and_leave_the_station_playing() {
    let mut r = Rig::at_station(0.0);
    let (done, wait) = mpsc::channel();
    r.cmd(Cmd::Leave(done));
    assert!(wait.try_recv().is_ok());
    assert!(r.out().is_empty(), "колонка играет дальше");
    assert!(matches!(r.e.station_sent.as_ref().unwrap().try_recv(), Err(mpsc::TryRecvError::Disconnected)), "поток увидит закрытие");

    let mut r = Rig::at_station(0.0);
    r.cmd(Cmd::Speakers(None));
    assert!(!r.e.station_mode() && r.e.speakers.is_none());
    assert!(r.out().is_empty(), "ей ни паузы, ни чего-то ещё");
    assert!(matches!(r.e.station_sent.as_ref().unwrap().try_recv(), Err(mpsc::TryRecvError::Disconnected)));

    // Пока колонка не ответила, это тоже отпускает её, не трогая музыку.
    let mut r = Rig::with_station();
    r.pick_station();
    r.out();
    r.cmd(Cmd::Speakers(None));
    assert!(r.e.pending.is_none());
    assert!(matches!(r.e.station_sent.as_ref().unwrap().try_recv(), Err(mpsc::TryRecvError::Disconnected)));
}

#[test]
fn changed_mind_while_waiting_stops_the_station_if_it_starts_our_old_track() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.paused = false;
    r.pick_station();
    r.out();
    r.cmd(Cmd::PlayOn(None));
    r.speaker_frame(speaker_frame("7"));
    assert!(r.e.pending.is_none() && !r.e.station_mode() && !r.e.paused, "играем здесь");
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"], "заигравшее наше на колонке остановлено");
    // То же, если здесь уже другой трек.
    let mut r = Rig::with_station();
    r.pick_station();
    r.out();
    r.e.q.current = crate::api::parse_track(&serde_json::json!({"id": 70, "title": "Other"}));
    r.speaker_frame(speaker_frame("7"));
    assert!(!r.e.station_mode());
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
}

// Защита от зацикливания «телефон → компьютер → колонка».

#[test]
fn guard_a_station_cannot_be_chosen_for_music_that_came_from_the_phone() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.phone_plays_here();
    assert!(r.e.phone_music);
    r.e.sync();
    assert!(r.shown().phone_music, "меню узнает об этом из Shared");
    r.pick_station();
    assert_eq!(r.error().as_deref(), Some(crate::player::PHONE_MUSIC));
    assert!(r.e.pending.is_none() && r.e.station_sent.is_none(), "соединение с колонкой даже не открыто");
    assert!(!r.e.paused, "играем как играли");
    // Запустили здесь своё — снова можно.
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let source = Source::List { kind: crate::player::ListKind::Album, id: "5".into(), title: String::new() };
    r.cmd(Cmd::PlayList { source, tracks: vec![t(1), t(2)], start: 0, after: After::Loop });
    assert!(!r.e.phone_music);
    r.pick_station();
    assert!(r.e.pending.is_some());
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["playMusic"]);
}

#[test]
fn guard_phone_music_is_also_marked_when_the_phone_replaces_the_queue_around_the_playing_track() {
    let mut r = Rig::receiver();
    r.e.q.current = crate::api::parse_track(&serde_json::json!({"id": 2, "title": "x", "durationMs": 200_000}));
    r.base(Frame { active: Some("me"), ..Frame::default() });
    r.e.receiver.as_mut().unwrap().mark_synced_for_test("2");
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ids: &["1", "2", "3", "9"], ..Frame::default() });
    let (playing, _) = r.e.receiver.as_mut().unwrap().requested.take().expect("очередь запрошена");
    assert_eq!(playing.track_id(), Some("2"));
    let tracks: Vec<_> = [1, 2, 3, 9].iter().map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap()).collect();
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    let res = Ok(Some(Resume { source: Source::List { kind: crate::player::ListKind::Playlist, id: "1:2".into(), title: String::new() }, tracks, index: 1, position: 10.0 }));
    r.e.handle(Msg::Received { request, paused: false, refresh: true, res });
    assert!(r.e.phone_music);
}

#[test]
fn guard_handing_over_releases_the_ynison_role_and_stops_publishing() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.e.volume = 0.5;
    // Своя музыка, и роль активного устройства у нас.
    r.base(Frame { active: Some("me"), paused: false, queue_by: "me", status_by: "me", ..Frame::default() });
    r.e.loaded = true;
    r.e.paused = false;
    r.e.held_pos = Some(12.0);
    assert!(r.e.receiver_active());
    r.drain();
    r.pick_station();
    assert!(r.drain().is_empty(), "пока колонка не показала наш трек, роль не отпускаем");
    r.speaker_frame(speaker_frame("7"));
    let sent = r.drain();
    assert_eq!(sent.iter().map(action).collect::<Vec<_>>(), ["update_playing_status", "update_active_device"]);
    assert_eq!(sent[0]["update_playing_status"]["playing_status"]["paused"], true);
    assert!(sent[1]["update_active_device"]["device_id_optional"].is_null(), "активного устройства нет");
    assert!(r.e.link.is_some(), "связь приёмника остаётся: компьютер виден в списке телефона");
    // Сервер убрал роль: кадр приёмнику ничего не отключает и не включает.
    r.frame(Frame { active: None, paused: true, queue_by: "me", queue_v: 3, status_by: "me", status_v: 3, ..Frame::default() });
    assert!(r.e.station_mode());
    // Что бы ни просило опубликоваться — молчим: ни очереди, ни статуса, ни роли.
    while r.jobs.try_recv().is_ok() {}
    r.e.publish();
    r.e.receiver_report(true);
    r.e.receiver.as_mut().unwrap().settled();
    r.e.receiver_tick();
    let sent = r.drain();
    assert!(!sent.iter().any(|m| matches!(action(m), "update_player_state" | "update_active_device" | "update_playing_status")), "{sent:?}");
    assert!(r.jobs.try_recv().is_err(), "и отдельным соединением тоже");
}

#[test]
fn guard_the_phone_choosing_this_computer_closes_station_mode_and_pauses_our_music_on_it() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.e.volume = 0.5;
    r.base(Frame { active: Some("me"), paused: false, queue_by: "me", status_by: "me", ..Frame::default() });
    r.e.loaded = true;
    r.e.paused = false;
    r.pick_station();
    r.speaker_frame(speaker_frame("7"));
    r.out();
    r.frame(Frame { active: None, paused: true, queue_v: 3, status_v: 3, ..Frame::default() });
    // Телефон выбрал компьютер.
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 4, status_v: 4, ..Frame::default() });
    assert!(!r.e.station_mode(), "режим колонки закрыт");
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"], "колонка играла наше — пауза");
    assert!(matches!(r.e.station_sent.as_ref().unwrap().try_recv(), Err(mpsc::TryRecvError::Disconnected)), "соединение закрыто");
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_some(), "очередь телефона играет здесь");
    // Дальше кадры телефона колонке не передаются: канала к ней уже нет, команд — ни одной.
    r.frame(Frame { active: Some("me"), paused: true, queue_v: 5, status_v: 5, progress: 90_000, ..Frame::default() });
    assert!(r.out().is_empty());
}

#[test]
fn guard_the_phone_choosing_this_computer_leaves_foreign_station_music_alone() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.base(Frame { active: Some("phone"), paused: false, ..Frame::default() });
    r.e.q.current = None;
    r.pick_station();
    r.speaker_frame(speaker_frame("99"));
    assert!(r.e.station_mode());
    r.out();
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 4, status_v: 4, ..Frame::default() });
    assert!(!r.e.station_mode());
    assert!(r.out().is_empty(), "чужую музыку не трогаем");
}

#[test]
fn guard_a_station_is_started_only_by_an_explicit_command() {
    // Токен есть, меню открывали: соединения с колонкой нет, ничего не отправлено.
    let mut r = Rig::with_station();
    r.e.q.current = None;
    r.cmd(Cmd::Speakers(Some("y0_test".into())));
    r.cmd(Cmd::Devices(true));
    r.e.handle(Msg::Stations(Ok(vec![(Station::for_test("m", "Мини"), true)])));
    r.e.tick();
    assert!(r.e.station_sent.is_none() && r.e.pending.is_none() && !r.e.station_mode());
    // Кадр от чужого соединения и запоздалый кадр до выбора не включают ничего.
    r.e.handle(Msg::Station { link: 1, event: SEvent::State(Box::new(speaker_frame("7"))) });
    assert!(r.e.station_sent.is_none() && !r.e.station_mode());

    // Управляем: обрыв, возвращение и чужое на колонке — ни одной команды.
    let mut r = Rig::at_station(0.0);
    r.speaker(SEvent::Offline);
    r.speaker_frame(glagol::Frame { playing: false, ..speaker_frame("7") });
    r.speaker_frame(glagol::Frame { playing: true, entity_id: "other".into(), ..speaker_frame("55") });
    r.e.tick();
    assert!(r.out().is_empty(), "продолжать и включать некому");
    assert!(r.e.paused, "и здесь тоже не заиграло");

    // Переподключение до ответа колонки не повторяет play: он ушёл один раз.
    let mut r = Rig::with_station();
    r.pick_station();
    assert_eq!(r.out().len(), 1);
    r.speaker(SEvent::Offline);
    r.speaker_frame(speaker_frame("99"));
    assert!(r.out().is_empty());
}

#[test]
fn guard_foreign_music_on_the_station_is_only_shown() {
    let mut r = Rig::at_station(0.0);
    assert_eq!(r.e.station_ours(), Some(true));
    // Список сменился сразу после нашего запуска: это ещё наше.
    r.speaker_frame(glagol::Frame { entity_id: "genre:rock".into(), ..speaker_frame("7") });
    assert_eq!(r.e.station_ours(), Some(true));
    // Позже кто-то включил своё (голос, телефон).
    r.e.age_station(Duration::from_secs(30));
    r.speaker_frame(glagol::Frame { entity_type: "ALBUM".into(), entity_id: "77".into(), ..speaker_frame("55") });
    assert_eq!(r.e.station_ours(), Some(false));
    r.e.sync();
    assert_eq!(r.shown().track.as_ref().map(|t| t.id.clone()).as_deref(), Some("55"), "показываем");
    assert!(r.out().is_empty() && r.drain().is_empty(), "а отвечать на него не отвечаем");
    // Наша новая команда снова делает музыку нашей.
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    r.cmd(Cmd::PlayList { source: Source::List { kind: crate::player::ListKind::Album, id: "5".into(), title: String::new() }, tracks: vec![t(1)], start: 0, after: After::Loop });
    assert_eq!(r.e.station_ours(), Some(true));
}

#[test]
fn our_sound_goes_on_until_the_station_really_plays() {
    let mut r = Rig::with_station();
    r.e.loaded = true;
    r.e.paused = false;
    r.e.held_pos = Some(61.0);
    r.pick_station();
    r.out();
    // Трек уже показан, но ещё грузится: перемотка сейчас пропала бы.
    r.speaker_frame(glagol::Frame { playing: false, progress_ms: 0, duration_ms: 0, ..speaker_frame("7") });
    assert!(!r.e.station_mode() && !r.e.paused && r.out().is_empty());
    r.speaker_frame(speaker_frame("7"));
    assert!(r.e.station_mode() && r.e.paused);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["rewind"]);
}

#[test]
fn a_station_holding_our_track_on_pause_is_asked_to_play_once() {
    let mut r = Rig::with_station();
    r.pick_station();
    r.out();
    let held = || glagol::Frame { playing: false, ..speaker_frame("7") };
    r.speaker_frame(held());
    assert!(r.out().is_empty(), "кадр мог прийти раньше, чем она выполнила команду");
    r.e.pending.as_mut().unwrap().age(Duration::from_secs(4));
    r.speaker_frame(held());
    r.speaker_frame(held());
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["play"]);
}

#[test]
fn choosing_another_station_while_waiting_stops_the_first() {
    let mut r = Rig::with_station();
    r.e.stations.push((Station::for_test("l", "Лайт"), true));
    r.pick_station();
    let first = r.e.station_sent.take().unwrap();
    r.cmd(Cmd::PlayOn(Some("station:l".into())));
    assert_eq!(first.try_iter().map(|c| command(&c).to_owned()).collect::<Vec<_>>(), ["playMusic", "stop"]);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["playMusic"]);
    // Та же колонка ещё раз — второй команды нет.
    r.cmd(Cmd::PlayOn(Some("station:l".into())));
    assert!(r.out().is_empty());
}

#[test]
fn next_works_when_the_station_does_not_know_its_next_track() {
    let mut r = Rig::at_station(0.0);
    r.e.age_station(Duration::from_secs(2));
    r.speaker_frame(glagol::Frame { next: None, ..speaker_frame("7") });
    r.cmd(Cmd::Next);
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["next"]);
    assert!(r.error().is_none());
}

#[test]
fn similar_music_after_a_single_track_is_still_ours() {
    let mut r = Rig::at_station(0.0);
    let single = || glagol::Frame { entity_type: "VARIOUS".into(), entity_id: "7".into(), ..speaker_frame("7") };
    r.speaker_frame(single());
    r.e.age_station(Duration::from_secs(20));
    r.speaker_frame(glagol::Frame { entity_type: "RADIO".into(), entity_id: "track:7".into(), ..speaker_frame("9") });
    assert_eq!(r.e.station_ours(), Some(true));
    r.speaker_frame(glagol::Frame { entity_type: "RADIO".into(), entity_id: "track:500".into(), ..speaker_frame("10") });
    assert_eq!(r.e.station_ours(), Some(false));
}

#[test]
fn guard_the_phone_choosing_this_computer_while_a_station_is_waited_for_wins() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.base(Frame { active: Some("phone"), paused: false, ..Frame::default() });
    r.pick_station();
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["playMusic"]);
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 4, status_v: 4, ..Frame::default() });
    // Колонка ответила уже после выбора на телефоне: музыка телефона к ней не уходит, сама она замолкает.
    r.speaker_frame(speaker_frame("7"));
    assert!(!r.e.station_mode() && r.e.pending.is_none());
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
    // То же, когда очередь телефона уже принята.
    let mut r = Rig::with_station();
    r.pick_station();
    r.out();
    r.e.phone_music = true;
    r.speaker_frame(speaker_frame("7"));
    assert!(!r.e.station_mode());
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["stop"]);
}

#[test]
fn a_station_opens_up_again_once_the_phone_no_longer_drives_the_music() {
    let phone = || {
        let mut r = Rig::receiver();
        r.e.speakers = Some("y0_test".into());
        r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
        r.phone_plays_here();
        assert!(r.e.phone_music);
        r
    };
    // Телефон забрал игру себе.
    let mut r = phone();
    r.frame(Frame { active: Some("phone"), paused: false, queue_v: 9, status_v: 9, ..Frame::default() });
    assert!(!r.e.phone_music);
    // Пауза и Play здесь: на волне это единственная кнопка, другой команды запуска нет.
    let mut r = phone();
    r.cmd(Cmd::PlayPause);
    assert!(r.e.phone_music, "одной паузы мало");
    r.cmd(Cmd::PlayPause);
    assert!(!r.e.phone_music);
    r.pick_station();
    assert_eq!(r.out().iter().map(command).collect::<Vec<_>>(), ["playMusic"]);
    // «Дальше» посреди музыки телефона её своей не делает.
    let mut r = phone();
    r.cmd(Cmd::Next);
    assert!(r.e.phone_music);
}

#[test]
fn guard_the_phone_starting_our_paused_music_takes_it_over_again() {
    let mut r = Rig::receiver();
    r.e.speakers = Some("y0_test".into());
    r.e.stations = vec![(Station::for_test("m", "Мини"), true)];
    r.base(Frame { active: Some("me"), paused: true, queue_by: "me", status_by: "me", ..Frame::default() });
    assert!(!r.e.phone_music);
    r.frame(Frame { active: Some("me"), paused: false, queue_by: "me", status_by: "phone", status_v: 5, ..Frame::default() });
    assert!(r.e.phone_music, "Play нажали на телефоне");
    // Пауза с телефона нашу музыку его музыкой не делает.
    let mut r = Rig::receiver();
    r.base(Frame { active: Some("me"), paused: false, queue_by: "me", status_by: "me", ..Frame::default() });
    r.frame(Frame { active: Some("me"), paused: true, queue_by: "me", status_by: "phone", status_v: 5, ..Frame::default() });
    assert!(!r.e.phone_music);
}

#[test]
fn unshuffle_restores_order_and_keeps_duplicates_and_added_tracks() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    let ids = |q: &QueueState| q.queue.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    let mut q = QueueState::default();
    q.prepare_play_list(vec![t(1), t(2), t(1), t(3)], 0, After::Loop);
    q.current = q.queue.pop_front();
    q.set_shuffle(true);
    q.enqueue(vec![t(9)], true);
    assert!(q.set_shuffle(false));
    assert_eq!(ids(&q), ["2", "1", "3", "9"]);
    assert!(!q.set_shuffle(false), "режим не сменился — порядок не трогаем");
}

#[test]
fn releasing_the_output_twice_keeps_the_place() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    e.loaded = true;
    e.paused = true;
    e.held_pos = Some(0.0);
    e.handle(Msg::Cmd(Cmd::Seek(25.0)));
    e.release_output();
    assert!(e.audio.is_none());
    assert_eq!(e.held_pos, Some(25.0), "повторное освобождение не сбрасывает место");
}

#[test]
fn unshuffle_continues_after_the_playing_track() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "t"})).unwrap();
    let mut q = QueueState::default();
    q.prepare_play_list((1..=6).map(t).collect(), 3, After::Loop);
    q.current = q.queue.pop_front();
    q.set_shuffle(true);
    q.set_shuffle(false);
    assert_eq!(q.queue.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["5", "6", "1", "2", "3"]);
}

#[test]
fn logout_pauses_and_drops_the_late_resume() {
    let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
    let track = crate::api::parse_track(&serde_json::json!({"id": 7, "title": "Track"})).unwrap();
    e.paused = false;
    e.resume_pending = true;
    e.reset();
    assert!(e.paused && !e.resume_pending);
    e.handle(Msg::Resume(0, Ok(Some(Resume { source: Source::Wave, tracks: vec![track], index: 0, position: 1.0 }))));
    assert!(e.q.current.is_none());
}

#[test]
fn next_track_does_not_inherit_the_finished_position() {
    let (mut sink, mut played) = rodio::Sink::new_idle();
    sink.append(rodio::buffer::SamplesBuffer::new(1, 44100, vec![0.0f32; 44100]));
    // С запасом: конец источника засчитывается чтением после последнего сэмпла, без него `clear()` ждал бы вечно.
    for _ in 0..50000 {
        played.next();
    }
    assert!(!sink.get_pos().is_zero());
    super::output::prepare_sink(&mut sink, || rodio::Sink::new_idle().0);
    assert!(sink.get_pos().is_zero() && sink.is_paused());
}

#[test]
fn lone_track_left_by_a_station_keeps_our_queue_and_replaces_the_stub_on_the_server() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.q.source = Source::Wave;
    r.e.q.list = None;
    r.e.q.queue.extend([t(8), t(9)]);
    r.e.loaded = true;
    let stub = Frame { active: Some("me"), paused: false, index: 0, queue_v: 2, status_v: 2, kind: "VARIOUS", entity: "7", ids: &["7"], ..Frame::default() };
    r.frame(stub);
    assert!(r.e.receiver.as_ref().unwrap().requested_for_test().is_none(), "трек наш: список не запрашивается");
    assert!(!r.e.paused && r.e.q.source == Source::Wave && r.e.q.list.is_none());
    assert_eq!(r.e.q.queue.len(), 2, "волна продолжается");
    r.e.receiver_report(false);
    let sent = r.drain();
    let queue = sent.iter().find(|m| action(m) == "update_player_state").map(|m| &m["update_player_state"]["player_state"]["player_queue"]).expect("наша очередь ушла");
    assert_eq!((queue["entity_type"].clone(), queue["playable_list"].as_array().unwrap().len()), ("RADIO".into(), 3));
}

#[test]
fn lone_foreign_track_takes_the_source_from_the_station_it_came_from() {
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.e.receiver.as_mut().unwrap().from_station = Some(("55".into(), "RADIO".into(), "user:onyourwave".into()));
    r.frame(Frame { active: Some("me"), paused: false, index: 0, queue_v: 2, status_v: 2, kind: "VARIOUS", entity: "55", ids: &["55"], ..Frame::default() });
    let (asked, _) = r.e.receiver.as_mut().unwrap().requested.take().expect("очередь запрошена");
    assert_eq!((asked.entity_type.as_str(), asked.entity_id.as_str()), ("RADIO", "user:onyourwave"));
}

#[test]
fn phone_changes_the_system_volume_and_sees_it_instead_of_the_players() {
    let mut r = Rig::receiver();
    r.cmd(Cmd::SystemVolume(Some(0.25)));
    r.phone_plays_here();
    let own = r.e.volume;
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, volume: 0.35, volume_by: "phone", ..Frame::default() });
    assert_eq!(r.shown().phone_volume, Some((0.35, 1)), "системе передан уровень телефона");
    assert_eq!((r.e.volume, r.e.device_volume()), (own, 0.35), "громкость плеера не тронута");
    // Клавиши компьютера: телефон узнаёт новый уровень.
    r.e.receiver.as_mut().unwrap().settled();
    r.drain();
    r.cmd(Cmd::SystemVolume(Some(0.6)));
    r.e.receiver_tick();
    let sent = r.drain();
    let v = sent.iter().find(|m| action(m).contains("volume")).expect("громкость ушла").to_string();
    assert!(v.contains("0.6"), "{v}");
}

#[test]
fn system_volume_replaces_the_players_own() {
    let mut r = Rig::receiver();
    r.cmd(Cmd::Volume(0.5));
    r.e.sync();
    assert_eq!((r.shown().volume, r.shown().shared_volume, r.e.gain()), (0.5, false, 0.25));
    r.cmd(Cmd::SystemVolume(Some(0.3)));
    r.e.sync();
    assert_eq!((r.shown().volume, r.shown().shared_volume, r.e.gain()), (0.3, true, 1.0), "второй громкости внутри нет");
    // Монитор по HDMI своей громкости не имеет: снова громкость плеера.
    r.cmd(Cmd::SystemVolume(None));
    r.e.sync();
    assert_eq!((r.shown().volume, r.shown().shared_volume, r.e.gain()), (0.5, false, 0.25));
}

#[test]
fn a_station_list_is_not_passed_on_to_a_lone_track_from_the_phone() {
    let mut r = Rig::at_station(0.0);
    r.e.age_station(Duration::from_secs(2));
    assert!(r.e.station_playing().is_some_and(|(_, kind, _)| kind == "RADIO"));
    r.speaker_frame(glagol::Frame { entity_type: "PLAYLIST".into(), entity_id: "1:2".into(), ..speaker_frame("7") });
    assert_eq!(r.e.station_playing(), None);
}

#[test]
fn a_late_hand_back_answer_does_not_replace_what_the_user_started_meanwhile() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let playing = || crate::api::ynison::Playing { entity_type: "VARIOUS".into(), entity_id: String::new(), track_ids: vec!["2".into()], index: 0, progress_ms: 0 };
    let answer = || Ok(Some(Resume { source: Source::Wave, tracks: vec![t(2)], index: 0, position: 0.0 }));
    // Включил другой список.
    let mut r = Rig::new();
    r.e.ask_handback(playing());
    let request = r.e.handback_request;
    r.e.api = None;
    r.cmd(Cmd::PlayList { source: Source::List { kind: crate::player::ListKind::Album, id: "1".into(), title: String::new() }, tracks: vec![t(9)], start: 0, after: After::Loop });
    r.e.handle(Msg::Handback(request, answer()));
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("9"));
    // Вышел из аккаунта.
    let mut r = Rig::new();
    r.e.ask_handback(playing());
    let request = r.e.handback_request;
    r.e.api = None;
    r.cmd(Cmd::Logout);
    r.e.handle(Msg::Handback(request, answer()));
    assert!(r.e.q.current.is_none() && !r.e.sh().loading);
}

#[test]
fn music_started_here_while_the_phone_queue_loads_is_not_replaced_by_it() {
    let t = |id: u32| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "durationMs": 200_000})).unwrap();
    let mut r = Rig::receiver();
    r.base(Frame::default());
    r.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    r.e.api = None;
    r.cmd(Cmd::PlayList { source: Source::List { kind: crate::player::ListKind::Album, id: "1".into(), title: String::new() }, tracks: vec![t(9)], start: 0, after: After::Loop });
    let res = Ok(Some(Resume { source: Source::Wave, tracks: vec![t(2)], index: 0, position: 0.0 }));
    r.e.handle(Msg::Received { request, paused: false, refresh: false, res });
    assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("9"));
    r.drain();
    r.e.receiver_report(false);
    assert_eq!(r.drain().iter().map(action).next(), Some("update_player_state"), "телефон узнаёт о выборе");
}

#[test]
fn a_queue_edit_from_the_phone_keeps_the_download_the_current_track_waits_for() {
    let mut r = Rig::receiver();
    r.phone_plays_here();
    r.e.loaded = false;
    r.e.prefetching = Some(PrefetchKey::current("2"));
    let tracks: Vec<_> = [2, 5].map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x"})).unwrap()).into();
    let request = r.e.receiver.as_ref().unwrap().request_for_test();
    let res = Ok(Some(Resume { source: Source::Wave, tracks, index: 0, position: 0.0 }));
    r.e.handle(Msg::Received { request, paused: false, refresh: true, res });
    assert!(r.e.q.queue.iter().any(|t| t.id == "5"), "очередь обновлена");
    assert!(r.e.prefetching == Some(PrefetchKey::current("2")));
}

#[test]
fn changing_mind_about_a_station_taken_with_nothing_of_ours_leaves_its_music_alone() {
    let mut r = Rig::with_station();
    r.e.q.current = None;
    r.pick_station();
    r.cmd(Cmd::PlayOn(None));
    r.speaker_frame(speaker_frame("99"));
    assert!(r.out().is_empty());
    assert!(r.e.pending.is_none() && !r.e.station_mode());
}

#[test]
fn a_failed_metadata_request_is_repeated_after_a_pause() {
    let mut r = Rig::controlling();
    let asked = |r: &Rig| r.e.remote.as_ref().unwrap().asked();
    assert!(asked(&r) > 0);
    r.e.handle(Msg::RemoteTracks(Err("сеть".into())));
    assert_eq!(asked(&r), 0);
    r.state(Some("phone"), false);
    assert_eq!(asked(&r), 0, "срок повтора не вышел");
    // Новых кадров нет: повторяет сам движок, когда срок вышел.
    r.e.check_remote();
    assert_eq!(asked(&r), 0);
    r.e.remote.as_mut().unwrap().retry_now();
    r.e.check_remote();
    assert!(asked(&r) > 0);
}

#[test]
fn a_track_that_failed_under_remote_control_does_not_look_loading_after_a_failed_hand_back() {
    let mut r = Rig::controlling();
    r.e.loaded = false;
    r.e.on_load_error("сеть".into());
    r.e.exit_remote(None);
    r.e.handle(Msg::Handback(r.e.handback_request, Err("сеть".into())));
    assert!(r.e.q.current.is_some() && !r.e.sh().loading);
}

#[test]
fn a_rejected_list_is_not_new_music() {
    let _flag = EXPLICIT.lock().unwrap_or_else(|e| e.into_inner());
    let list = |explicit: bool| Cmd::PlayList {
        source: Source::Wave,
        tracks: vec![crate::api::parse_track(&serde_json::json!({"id": 1, "title": "x", "explicit": explicit})).unwrap()],
        start: 0,
        after: After::Loop,
    };
    let r = Rig::receiver();
    let previous = crate::api::ALLOW_EXPLICIT.swap(false, std::sync::atomic::Ordering::Relaxed);
    let (rejected, accepted) = (r.e.brings_music(&list(true)), r.e.brings_music(&list(false)));
    crate::api::ALLOW_EXPLICIT.store(previous, std::sync::atomic::Ordering::Relaxed);
    assert!(!rejected && accepted);
    assert!(!r.e.brings_music(&Cmd::Jump(r.e.q.queue.len())));
}

#[test]
fn a_list_of_only_explicit_tracks_from_outside_leaves_the_music_as_it_was() {
    let _flag = EXPLICIT.lock().unwrap_or_else(|e| e.into_inner());
    let answer = || {
        let tracks: Vec<_> = [1, 2].map(|id| crate::api::parse_track(&serde_json::json!({"id": id, "title": "x", "explicit": true})).unwrap()).into();
        Ok(Some(Resume { source: Source::List { kind: crate::player::ListKind::Album, id: "1".into(), title: String::new() }, tracks, index: 0, position: 0.0 }))
    };
    let mut phone = Rig::receiver();
    phone.base(Frame::default());
    phone.frame(Frame { active: Some("me"), paused: false, queue_v: 2, status_v: 2, ..Frame::default() });
    let request = phone.e.receiver.as_ref().unwrap().request_for_test();
    let mut device = Rig::new();
    (phone.e.loaded, device.e.loaded) = (true, true);
    let previous = crate::api::ALLOW_EXPLICIT.swap(false, std::sync::atomic::Ordering::Relaxed);
    phone.e.handle(Msg::Received { request, paused: false, refresh: false, res: answer() });
    device.e.handle(Msg::Handback(device.e.handback_request, answer()));
    crate::api::ALLOW_EXPLICIT.store(previous, std::sync::atomic::Ordering::Relaxed);
    for r in [phone, device] {
        let s = r.e.sh();
        assert!(!s.loading && s.error.is_some());
        assert_eq!(r.e.q.current.as_ref().map(|t| t.id.as_str()), Some("7"));
    }
}
