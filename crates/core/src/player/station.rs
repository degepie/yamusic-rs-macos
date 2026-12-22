//! Соединение с колонкой: открыто, только пока мы ею управляем. Поток читает состояние, отправляет
//! команды и сам переподключается; при закрытии `Link` завершается.
// Каркас: снять вместе с подключением к движку.
#![allow(dead_code)]

use std::sync::mpsc::{self, Sender};

use serde_json::Value;

use crate::api::glagol::{Frame, Station};

use super::Msg;

pub(super) enum Event {
    /// Состояние колонки: первое сразу после подключения, дальше примерно раз в секунду.
    State(Box<Frame>),
    /// Связь оборвалась, идут попытки подключиться снова.
    Offline,
    /// Подключиться не удалось, поток завершился. Текст — для человека.
    Gone(String),
    /// Колонка не выполнила команду, соединение живо.
    Rejected(String),
}

/// Сторона движка: команды уходят на колонку, закрытие `Link` останавливает поток.
pub(super) struct Link {
    pub id: u64,
    out: Sender<Value>,
}

impl Link {
    /// Команда из `api::glagol` (`play`, `pause`, …).
    pub fn send(&self, command: Value) {
        let _ = self.out.send(command);
    }

    /// Вместо сокета: что ушло бы на колонку, читает тест.
    #[cfg(test)]
    pub fn detached(id: u64) -> (Link, mpsc::Receiver<Value>) {
        let (out, rx) = mpsc::channel();
        (Link { id, out }, rx)
    }
}

pub(super) fn open(id: u64, _token: String, station: Station, events: Sender<Msg>) -> Link {
    let (out, _commands) = mpsc::channel();
    let _ = events.send(Msg::Station { link: id, event: Event::Gone(format!("«{}» не отвечает", station.name)) });
    Link { id, out }
}
