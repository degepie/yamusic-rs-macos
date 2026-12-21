//! Видеоклипы: полка исполнителя, лайкнутые клипы и ссылка на поток для плеера.

use reqwest::blocking::RequestBuilder;
use serde_json::Value;
use std::time::Duration;

use super::client::{short, token_allowed, Api};
use super::target;
use super::types::{s, str_of, Card, Res};

/// Страница плеера Яндекса: на macOS из неё берётся поток, на остальных системах её открывает браузер.
const PLAYER: &str = "https://frontend.vh.yandex.ru/player";
const PLAYER_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub id: String,
    pub title: String,
    pub artists: String,
    /// `uri` обложки с `%%` вместо размера.
    pub cover: Option<String>,
    pub duration: u64,
    pub explicit: bool,
    /// Пусто у клипов из `artist-clips`: узнаётся запросом `/clips`.
    pub player_id: String,
}

fn artist_names(v: Option<&Value>) -> String {
    let names: Vec<&str> = v.and_then(Value::as_array).into_iter().flatten().filter_map(|a| a.get("name")?.as_str()).collect();
    names.join(", ")
}

/// Блок `artist-clips`: клипы с отметкой доступности; недоступные пропускаются.
pub fn parse_artist_clips(v: &Value) -> Vec<Clip> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let data = item.get("data")?;
            let c = data.get("clip")?;
            if c.pointer("/contentRestrictions/available").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            Some(Clip {
                id: s(c.get("id"))?,
                title: c.get("title")?.as_str()?.to_string(),
                artists: artist_names(data.get("artists")),
                cover: c.pointer("/cover/uri").and_then(Value::as_str).map(String::from),
                duration: c.get("duration").and_then(Value::as_u64).unwrap_or(0),
                explicit: c.get("explicit").and_then(Value::as_bool).unwrap_or(false),
                player_id: String::new(),
            })
        })
        .collect()
}

/// Ответ `/clips?clipIds=` (массив) и `likes/clips` (поле `clips`).
pub fn parse_clips(v: &Value) -> Vec<Clip> {
    let list = v.get("clips").unwrap_or(v);
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            if c.get("available").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            Some(Clip {
                id: s(c.get("clipId"))?,
                title: c.get("title")?.as_str()?.to_string(),
                artists: artist_names(c.get("artists")),
                cover: c.get("thumbnail").and_then(Value::as_str).map(String::from),
                duration: c.get("duration").and_then(Value::as_u64).unwrap_or(0),
                explicit: c.get("explicit").and_then(Value::as_bool).unwrap_or(false),
                player_id: str_of(c, "playerId"),
            })
        })
        .collect()
}

/// Обложка клипа целиком (`mNxN` вписывает в рамку), а не квадрат: карточка 16:9 обрежет её сама.
pub fn clip_pic(uri: &str, size: u32) -> String {
    let size = [200, 300, 400, 600, 1000].into_iter().find(|&s| s >= size).unwrap_or(1000);
    let uri = uri.trim_start_matches("https://").trim_start_matches("http://");
    format!("https://{}", uri.replace("%%", &format!("m{size}x{size}")))
}

/// Карточка полки: длительность лежит в `year`, исполнители — в `subtitle`.
pub fn clip_card(c: &Clip) -> Card {
    let time = crate::fmt::mmss(c.duration as f32);
    Card {
        title: c.title.clone(),
        subtitle: c.artists.clone(),
        year: time.clone(),
        likes: None,
        covers: c.cover.iter().cloned().collect(),
        round: false,
        explicit: c.explicit,
        target: target::clip(&c.id),
        kind: "clip".into(),
        lines: [c.artists.clone(), time],
    }
}

/// Только цифры: id уходит в адрес запроса.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// Страница плеера клипа для браузера (Linux и Windows).
pub fn player_page(player_id: &str) -> Res<String> {
    if !valid_id(player_id) {
        return Err("у клипа нет плеера".into());
    }
    Ok(format!("{PLAYER}/{player_id}?from=ya-music"))
}

/// Ссылка на поток принимается, только если это https на Яндекс и плейлист HLS.
pub fn hls_allowed(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    token_allowed(&u) && u.username().is_empty() && u.password().is_none() && u.path().ends_with("/master.m3u8")
}

/// Ссылка HLS из HTML страницы плеера: в нём JSON с `"streams":[{"stream_type":…,"url":…}]`.
pub fn hls_from_player_html(html: &str) -> Res<String> {
    const MARK: &str = "\"stream_type\":\"HLS\"";
    let mut found = false;
    let mut rest = html;
    while let Some(at) = rest.find(MARK) {
        rest = &rest[at + MARK.len()..];
        // Адрес — первое поле `url` после метки, в пределах этого объекта.
        let Some(url_at) = rest.find("\"url\":") else { break };
        let obj_end = rest.find('}').unwrap_or(rest.len());
        if url_at > obj_end {
            continue;
        }
        found = true;
        let tail = rest[url_at + 6..].trim_start();
        if let Some(Ok(url)) = serde_json::Deserializer::from_str(tail).into_iter::<String>().next() {
            if hls_allowed(&url) {
                return Ok(url);
            }
        }
    }
    Err(if found { "ссылка на видео не подошла" } else { "у клипа нет потока HLS" }.into())
}

/// Ответ страницы плеера: 404 и 403 у недоступного клипа.
fn player_result(status: u16, html: &str) -> Res<String> {
    match status {
        200 => hls_from_player_html(html),
        403 | 404 => Err("клип недоступен".into()),
        n => Err(format!("HTTP {n}")),
    }
}

/// Запрос страницы плеера. Без токена и без заголовков Музыки: это сторонний для API сервис.
fn player_request(http: &reqwest::blocking::Client, player_id: &str) -> Res<RequestBuilder> {
    if !valid_id(player_id) {
        return Err("у клипа нет плеера".into());
    }
    Ok(http.get(format!("{PLAYER}/{player_id}")).query(&[("service", "ya-music"), ("from", "ya-music")]).timeout(PLAYER_TIMEOUT))
}

impl Api {
    /// Клипы исполнителя для полки страницы.
    pub fn artist_clips(&self, artist_id: &str) -> Res<Vec<Clip>> {
        Ok(parse_artist_clips(&self.get_raw(&format!("/artists/{artist_id}/blocks/artist-clips?page=0&pageSize=30"))?))
    }

    /// Лайкнутые клипы для «Коллекции».
    pub fn liked_clips(&self, uid: &str) -> Res<Vec<Clip>> {
        Ok(parse_clips(&self.get_raw(&format!("/users/{uid}/likes/clips?page=0&pageSize=30"))?))
    }

    /// Клип по id вместе с `playerId`.
    pub fn clip(&self, id: &str) -> Res<Clip> {
        if !valid_id(id) {
            return Err("клип не найден".into());
        }
        parse_clips(&self.get_raw(&format!("/clips?clipIds={id}"))?).into_iter().next().ok_or_else(|| "клип недоступен".to_string())
    }

    /// Свежая подписанная ссылка на HLS. Живёт недолго: получать перед каждым показом, не хранить и не писать в лог.
    pub fn clip_hls(&self, player_id: &str) -> Res<String> {
        let resp = player_request(&self.http, player_id)?.send().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        let status = resp.status().as_u16();
        let html = resp.text().map_err(|e| format!("сеть: {}", crate::config::chain(&e)))?;
        player_result(status, &html).map_err(|e| short(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(streams: &str) -> String {
        format!("<html><script>{{\"content\":{{\"auto_fields\":{{}},\"streams\":[{streams}]}}}}</script></html>")
    }

    const HLS: &str = r#"{"stream_type":"HLS","url":"https://strm.yandex.ru/vod/x/y/master.m3u8"}"#;
    const DASH: &str = r#"{"stream_type":"DASH","url":"https://strm.yandex.ru/vod/x/y/manifest.mpd"}"#;

    #[test]
    fn artist_clips_skip_unavailable() {
        let v = json!({"items": [
            {"type": "clip", "data": {
                "clip": {"id": 11, "title": "Песня", "cover": {"uri": "https://avatars.yandex.net/get-music-content/1/a/%%"},
                         "duration": 263, "explicit": true, "contentRestrictions": {"available": true}},
                "artists": [{"id": 1, "name": "Группа"}, {"id": 2, "name": "Гость"}]}},
            {"type": "clip", "data": {
                "clip": {"id": 12, "title": "Закрыт", "duration": 100, "contentRestrictions": {"available": false}},
                "artists": []}},
            {"type": "clip", "data": {"clip": {"title": "Без id"}}}
        ], "pager": {"page": 0, "perPage": 3, "total": 3}});
        let clips = parse_artist_clips(&v);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].id, "11");
        assert_eq!(clips[0].artists, "Группа, Гость");
        assert!(clips[0].explicit && clips[0].player_id.is_empty());
        assert_eq!(clips[0].duration, 263);
    }

    #[test]
    fn clips_by_id_and_liked_have_player() {
        let list = json!([{"clipId": 5, "title": "Клип", "playerId": "777", "thumbnail": "avatars.yandex.net/x/%%",
                           "duration": 61, "trackIds": [1, 2], "artists": [{"name": "Имя"}], "explicit": false}]);
        let one = parse_clips(&list);
        assert_eq!(one[0].id, "5");
        assert_eq!(one[0].player_id, "777");
        assert_eq!(parse_clips(&json!({"clips": list, "pager": {"total": 1}})), one);
        assert!(parse_clips(&json!([{"clipId": 6, "title": "Т", "available": false}])).is_empty());
        assert!(parse_clips(&Value::Null).is_empty());
    }

    #[test]
    fn track_knows_its_clips() {
        let t = crate::api::parse_track(&json!({"id": 1, "title": "Т", "clipIds": [5, "6"]})).unwrap();
        assert_eq!(t.clip_id.map(|id| id.get()), Some(5));
        assert!(crate::api::parse_track(&json!({"id": 2, "title": "Т"})).unwrap().clip_id.is_none());
        assert!(crate::api::parse_track(&json!({"id": 2, "title": "Т", "clipIds": []})).unwrap().clip_id.is_none());
    }

    #[test]
    fn card_is_wide_clip() {
        let c = Clip { id: "9".into(), title: "К".into(), artists: "А".into(), cover: Some("h/%%".into()), duration: 263, explicit: true, player_id: String::new() };
        let card = clip_card(&c);
        assert_eq!((card.target.as_str(), card.kind.as_str(), card.year.as_str()), ("clip:9", "clip", "04:23"));
        assert!(card.explicit);
        assert_eq!(clip_pic("https://avatars.yandex.net/get-music-content/1/a/%%", 450), "https://avatars.yandex.net/get-music-content/1/a/m600x600");
    }

    #[test]
    fn hls_is_taken_from_player_page() {
        assert_eq!(hls_from_player_html(&page(&format!("{DASH},{HLS}"))).unwrap(), "https://strm.yandex.ru/vod/x/y/master.m3u8");
        // Экранирование JSON раскрывается.
        let escaped = page(r#"{"stream_type":"HLS","url":"https:\/\/strm.yandex.ru\/a\/master.m3u8?sign=1\u0026b=2"}"#);
        assert_eq!(hls_from_player_html(&escaped).unwrap(), "https://strm.yandex.ru/a/master.m3u8?sign=1&b=2");
    }

    #[test]
    fn no_hls_in_page() {
        assert_eq!(hls_from_player_html(&page(DASH)).unwrap_err(), "у клипа нет потока HLS");
        assert_eq!(hls_from_player_html("<html></html>").unwrap_err(), "у клипа нет потока HLS");
        // Метка есть, а адреса в этом объекте нет: следующий объект не подбирается.
        let tail = page(r#"{"stream_type":"HLS"},{"url":"https://strm.yandex.ru/q/master.m3u8"}"#);
        assert!(hls_from_player_html(&tail).is_err());
    }

    #[test]
    fn foreign_hosts_are_refused() {
        for url in [
            "https://evil.example/master.m3u8",
            "https://yandex.ru.evil.example/a/master.m3u8",
            "http://strm.yandex.ru/a/master.m3u8",
            "https://user:pw@strm.yandex.ru/a/master.m3u8",
            "https://strm.yandex.ru/a/manifest.mpd",
            "file:///etc/master.m3u8",
        ] {
            assert!(!hls_allowed(url), "{url}");
            let html = page(&format!(r#"{{"stream_type":"HLS","url":"{url}"}}"#));
            assert_eq!(hls_from_player_html(&html).unwrap_err(), "ссылка на видео не подошла", "{url}");
        }
        // Чужой хост не мешает найти настоящий поток дальше.
        let two = page(&format!(r#"{{"stream_type":"HLS","url":"https://evil.example/master.m3u8"}},{HLS}"#));
        assert!(hls_from_player_html(&two).is_ok());
        assert!(hls_allowed("https://strm.yandex.net/a/b/master.m3u8"));
    }

    #[test]
    fn unavailable_clip_and_statuses() {
        assert_eq!(player_result(404, "").unwrap_err(), "клип недоступен");
        assert_eq!(player_result(403, "").unwrap_err(), "клип недоступен");
        assert_eq!(player_result(500, "").unwrap_err(), "HTTP 500");
        assert!(player_result(200, &page(HLS)).is_ok());
    }

    #[test]
    fn player_request_has_no_token() {
        // Даже если у общего клиента были бы заголовки по умолчанию, токен API туда не попадает.
        let http = reqwest::blocking::Client::new();
        let req = player_request(&http, "2277481777808064488").unwrap().build().unwrap();
        assert_eq!(req.url().as_str(), "https://frontend.vh.yandex.ru/player/2277481777808064488?service=ya-music&from=ya-music");
        assert!(req.headers().get("Authorization").is_none());
        assert!(req.headers().get("X-Yandex-Music-Client").is_none());
        assert!(player_request(&http, "1/../x").is_err());
        assert!(player_request(&http, "").is_err());
        assert_eq!(player_page("55").unwrap(), "https://frontend.vh.yandex.ru/player/55?from=ya-music");
        assert!(player_page("5?x").is_err());
    }
}
