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
