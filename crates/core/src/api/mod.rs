//! Неофициальный API Яндекс Музыки.

pub mod auth;
pub mod catalog;
pub mod clips;
pub mod client;
pub mod collection;
pub mod drift;
pub mod history;
pub mod landing;
pub mod genius;
pub mod glagol;
pub mod musixmatch;
pub mod netease;
pub mod links;
pub mod lyrics_ext;
pub mod lyrics_translate;
pub mod target;
pub mod types;
pub mod wave;
pub mod ynison;

pub mod landing_classic;

pub use catalog::genre_names;
pub use client::{iso_now, set_lang, Api, StreamUrl, CLASSIC, LYRICS_EXT, QUALITY, STOPPED};

/// Запросы к сторонним сервисам текстов (LRCLIB, Genius, NetEase): клиент назван, как они просят; таймаут общий.
pub(crate) const EXT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
pub(crate) fn ext_user_agent() -> String {
    format!("yamusic-rs/{} (+https://github.com/degepie/yamusic-rs-macos)", env!("CARGO_PKG_VERSION"))
}
pub use collection::{Upload, ADD_TO_END, UPLOAD_LIMIT};
pub use types::{
    album_card, album_kind_word, artist_card, pic, pic_wide, playlist_card, Account, Album, AlbumAbout, Artist, ArtistFull, Batch, Card, Collection,
    Lyrics, Mood, Named, Pin, Playlist, RadioStation, Res, Search, SearchHistoryEntry, SearchLanding, SyncLine, Track, TrackInfo, VibeRoom, WaveSession, WaveSettingGroup, WheelItem,
    WAVE,
};
pub use wave::{allow_explicit, session_event, wave_key, ALLOW_EXPLICIT, LESS_AI};

pub(crate) use types::parse_artist;

pub use types::parse_track;
