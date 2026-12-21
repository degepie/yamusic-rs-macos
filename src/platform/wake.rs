//! Второй запуск говорит первому по сокету единственного экземпляра (Linux, macOS):
//! «покажи окно» или «открой ссылку».

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

/// Длиннее не читаем: сокет открыт любому процессу пользователя, а ссылка короткая.
const MAX: u64 = 2048;

/// Отправить ссылку, а без неё — просьбу показать окно.
pub fn send(path: &Path, link: Option<&str>) {
    if let Ok(mut s) = UnixStream::connect(path) {
        let _ = s.write_all(link.unwrap_or("show").as_bytes());
    }
}

/// Звать `f` из фонового потока: `None` — показать окно, `Some` — открыть ссылку.
/// Пустое соединение — это проверка из `claim_instance`, на неё не реагируем.
pub fn serve(listener: UnixListener, f: impl Fn(Option<String>) + Send + 'static) {
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            // Молчащий клиент не должен держать поток.
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let mut buf = Vec::new();
            let _ = Read::take(&mut s, MAX).read_to_end(&mut buf);
            match String::from_utf8_lossy(&buf).as_ref() {
                "" => {}
                "show" => f(None),
                link => f(Some(link.to_string())),
            }
        }
    });
}
