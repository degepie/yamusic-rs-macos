//! Колонки Яндекса по их родному протоколу: список и ключ доступа — из облака, команды и состояние —
//! прямо с колонкой в локальной сети.

use std::net::IpAddr;

use serde_json::Value;

use super::Res;

/// Колонка аккаунта. Из ответа облака берём только нужное: рядом лежат координаты дома и закрытый ключ.
#[derive(Clone, PartialEq)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub platform: String,
    addrs: Vec<IpAddr>,
    port: u16,
    /// Сертификат колонки (DER): соединение принимаем только с ним.
    cert: Vec<u8>,
}

/// Что играет на колонке.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub playing: bool,
    /// Пусто — на колонке ничего нет.
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub progress_ms: u64,
    /// 0 — трек ещё загружается.
    pub duration_ms: u64,
    /// Как в Ynison: `RADIO`, `PLAYLIST`, `ALBUM`, `ARTIST`, `VARIOUS`.
    pub entity_type: String,
    pub entity_id: String,
    pub next: Option<String>,
    pub prev: Option<String>,
    /// От 0 до 1.
    pub volume: f32,
}

/// Колонки, которые есть в аккаунте. `token` — отдельный токен колонок (`auth::Access::Speakers`).
pub fn stations(_token: &str) -> Res<Vec<Station>> {
    Err("колонки: ещё не готово".into())
}

/// Отвечает ли колонка в этой сети (не дольше полутора секунд).
pub fn reachable(_station: &Station) -> bool {
    false
}

/// Включить `entity` с трека `start`. `None` — такое колонке не передать.
pub fn play(_entity_type: &str, _entity_id: &str, _start: Option<&str>) -> Option<Value> {
    None
}

pub fn pause() -> Value {
    Value::Null
}

pub fn resume() -> Value {
    Value::Null
}

pub fn next() -> Value {
    Value::Null
}

pub fn prev() -> Value {
    Value::Null
}

pub fn seek(_seconds: f32) -> Value {
    Value::Null
}

pub fn volume(_volume: f32) -> Value {
    Value::Null
}

#[cfg(test)]
impl Station {
    pub fn for_test(id: &str, name: &str) -> Self {
        Self { id: id.into(), name: name.into(), platform: "yandexmini".into(), addrs: Vec::new(), port: 0, cert: Vec::new() }
    }
}
