//! Чистый звуковой тракт: декодирование, поток, ресемплинг, эквалайзер, кроссфейд, аудиовыход.

pub mod ahead;
pub mod decode;
pub mod eq;
pub mod fade;
pub mod flac;
#[cfg(target_os = "macos")]
pub mod hal;
pub mod output;
pub mod stream;
