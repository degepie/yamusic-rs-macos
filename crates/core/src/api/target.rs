//! Ключи страниц, карточек и закрепов: `album:ID`, `artist:ID`, `playlist:UID:KIND`.

use std::fmt::Display;

pub fn album(id: impl Display) -> String {
    format!("album:{id}")
}

pub fn artist(id: impl Display) -> String {
    format!("artist:{id}")
}

pub fn clip(id: impl Display) -> String {
    format!("clip:{id}")
}

pub fn playlist(uid: impl Display, kind: impl Display) -> String {
    format!("playlist:{uid}:{kind}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(album(5), "album:5");
        assert_eq!(artist("7"), "artist:7");
        assert_eq!(clip(8), "clip:8");
        assert_eq!(playlist("10", 3), "playlist:10:3");
    }
}
