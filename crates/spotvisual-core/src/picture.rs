//! Words that act out their meaning on screen.

use crate::timeline::{Palette, Rgb};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Picture {
    Rain,
    Fire,
    Fall,
    Stars,
}

const fn p(f: u32, b: u32, a: u32) -> Palette {
    Palette {
        foreground: Rgb::hex(f),
        background: Rgb::hex(b),
        accent: Rgb::hex(a),
    }
}

/// In the order of [`Picture`].
pub(crate) const PALETTES: [Palette; 4] = [
    p(0xF4FBFF, 0x0E2A47, 0x9FD4FF), // rain at night
    p(0xFFE9B8, 0x1C0603, 0xFF7A18), // embers
    p(0x1721EC, 0xE5FA25, 0x0A0A0A), // cobalt on acid yellow
    p(0xE6ECFF, 0x111A4A, 0xA9C0FF), // night sky
];

impl Picture {
    pub const ALL: [Picture; 4] = [Picture::Rain, Picture::Fire, Picture::Fall, Picture::Stars];

    /// English and Indonesian words with a picture.
    fn words(self) -> &'static [&'static str] {
        match self {
            Picture::Rain => &[
                "rain", "rains", "raining", "rainy", "storm", "storms", "hujan", "gerimis", "badai",
            ],
            Picture::Fire => &[
                "fire", "fires", "burn", "burns", "burning", "flame", "flames", "api", "terbakar",
                "membara",
            ],
            Picture::Fall => &[
                "fall", "falls", "falling", "fallin", "fell", "fallen", "jatuh", "terjatuh",
            ],
            Picture::Stars => &[
                "night",
                "nights",
                "tonight",
                "star",
                "stars",
                "starlight",
                "malam",
                "bintang",
            ],
        }
    }

    /// The picture of a sung word, whatever its case and punctuation.
    pub fn of(word: &str) -> Option<Self> {
        let w = word.trim_matches(|c: char| !c.is_alphanumeric());
        Self::ALL
            .into_iter()
            .find(|p| p.words().iter().any(|k| k.eq_ignore_ascii_case(w)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_found_whole_and_in_any_case() {
        assert_eq!(Picture::of("Rain,"), Some(Picture::Rain));
        assert_eq!(Picture::of("(HUJAN)"), Some(Picture::Rain));
        assert_eq!(Picture::of("burning"), Some(Picture::Fire));
        assert_eq!(Picture::of("jatuh"), Some(Picture::Fall));
        assert_eq!(Picture::of("Malam..."), Some(Picture::Stars));
        for other in ["train", "firefly", "", "夜", "—"] {
            assert_eq!(Picture::of(other), None, "{other}");
        }
    }
}
