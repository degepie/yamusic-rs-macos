//! Общий HTTP-клиент процесса: один пул соединений, один фоновый поток tokio и один разбор системных корней TLS.

use reqwest::blocking::{Client, ClientBuilder};
use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// Настройка TLS на весь процесс: корни системы и вшитые. Чтение системных занимает на macOS до 0,2 с,
/// а tungstenite и reqwest сами читали бы их для каждого соединения и клиента.
pub fn tls() -> Arc<ClientConfig> {
    static TLS: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
        let mut roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(config)
    });
    TLS.clone()
}

fn client() -> ClientBuilder {
    let mut tls = (*tls()).clone();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Client::builder().use_preconfigured_tls(tls)
}

/// Клиент без общего таймаута и без User-Agent: каждое место ставит свой таймаут через
/// `RequestBuilder::timeout`, а User-Agent, если нужен, — заголовком запроса.
pub fn http() -> Client {
    static HTTP: LazyLock<Client> = LazyLock::new(|| {
        client().connect_timeout(Duration::from_secs(10)).gzip(true).build().expect("http client")
    });
    HTTP.clone()
}

/// Сколько поток аудио может молчать.
pub const STREAM_TIMEOUT: Duration = Duration::from_secs(30);

/// Клиент для аудио: таймаут клиента считается от чтения к чтению, а `RequestBuilder::timeout` ограничил бы
/// всю загрузку, и длинный трек обрывался бы каждые 30 секунд.
pub fn stream() -> Client {
    static STREAM: LazyLock<Client> = LazyLock::new(|| {
        client().timeout(STREAM_TIMEOUT).connect_timeout(Duration::from_secs(10)).build().expect("stream http client")
    });
    STREAM.clone()
}
