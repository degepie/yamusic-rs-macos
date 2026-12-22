//! Общий HTTP-клиент процесса: один пул соединений, один фоновый поток tokio и один разбор системных корней TLS.

use reqwest::blocking::Client;
use std::sync::LazyLock;
use std::time::Duration;

/// Клиент без общего таймаута и без User-Agent: каждое место ставит свой таймаут через
/// `RequestBuilder::timeout`, а User-Agent, если нужен, — заголовком запроса.
pub fn http() -> Client {
    static HTTP: LazyLock<Client> = LazyLock::new(|| {
        Client::builder().connect_timeout(Duration::from_secs(10)).gzip(true).build().expect("http client")
    });
    HTTP.clone()
}

/// Сколько поток аудио может молчать.
pub const STREAM_TIMEOUT: Duration = Duration::from_secs(30);

/// Клиент для аудио: таймаут клиента считается от чтения к чтению, а `RequestBuilder::timeout` ограничил бы
/// всю загрузку, и длинный трек обрывался бы каждые 30 секунд.
pub fn stream() -> Client {
    static STREAM: LazyLock<Client> = LazyLock::new(|| {
        Client::builder().timeout(STREAM_TIMEOUT).connect_timeout(Duration::from_secs(10)).build().expect("stream http client")
    });
    STREAM.clone()
}
