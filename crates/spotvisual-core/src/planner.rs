//! Deterministic procedural composition planner.

use crate::cover;
use crate::hash::{Rng, fingerprint, fnv1a64};
use crate::lyrics::{
    MAX_LINES, MAX_WORDS_PER_LINE, TimedLine, TimedLyrics, estimate_words, join_words,
};
use crate::model::Track;
use crate::picture::Picture;
use crate::timeline::{
    Effect, MAX_DURATION_MS, MAX_SCENES, Palette, Rgb, SCHEMA_VERSION, Scene, Timeline,
    TimelineError,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use thiserror::Error;

pub const PLANNER_VERSION: &str = "procedural-v8";

/// Lines with more words are split into chunks of `CHUNK_WORDS`.
const SPLIT_ABOVE_WORDS: usize = 8;
const CHUNK_WORDS: usize = 6;
/// Gaps at least this long become an ambient (instrumental) scene.
const AMBIENT_GAP_MS: u64 = 2_500;
/// Background colour may change at most once per this interval (no strobing:
/// stays well below 3 flashes/second).
const MIN_BACKGROUND_HOLD_MS: u64 = 700;
const UNKNOWN_DURATION_TAIL_MS: u64 = 4_000;
const NO_LYRICS_DURATION_MS: u64 = 180_000;
/// Longest time for the title card at the start and the closing card.
const CARD_MS: u64 = 8_000;
/// A shorter rest after the last line gets no closing card.
const MIN_OUTRO_MS: u64 = 1_500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Pick effects from lyric structure, karaoke and match cut included.
    #[default]
    Adaptive,
    /// Low motion, editorial effects only.
    Calm,
    /// Favors punchy effects.
    Energetic,
    /// Sing-along: one steady line at a time, sung word highlighted.
    Karaoke,
    /// Text match cut: a page of the song's lines, sung word highlighted in
    /// the centre, a new page on every word.
    MatchCut,
    /// A typed page.
    Typewriter,
    /// Neon tubes that light up word by word.
    Neon,
    /// Rolling film credits.
    Credits,
    /// Written by hand.
    Handwritten,
    /// A flight through a tunnel of lyrics.
    WordTunnel,
    /// A street between houses made of lyrics.
    City,
    /// A comic page.
    Comic,
    /// Letters cut out of magazines.
    CutOut,
    /// A split-flap departure board.
    Board,
    /// A platform game.
    Arcade,
}

impl Preset {
    pub const ALL: [Preset; 15] = [
        Preset::Adaptive,
        Preset::Calm,
        Preset::Energetic,
        Preset::Karaoke,
        Preset::MatchCut,
        Preset::Typewriter,
        Preset::Neon,
        Preset::Credits,
        Preset::Handwritten,
        Preset::WordTunnel,
        Preset::City,
        Preset::Comic,
        Preset::CutOut,
        Preset::Board,
        Preset::Arcade,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Adaptive => "Adaptive",
            Preset::Calm => "Calm",
            Preset::Energetic => "Club",
            Preset::Karaoke => "Karaoke",
            Preset::MatchCut => "Match cut",
            Preset::Typewriter => "Typewriter",
            Preset::Neon => "Neon",
            Preset::Credits => "Film credits",
            Preset::Handwritten => "Handwritten",
            Preset::WordTunnel => "3D tunnel",
            Preset::City => "3D city",
            Preset::Comic => "Comic",
            Preset::CutOut => "Cut-out letters",
            Preset::Board => "Departure board",
            Preset::Arcade => "Arcade",
        }
    }

    /// The effect of a style that uses only one.
    fn only(self) -> Option<Effect> {
        Some(match self {
            Preset::Karaoke => Effect::Karaoke,
            Preset::MatchCut => Effect::MatchCut,
            Preset::Typewriter => Effect::Typewriter,
            Preset::Neon => Effect::Neon,
            Preset::Credits => Effect::Credits,
            Preset::Handwritten => Effect::Handwritten,
            Preset::WordTunnel => Effect::WordTunnel,
            Preset::City => Effect::City,
            Preset::Comic => Effect::Comic,
            Preset::CutOut => Effect::CutOut,
            Preset::Board => Effect::Board,
            Preset::Arcade => Effect::Arcade,
            Preset::Adaptive | Preset::Calm | Preset::Energetic => return None,
        })
    }

    /// Whether the style mixes effects, so that the effect mix applies.
    pub fn is_mixed(self) -> bool {
        self.only().is_none()
    }
}

/// Colour family the planner picks scene palettes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Saturated poster colours.
    #[default]
    Vivid,
    /// Light and neon text on dark backgrounds.
    Dark,
    /// Black, white and grey.
    Mono,
    /// Colours of the album cover; vivid when there is none.
    Album,
}

impl Theme {
    pub const ALL: [Theme; 4] = [Theme::Vivid, Theme::Dark, Theme::Mono, Theme::Album];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Vivid => "Vivid",
            Theme::Dark => "Dark",
            Theme::Mono => "Mono",
            Theme::Album => "Album cover",
        }
    }

    pub fn palettes(self) -> &'static [Palette] {
        match self {
            Theme::Vivid | Theme::Album => &PALETTES,
            Theme::Dark => &DARK_PALETTES,
            Theme::Mono => &MONO_PALETTES,
        }
    }
}

/// Printed pages for the match cut (ink, paper, highlighter).
fn print_palettes(theme: Theme) -> &'static [Palette] {
    match theme {
        Theme::Vivid | Theme::Album => {
            const {
                &[
                    p(0x0B0B0B, 0xF6F6F4, 0xF2FF45), // white stock, lime marker
                    p(0x0B0B0B, 0xEBEBE8, 0xF2FF45), // grey stock
                    p(0x12100C, 0xF4EFE2, 0xFFE93B), // warm stock, yellow marker
                ]
            }
        }
        Theme::Dark => {
            const {
                &[
                    p(0xEDEDE8, 0x161616, 0xF2FF45),
                    p(0xE8E4DA, 0x1B1915, 0xFFE93B),
                ]
            }
        }
        Theme::Mono => {
            const {
                &[
                    p(0x101010, 0xF6F6F6, 0x101010),
                    p(0x101010, 0xE6E6E6, 0x101010),
                ]
            }
        }
    }
}

/// Colours of the effects with a surface of their own.
fn own_palettes(effect: Effect, theme: Theme) -> Option<&'static [Palette]> {
    let mono = theme == Theme::Mono;
    let dark = theme == Theme::Dark;
    Some(match effect {
        Effect::MatchCut => print_palettes(theme),
        Effect::Picture if mono => const { &[p(0xF5F5F5, 0x101010, 0x9A9A9A)] },
        Effect::Picture => &crate::picture::PALETTES,
        Effect::Typewriter if mono => const { &[p(0x111111, 0xF4F4F4, 0x565656)] },
        Effect::Typewriter if dark => const { &[p(0xE9E4D6, 0x1A1814, 0xFF7A5C)] },
        Effect::Typewriter => const { &[p(0x1A1A1A, 0xF3EFE4, 0xB3261E)] },
        Effect::Neon if mono => const { &[p(0xFFFFFF, 0x0C0C0C, 0xBFBFBF)] },
        Effect::Neon => {
            const {
                &[
                    p(0xFFE3F3, 0x140B1E, 0xFF3DAE), // pink tube
                    p(0xE0FBFF, 0x08131C, 0x19D3FF), // blue tube
                    p(0xFFF3D6, 0x1A0D0A, 0xFF7A1A), // orange tube
                ]
            }
        }
        Effect::Credits if mono => const { &[p(0xEEEEEE, 0x080808, 0xAAAAAA)] },
        Effect::Credits => const { &[p(0xF2EAD8, 0x090909, 0xE3B65B)] },
        Effect::Handwritten if mono => const { &[p(0x151515, 0xFAFAFA, 0x6A6A6A)] },
        Effect::Handwritten if dark => const { &[p(0xF2F5EE, 0x1F3B33, 0xFFE27A)] },
        Effect::Handwritten => const { &[p(0x1E3A8A, 0xFBFAF3, 0xD9364F)] },
        Effect::City if mono => const { &[p(0xFFFFFF, 0x0A0A0A, 0xBFBFBF)] },
        Effect::City if dark => const { &[p(0xF2FBFF, 0x050A18, 0x19D3FF)] },
        Effect::City => {
            const {
                &[
                    p(0xFFFFFF, 0x0B0720, 0xF2FF45), // yellow over violet dusk
                    p(0xFFFFFF, 0x12061C, 0xFF7AC6), // pink dusk
                ]
            }
        }
        // The word, the page behind the burst, the burst.
        Effect::Comic if mono => const { &[p(0x111111, 0xD8D8D8, 0x5A5A5A)] },
        Effect::Comic if dark => const { &[p(0xFFD400, 0x1B1464, 0xFF4D5E)] },
        Effect::Comic => {
            const {
                &[
                    p(0x0B4FC4, 0xFFD400, 0xD90F2A), // blue in red on yellow
                    p(0xB3122A, 0x7FDCF5, 0x1F3BB3), // red in blue on sky
                    p(0x3B12A3, 0xFF9BC8, 0x7A2BD6), // violet on pink
                ]
            }
        }
        Effect::CutOut if mono => const { &[p(0x111111, 0xD6D6D6, 0x565656)] },
        Effect::CutOut if dark => const { &[p(0xF1EADC, 0x2A2622, 0xFF7A5C)] },
        Effect::CutOut => const { &[p(0x111111, 0xD9CDB8, 0xA81C14)] },
        Effect::Board if mono => const { &[p(0xF5F5F5, 0x121212, 0xA8A8A8)] },
        Effect::Board => const { &[p(0xF5F5F0, 0x15161A, 0xFFD23F)] },
        Effect::Arcade if mono => const { &[p(0xF5F5F5, 0x101010, 0xA8A8A8)] },
        Effect::Arcade => {
            const {
                &[
                    p(0x66F6FF, 0x140A33, 0xFF6AB4), // pink over violet night
                    p(0xFFF2B0, 0x06263A, 0xFF9A4D), // orange over blue night
                ]
            }
        }
        _ => return None,
    })
}

/// Palettes to plan with, with the album cover worked in for that theme.
struct Colours<'a> {
    theme: Theme,
    cover: Option<&'a [Palette]>,
}

impl Colours<'_> {
    /// Palettes for ordinary scenes, or for one effect with its own surface.
    fn of(&self, effect: Option<Effect>) -> Vec<Palette> {
        let cover = self
            .cover
            .filter(|c| self.theme == Theme::Album && c.len() > 1);
        let own = effect.and_then(|e| own_palettes(e, self.theme));
        match (own, cover) {
            (None, Some(c)) => c.to_vec(),
            (None, None) => self.theme.palettes().to_vec(),
            (Some(own), None) => own.to_vec(),
            // Keep the surface, take the accent from the cover if it shows up.
            (Some(own), Some(c)) => {
                let accents = c.iter().flat_map(|c| [c.accent, c.background]);
                let tinted = |p: &Palette| Palette {
                    accent: accents
                        .clone()
                        .find(|a| a.contrast(p.background) >= 3.0)
                        .unwrap_or(p.accent),
                    ..*p
                };
                own.iter().map(tinted).collect()
            }
        }
    }
}

/// Groups of effects the user can turn off or ask for more often.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    BigWords,
    Lines,
    WordWall,
    Tunnel,
    Trails,
    ColourFlip,
    Travel,
    Karaoke,
    MatchCut,
    Typewriter,
    Neon,
    Credits,
    Handwritten,
    Pictures,
    WordTunnel,
    City,
    Comic,
    CutOut,
    Board,
    Arcade,
}

impl EffectKind {
    pub const ALL: [EffectKind; 20] = [
        EffectKind::BigWords,
        EffectKind::Lines,
        EffectKind::WordWall,
        EffectKind::Tunnel,
        EffectKind::Trails,
        EffectKind::ColourFlip,
        EffectKind::Travel,
        EffectKind::Karaoke,
        EffectKind::MatchCut,
        EffectKind::Typewriter,
        EffectKind::Neon,
        EffectKind::Credits,
        EffectKind::Handwritten,
        EffectKind::Pictures,
        EffectKind::WordTunnel,
        EffectKind::City,
        EffectKind::Comic,
        EffectKind::CutOut,
        EffectKind::Board,
        EffectKind::Arcade,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EffectKind::BigWords => "Big words",
            EffectKind::Lines => "Full lines",
            EffectKind::WordWall => "Word wall",
            EffectKind::Tunnel => "Tunnel",
            EffectKind::Trails => "Trails",
            EffectKind::ColourFlip => "Colour flip",
            EffectKind::Travel => "Moving words",
            EffectKind::Karaoke => "Karaoke",
            EffectKind::MatchCut => "Match cut",
            EffectKind::Typewriter => "Typewriter",
            EffectKind::Neon => "Neon",
            EffectKind::Credits => "Film credits",
            EffectKind::Handwritten => "Handwritten",
            EffectKind::Pictures => "Word pictures",
            EffectKind::WordTunnel => "3D tunnel",
            EffectKind::City => "3D city",
            EffectKind::Comic => "Comic",
            EffectKind::CutOut => "Cut-out letters",
            EffectKind::Board => "Departure board",
            EffectKind::Arcade => "Arcade",
        }
    }

    fn of(e: Effect) -> Option<Self> {
        Some(match e {
            Effect::PunchZoom | Effect::WordFocus | Effect::LetterFocus => EffectKind::BigWords,
            Effect::EditorialHighlight => EffectKind::Lines,
            Effect::RepetitionWall => EffectKind::WordWall,
            Effect::GeometryTunnel => EffectKind::Tunnel,
            Effect::MotionTrails => EffectKind::Trails,
            Effect::GradientInvert => EffectKind::ColourFlip,
            Effect::CrossScreenDrop
            | Effect::CrossScreenRise
            | Effect::CrossScreenSlide
            | Effect::CrossScreenBounce
            | Effect::SeamSpan => EffectKind::Travel,
            Effect::Karaoke => EffectKind::Karaoke,
            Effect::MatchCut => EffectKind::MatchCut,
            Effect::Typewriter => EffectKind::Typewriter,
            Effect::Neon => EffectKind::Neon,
            Effect::Credits => EffectKind::Credits,
            Effect::Handwritten => EffectKind::Handwritten,
            Effect::Picture => EffectKind::Pictures,
            Effect::WordTunnel => EffectKind::WordTunnel,
            Effect::City => EffectKind::City,
            Effect::Comic => EffectKind::Comic,
            Effect::CutOut => EffectKind::CutOut,
            Effect::Board => EffectKind::Board,
            Effect::Arcade => EffectKind::Arcade,
            Effect::Title | Effect::Ambient | Effect::Outro => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Amount {
    Off,
    #[default]
    Normal,
    More,
}

impl Amount {
    pub fn next(self) -> Self {
        match self {
            Amount::Normal => Amount::More,
            Amount::More => Amount::Off,
            Amount::Off => Amount::Normal,
        }
    }
}

/// How often the mixed styles use each effect group. Serialized as a table
/// that lists only what differs from `normal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(
    from = "BTreeMap<EffectKind, Amount>",
    into = "BTreeMap<EffectKind, Amount>"
)]
pub struct EffectMix([Amount; EffectKind::ALL.len()]);

impl EffectMix {
    pub fn get(&self, k: EffectKind) -> Amount {
        self.0[k as usize]
    }
    pub fn set(&mut self, k: EffectKind, a: Amount) {
        self.0[k as usize] = a;
    }
    fn weight(&self, e: Effect) -> u32 {
        match EffectKind::of(e).map(|k| self.get(k)) {
            Some(Amount::Off) => 0,
            Some(Amount::More) => 4,
            _ => 1,
        }
    }
}

impl From<BTreeMap<EffectKind, Amount>> for EffectMix {
    fn from(m: BTreeMap<EffectKind, Amount>) -> Self {
        let mut mix = Self::default();
        m.into_iter().for_each(|(k, a)| mix.set(k, a));
        mix
    }
}

impl From<EffectMix> for BTreeMap<EffectKind, Amount> {
    fn from(mix: EffectMix) -> Self {
        EffectKind::ALL
            .into_iter()
            .map(|k| (k, mix.get(k)))
            .filter(|(_, a)| *a != Amount::Normal)
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct PlannerConfig {
    pub preset: Preset,
    #[serde(default)]
    pub theme: Theme,
    /// Styles with a single effect ignore this.
    #[serde(default)]
    pub mix: EffectMix,
}

impl PlannerConfig {
    /// Part of the cache identity: changing the config invalidates timelines.
    pub fn hash(&self) -> String {
        fingerprint(&[
            PLANNER_VERSION.as_bytes(),
            format!("{:?}", self.preset).as_bytes(),
            format!("{:?}", self.theme).as_bytes(),
            format!("{:?}", self.mix).as_bytes(),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum PlannerError {
    #[error("track duration unusable")]
    Duration,
    #[error(transparent)]
    Timeline(#[from] TimelineError),
}

pub trait TimelinePlanner: Send + Sync {
    fn version(&self) -> &str;
    fn plan(
        &self,
        track: &Track,
        lyrics: Option<&TimedLyrics>,
        config: &PlannerConfig,
    ) -> Result<Timeline, PlannerError>;
}

const fn p(f: u32, b: u32, a: u32) -> Palette {
    Palette {
        foreground: Rgb::hex(f),
        background: Rgb::hex(b),
        accent: Rgb::hex(a),
    }
}

/// Original high-contrast palettes (foreground, background, accent).
pub const PALETTES: [Palette; 10] = {
    [
        p(0x1721EC, 0xE5FA25, 0x0A0A0A), // cobalt on acid yellow
        p(0xF4F1EA, 0x111111, 0xFF4D2E), // paper on ink, vermilion
        p(0x0B0B0B, 0xFF5FA2, 0xFFFFFF), // ink on hot pink
        p(0xFFFFFF, 0x2D1BD1, 0xFFE14D), // white on ultramarine
        p(0x101820, 0x3DFFB8, 0x5B2BFF), // night on mint
        p(0xFFF6D6, 0xC2121F, 0x111111), // cream on signal red
        p(0x111111, 0xFFB000, 0x1E3DFF), // ink on amber
        p(0xEDEDED, 0x0E3B2E, 0xB6FF3B), // fog on forest
        p(0x18122B, 0xC9B8FF, 0xE8175D), // plum on lavender
        p(0xFFFFFF, 0x000000, 0x00E1FF), // white on black, cyan
    ]
};

pub const DARK_PALETTES: [Palette; 6] = [
    p(0xF4F1EA, 0x111111, 0xFF4D2E), // paper on ink, vermilion
    p(0xFFFFFF, 0x000000, 0x00E1FF), // white on black, cyan
    p(0xE8E6FF, 0x14112B, 0xFF5FA2), // lilac on midnight, pink
    p(0x3DFFB8, 0x0B1418, 0xFFE14D), // mint on deep teal, yellow
    p(0xFFE14D, 0x161616, 0x5B9BFF), // yellow on charcoal, blue
    p(0xEDEDED, 0x0E3B2E, 0xB6FF3B), // fog on forest, lime
];

pub const MONO_PALETTES: [Palette; 3] = [
    p(0xF2F2F2, 0x0A0A0A, 0x8C8C8C), // white on black
    p(0x0A0A0A, 0xF2F2F2, 0x6E6E6E), // black on white
    p(0xEDE8DD, 0x1C1B19, 0xB5AE9F), // paper on warm black
];

#[derive(Debug, Default, Clone, Copy)]
pub struct ProceduralPlanner;

/// Plan an existing timeline again in another style, from the lyrics it
/// already carries. Gives the same result as planning the track from scratch.
/// `cover` holds the colours of the album cover for [`Theme::Album`].
pub fn restyle(
    tl: &Timeline,
    config: &PlannerConfig,
    cover: Option<&[Palette]>,
) -> Result<Timeline, PlannerError> {
    let track = Track {
        key: tl.track_key.clone(),
        title: tl.title.clone(),
        artists: vec![tl.artists.clone()],
        album: None,
        duration_ms: (!tl.open_ended).then_some(tl.duration_ms),
        art: None,
        link: None,
    };
    let lyrics = TimedLyrics {
        lines: if tl.lyrics_available {
            tl.lines.clone()
        } else {
            Vec::new()
        },
        instrumental: tl.instrumental,
        fingerprint: tl.source_fingerprint.clone(),
        format: String::new(),
    };
    plan(&track, Some(&lyrics), config, cover)
}

/// A show for tracks without lyrics: the title and the artists as lines at a
/// steady pace, in blocks with calm pauses between them.
fn show_lines(track: &Track, duration: u64) -> Vec<TimedLine> {
    const LINES_PER_BLOCK: usize = 4;
    let texts: Vec<String> = [track.title.clone(), track.artist_line()]
        .iter()
        .map(|t| {
            t.split_whitespace()
                .take(MAX_WORDS_PER_LINE)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|t| !t.is_empty())
        .collect();
    if texts.is_empty() {
        return Vec::new();
    }
    // Longer beats for very long tracks keep the timeline small.
    let line_ms = (duration / (MAX_LINES as u64 / 4)).max(4_000);
    let mut out = Vec::new();
    let mut at = CARD_MS;
    while at + 2 * line_ms <= duration {
        for i in 0..LINES_PER_BLOCK {
            let end = at + line_ms;
            if end > duration {
                break;
            }
            let text = &texts[i % texts.len()];
            // The words come at a readable pace, then the last one stays.
            let n = text.split_whitespace().count() as u64;
            let mut words = estimate_words(text, at, at + (n * 600).min(line_ms * 3 / 4));
            if let Some(w) = words.last_mut() {
                w.end_ms = end;
            }
            out.push(TimedLine {
                start_ms: at,
                end_ms: end,
                text: text.clone(),
                words,
                second: String::new(),
                voice: 0,
            });
            at = end;
        }
        at += 2 * line_ms;
    }
    out
}

/// Words of a line without case and punctuation, to recognise repeats.
fn plain_text(line: &TimedLine) -> String {
    line.words
        .iter()
        .map(|w| {
            w.text
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Which lines belong to a chorus: two or more consecutive lines that come
/// back later. All false when the song has no such structure (nothing or
/// nearly everything repeats).
fn chorus_lines(texts: &[String]) -> Vec<bool> {
    let mut starts: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (i, w) in texts.windows(2).enumerate() {
        if !w[0].is_empty() && !w[1].is_empty() {
            starts.entry((&w[0], &w[1])).or_default().push(i);
        }
    }
    let mut chorus = vec![false; texts.len()];
    for at in starts.values() {
        // The same pair again, not only a line repeated back to back.
        if at[at.len() - 1] - at[0] >= 2 {
            for i in at {
                chorus[*i] = true;
                chorus[i + 1] = true;
            }
        }
    }
    let n = chorus.iter().filter(|c| **c).count();
    if n * 5 > texts.len() * 4 {
        chorus.fill(false);
    }
    chorus
}

/// Part of the song a line belongs to, when the planner can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Unknown,
    Verse,
    Chorus,
}

impl Section {
    /// Adaptive keeps verses calm and saves the big effects for the chorus.
    fn weight(self, e: Effect) -> u32 {
        use Effect::*;
        let calm = matches!(
            e,
            EditorialHighlight
                | WordFocus
                | GeometryTunnel
                | Karaoke
                | LetterFocus
                | Typewriter
                | Credits
                | Handwritten
                | CutOut
                | Board
        );
        match (self, calm) {
            (Section::Unknown, _) => 1,
            (Section::Verse, true) | (Section::Chorus, false) => 3,
            _ => 1,
        }
    }
}

struct Chunk {
    line: usize,
    first: usize,
    end: usize,
    start_ms: u64,
    end_ms: u64,
}

fn normalize_lines(lyrics: &TimedLyrics, duration: u64) -> Vec<TimedLine> {
    let mut out: Vec<TimedLine> = Vec::with_capacity(lyrics.lines.len());
    for l in &lyrics.lines {
        let start = l
            .start_ms
            .max(out.last().map_or(0, |p: &TimedLine| p.start_ms));
        let end = l.end_ms.min(duration);
        if end <= start {
            continue;
        }
        let words: Vec<_> = l
            .words
            .iter()
            .filter(|w| !w.text.trim().is_empty())
            .map(|w| {
                let mut w = w.clone();
                w.text = w.text.split_whitespace().collect::<Vec<_>>().join("\u{a0}");
                w.start_ms = w.start_ms.clamp(start, end);
                w.end_ms = w.end_ms.clamp(w.start_ms, end);
                w
            })
            .collect();
        if words.is_empty() {
            continue;
        }
        // Enforce monotonic starts after clamping.
        let mut words = words;
        for i in 1..words.len() {
            if words[i].start_ms < words[i - 1].start_ms {
                words[i].start_ms = words[i - 1].start_ms;
                words[i].end_ms = words[i].end_ms.max(words[i].start_ms);
            }
        }
        words[0].glued = false;
        let text = join_words(&words);
        out.push(TimedLine {
            start_ms: start,
            end_ms: end,
            text,
            words,
            second: l.second.clone(),
            voice: l.voice,
        });
    }
    out
}

fn chunks(lines: &[TimedLine]) -> Vec<Chunk> {
    let mut out = Vec::new();
    for (li, l) in lines.iter().enumerate() {
        let n = l.words.len();
        let parts = if n > SPLIT_ABOVE_WORDS {
            n.div_ceil(CHUNK_WORDS)
        } else {
            1
        };
        let per = n.div_ceil(parts);
        let mut first = 0;
        while first < n {
            let end = (first + per).min(n);
            let start_ms = if first == 0 {
                l.start_ms
            } else {
                l.words[first].start_ms
            };
            let end_ms = if end == n {
                l.end_ms
            } else {
                l.words[end].start_ms
            };
            if end_ms > start_ms {
                out.push(Chunk {
                    line: li,
                    first,
                    end,
                    start_ms,
                    end_ms,
                });
            } else if let Some(prev) = out.last_mut().filter(|c: &&mut Chunk| c.line == li) {
                prev.end = end; // zero-length chunk: merge into previous
            }
            first = end;
        }
    }
    out
}

fn candidates(
    words: &[&str],
    dur: u64,
    repeated: bool,
    emphasis: bool,
    preset: Preset,
) -> Vec<(Effect, u32)> {
    use Effect::*;
    if let Some(e) = preset.only() {
        return vec![(e, 1)];
    }
    if preset == Preset::Calm {
        return vec![(EditorialHighlight, 5), (WordFocus, 4), (GeometryTunnel, 2)];
    }
    let n = words.len();
    let mut c: Vec<(Effect, u32)> = Vec::new();
    match n {
        1 => {
            let g = words[0].chars().count();
            c.push((PunchZoom, 6));
            if (3..=10).contains(&g) && dur >= 600 {
                c.push((LetterFocus, 5));
            }
            c.push((MotionTrails, 3));
        }
        2..=3 => c.extend([
            (PunchZoom, 5),
            (WordFocus, 4),
            (MotionTrails, 4),
            (GeometryTunnel, 2),
        ]),
        _ => c.extend([
            (EditorialHighlight, 5),
            (WordFocus, 4),
            (GeometryTunnel, 3),
            (GradientInvert, 2),
            (MotionTrails, 1),
        ]),
    }
    // Spatial choreography: words cross screens one at a time, so any chunk
    // qualifies as long as each word has time to travel (>= 250 ms on average).
    if n <= SPLIT_ABOVE_WORDS && dur >= 900 && dur / n as u64 >= 250 {
        c.extend([
            (CrossScreenDrop, 5),
            (CrossScreenRise, 3),
            (CrossScreenSlide, 4),
            (CrossScreenBounce, 4),
        ]);
        if n <= 2 && dur >= 1_200 {
            c.push((SeamSpan, 4));
        }
    }
    if preset == Preset::Adaptive {
        // A match cut swaps the whole layout per word: only at a readable pace.
        if n >= 2 && dur >= 1_200 && dur / n as u64 >= 250 {
            c.push((MatchCut, 7));
        }
        if n >= 3 {
            c.push((Karaoke, 5));
        }
        // Whole scenes of their own: long enough to arrive and to read.
        if n >= 2 && dur >= 1_800 {
            c.extend([(Neon, 4), (Handwritten, 3), (Typewriter, 3), (Credits, 2)]);
            c.extend([(WordTunnel, 3), (City, 2), (Comic, 3)]);
            c.extend([(CutOut, 3), (Board, 2), (Arcade, 2)]);
        }
    }
    // Rare enough to be worth it most of the time.
    if preset != Preset::Calm
        && dur >= 1_200
        && words
            .iter()
            .any(|w| crate::picture::Picture::of(w).is_some())
    {
        c.push((Effect::Picture, 150));
    }
    if repeated {
        c.push((RepetitionWall, 7));
    }
    if emphasis {
        c.push((PunchZoom, 4));
        c.push((GradientInvert, 3));
    }
    if dur < 1_200 {
        // Rapid lyrics: no travel (text must never lag behind the song).
        c.retain(|(e, _)| matches!(e, PunchZoom | WordFocus | MotionTrails | RepetitionWall));
    } else if dur > 4_000 && n > 1 {
        c.push((EditorialHighlight, 3));
        c.push((GeometryTunnel, 2));
    }
    if dur < 1_500 {
        // Gradient/invert needs time for a gentle colour transition.
        c.retain(|(e, _)| *e != GradientInvert);
    }
    if preset == Preset::Energetic {
        for (e, w) in &mut c {
            if matches!(
                e,
                PunchZoom
                    | MotionTrails
                    | GradientInvert
                    | RepetitionWall
                    | CrossScreenDrop
                    | CrossScreenBounce
            ) {
                *w *= 2;
            }
        }
    }
    c
}

fn pick(rng: &mut Rng, cands: &[(Effect, u32)], recent: &[Effect]) -> Effect {
    // Avoid the last two effects; if impossible, at least avoid the last one.
    let without = |avoid: &[Effect]| -> Vec<(Effect, u32)> {
        cands
            .iter()
            .filter(|(e, _)| !avoid.contains(e))
            .copied()
            .collect()
    };
    let mut pool = without(recent);
    if pool.is_empty() {
        pool = without(&recent[recent.len().saturating_sub(1)..]);
    }
    if pool.is_empty() {
        pool = cands.to_vec();
    }
    let total: u32 = pool.iter().map(|(_, w)| w).sum();
    let mut r = rng.below(total.max(1) as usize) as u32;
    for (e, w) in &pool {
        if r < *w {
            return *e;
        }
        r -= w;
    }
    pool[0].0
}

impl TimelinePlanner for ProceduralPlanner {
    fn version(&self) -> &str {
        PLANNER_VERSION
    }

    fn plan(
        &self,
        track: &Track,
        lyrics: Option<&TimedLyrics>,
        config: &PlannerConfig,
    ) -> Result<Timeline, PlannerError> {
        plan(track, lyrics, config, None)
    }
}

fn plan(
    track: &Track,
    lyrics: Option<&TimedLyrics>,
    config: &PlannerConfig,
    art: Option<&[Palette]>,
) -> Result<Timeline, PlannerError> {
    let lyric_end = lyrics.and_then(|l| l.lines.last()).map(|l| l.end_ms);
    let known = track.duration_ms.filter(|d| *d > 0);
    let duration = known
        .or(lyric_end.map(|e| e + UNKNOWN_DURATION_TAIL_MS))
        .unwrap_or(NO_LYRICS_DURATION_MS);
    if duration > MAX_DURATION_MS {
        return Err(PlannerError::Duration);
    }
    let fp = lyrics.map_or("none", |l| l.fingerprint.as_str());
    let config_hash = config.hash();
    let key = track.key.to_string();
    let seed = fnv1a64(&[
        key.as_bytes(),
        fp.as_bytes(),
        PLANNER_VERSION.as_bytes(),
        config_hash.as_bytes(),
    ]);
    let mut rng = Rng::new(seed);

    let mut lines = lyrics
        .map(|l| normalize_lines(l, duration))
        .unwrap_or_default();
    let lyrics_available = !lines.is_empty();
    if !lyrics_available {
        lines = show_lines(track, duration);
    }
    let only = config.preset.only();
    let match_cut = config.preset == Preset::MatchCut;
    let colours = Colours {
        theme: config.theme,
        cover: art,
    };
    let palettes = colours.of(only);
    // Highlighter colours are not readable as text on paper, so title and
    // ambient scenes of a printed page use ink only.
    let plain = |p: Palette| Palette {
        accent: if match_cut { p.foreground } else { p.accent },
        ..p
    };
    let mut palette_idx = rng.below(palettes.len());
    let mut scenes: Vec<Scene> = Vec::new();
    let preset_scale = match config.preset {
        Preset::Adaptive => 0.8,
        Preset::Energetic | Preset::MatchCut | Preset::Neon => 1.0,
        _ => 0.45,
    };
    let push = |scenes: &mut Vec<Scene>, s: Scene| {
        if scenes.len() < MAX_SCENES && s.end_ms > s.start_ms {
            scenes.push(s);
        }
    };
    let ambient = |start, end, palette, variant| Scene {
        start_ms: start,
        end_ms: end,
        line: None,
        first_word: 0,
        end_word: 0,
        effect: Effect::Ambient,
        palette,
        intensity: 0.4 * preset_scale,
        transition_ms: 600,
        variant,
    };

    let chunks = chunks(&lines);
    let first_start = chunks.first().map_or(duration, |c| c.start_ms);
    // Closing card, only when the end of the track is known.
    let last_end = chunks.last().map_or(CARD_MS, |c| c.end_ms);
    let outro = known.filter(|d| last_end + MIN_OUTRO_MS <= *d);
    let content_end = outro.map_or(duration, |d| last_end.max(d.saturating_sub(CARD_MS)));
    // Intro: title card, then a calm wait for the first line.
    let title_end = first_start.min(content_end).min(CARD_MS);
    // A sliver of waiting is not worth a scene.
    let title_end = if first_start.min(content_end) - title_end < AMBIENT_GAP_MS {
        first_start.min(content_end)
    } else {
        title_end
    };
    push(
        &mut scenes,
        Scene {
            start_ms: 0,
            end_ms: title_end,
            line: None,
            first_word: 0,
            end_word: 0,
            effect: Effect::Title,
            palette: plain(palettes[palette_idx]),
            intensity: 0.5 * preset_scale,
            transition_ms: 400,
            variant: rng.below(4) as u32,
        },
    );

    if title_end < first_start.min(content_end) {
        let until = first_start.min(content_end);
        push(
            &mut scenes,
            ambient(title_end, until, plain(palettes[palette_idx]), 0),
        );
    }

    let mut seen: HashSet<&str> = HashSet::new();
    let mut recent: Vec<Effect> = Vec::new();
    let mut last_bg_change = 0u64;
    let mut was_set = false;
    let texts: Vec<String> = lines.iter().map(plain_text).collect();
    let chorus = match config.preset {
        Preset::Adaptive if lyrics_available => chorus_lines(&texts),
        _ => vec![false; lines.len()],
    };
    let has_chorus = chorus.contains(&true);
    // A chorus line looks the same every time it returns.
    let mut looks: HashMap<(&str, usize), (Effect, Palette, usize, u32)> = HashMap::new();
    for (i, c) in chunks.iter().enumerate() {
        let line = &lines[c.line];
        let words: Vec<&str> = line.words[c.first..c.end]
            .iter()
            .map(|w| w.text.as_str())
            .collect();
        let next_start = chunks.get(i + 1).map_or(content_end, |n| n.start_ms);
        // Absorb short gaps so the screen never goes blank between lines.
        let gap = next_start.saturating_sub(c.end_ms);
        let end_ms = if gap < AMBIENT_GAP_MS {
            next_start
        } else {
            c.end_ms
        };
        let dur = end_ms - c.start_ms;
        // A word wall suits a line that repeats (known ahead for a chorus).
        let repeated = c.first == 0 && (!seen.insert(line.text.as_str()) || chorus[c.line]);
        let emphasis = line.text.ends_with('!')
            || words.iter().any(|w| {
                w.chars().count() > 2
                    && w.chars().all(|ch| !ch.is_lowercase())
                    && w.chars().any(char::is_uppercase)
            });
        let held = c.start_ms.saturating_sub(last_bg_change) >= MIN_BACKGROUND_HOLD_MS;
        let mut cands = candidates(&words, dur, repeated, emphasis, config.preset);
        let section = match (has_chorus, chorus[c.line]) {
            (false, _) => Section::Unknown,
            (_, false) => Section::Verse,
            (_, true) => Section::Chorus,
        };
        if config.preset.is_mixed() {
            for (e, w) in &mut cands {
                *w *= config.mix.weight(*e) * section.weight(*e);
                if e.is_set_piece() && !held {
                    *w = 0; // going there changes the background
                }
            }
            cands.retain(|(_, w)| *w > 0);
            if cands.is_empty() {
                cands.push((Effect::WordFocus, 1));
            }
        }
        // The same line sung twice in a row still changes effect.
        let echo = i > 0 && texts[chunks[i - 1].line] == texts[c.line];
        let look_key = (texts[c.line].as_str(), c.first);
        let look = (section == Section::Chorus)
            .then(|| looks.get(&look_key).copied())
            .flatten()
            .filter(|(e, ..)| {
                cands.iter().any(|(c, _)| c == e) && (!echo || recent.last() != Some(e))
            });
        let effect = look.map_or_else(|| pick(&mut rng, &cands, &recent), |l| l.0);
        recent.push(effect);
        if recent.len() > 2 {
            recent.remove(0);
        }
        // A single style keeps one palette for the whole song: a steady screen
        // to read. Only the match cut takes a new sheet of paper.
        // Leaving a set piece always changes it (it was held long enough).
        if (only.is_none() || match_cut)
            && palettes.len() > 1
            && held
            && (dur >= MIN_BACKGROUND_HOLD_MS || was_set)
        {
            palette_idx = match look {
                Some(l) => l.2,
                None => (palette_idx + 1 + rng.below(palettes.len() - 1)) % palettes.len(),
            };
            last_bg_change = c.start_ms;
        }
        was_set = effect.is_set_piece() && only.is_none();
        let palette = if let (Some(l), true) = (look, was_set) {
            l.1
        } else if was_set {
            let own = colours.of(Some(effect));
            // A word picture has a palette of its own: rain is not orange.
            match words.iter().find_map(|w| Picture::of(w)) {
                Some(p) if effect == Effect::Picture => own[p as usize % own.len()],
                _ => own[rng.below(own.len())],
            }
        } else {
            palettes[palette_idx]
        };
        let lift = match section {
            Section::Unknown => 0.0,
            Section::Verse => -0.15,
            Section::Chorus => 0.25,
        };
        let intensity = ((0.55 + 0.45 * rng.unit() + lift + if emphasis { 0.15 } else { 0.0 })
            * preset_scale)
            .clamp(0.0, 1.0);
        let variant = look.map_or_else(|| rng.below(8) as u32, |l| l.3);
        looks
            .entry(look_key)
            .or_insert((effect, palette, palette_idx, variant));
        push(
            &mut scenes,
            Scene {
                start_ms: c.start_ms,
                end_ms,
                line: Some(c.line as u32),
                first_word: c.first as u32,
                end_word: c.end as u32,
                effect,
                palette: match line.voice {
                    0 | 1 => palette,
                    v => cover::singer(palette, v, effect, config.theme == Theme::Mono),
                },
                intensity,
                transition_ms: (dur / 4).clamp(120, 400) as u32,
                variant,
            },
        );
        if end_ms < next_start {
            push(
                &mut scenes,
                ambient(
                    end_ms,
                    next_start,
                    plain(palettes[palette_idx]),
                    rng.below(4) as u32,
                ),
            );
        }
    }
    if content_end < duration {
        let last = scenes.last().map_or(palettes[palette_idx], |s| s.palette);
        push(
            &mut scenes,
            Scene {
                start_ms: content_end,
                end_ms: duration,
                effect: Effect::Outro,
                transition_ms: 800,
                ..ambient(0, 0, plain(last), 0)
            },
        );
    }

    let timeline = Timeline {
        schema_version: SCHEMA_VERSION,
        planner_version: PLANNER_VERSION.into(),
        track_key: track.key.clone(),
        title: track.title.clone(),
        artists: track.artist_line(),
        duration_ms: duration,
        source_fingerprint: fp.to_string(),
        config_hash,
        seed,
        estimated_words: lyrics.is_some_and(TimedLyrics::has_estimated_words),
        instrumental: lyrics.is_some_and(|l| l.instrumental),
        lyrics_available,
        open_ended: known.is_none(),
        lines,
        scenes,
        page: Default::default(),
    };
    timeline.validate()?;
    Ok(timeline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::parse_lrc;
    use crate::model::TrackKey;

    fn track(dur: Option<u64>) -> Track {
        Track {
            key: TrackKey::new("demo", "t"),
            title: "T".into(),
            artists: vec!["A".into()],
            album: None,
            duration_ms: dur,
            art: None,
            link: None,
        }
    }

    const LRC: &str = "[00:01.00]City lights begin to glow\n[00:04.00]We move where the night winds blow\n[00:07.00]Find a rhythm of our own\n[00:10.00]Go!\n[00:11.00]City lights begin to glow\n[00:16.00]\n[00:20.00]and every single word we sing tonight becomes a brighter shining star above\n";

    #[test]
    fn typical_lines_can_cross_screens() {
        // A 5-word line over 3 s must be eligible; a rushed one must not.
        let words = ["one", "two", "three", "four", "five"];
        let has = |dur| {
            candidates(&words, dur, false, false, Preset::Adaptive)
                .iter()
                .any(|(e, _)| e.is_cross_screen())
        };
        assert!(has(3_000));
        assert!(!has(1_100));
    }

    #[test]
    fn deterministic_valid_and_covering() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        let cfg = PlannerConfig::default();
        let a = ProceduralPlanner
            .plan(&track(Some(30_000)), Some(&lyrics), &cfg)
            .unwrap();
        let b = ProceduralPlanner
            .plan(&track(Some(30_000)), Some(&lyrics), &cfg)
            .unwrap();
        assert_eq!(a, b);
        a.validate().unwrap();
        // Contiguous coverage from 0 to duration.
        assert_eq!(a.scenes[0].start_ms, 0);
        assert!(a.scenes.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
        assert_eq!(a.scenes.last().unwrap().end_ms, 30_000);
        // Instrumental gap 16s..20s becomes ambient.
        let gap = a.scene_at(17_000).unwrap();
        assert_eq!(a.scenes[gap].effect, Effect::Ambient);
        // Long line split into chunks.
        assert!(a.scenes.iter().filter(|s| s.line == Some(5)).count() >= 2);
        // Repeated line marked: never the same effect three times in a row.
        let fx: Vec<_> = a
            .scenes
            .iter()
            .filter(|s| s.line.is_some())
            .map(|s| s.effect)
            .collect();
        assert!(fx.windows(2).all(|w| w[0] != w[1]), "{fx:?}");
        assert!(a.estimated_words);
    }

    #[test]
    fn config_and_lyrics_change_seed() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        let base = ProceduralPlanner
            .plan(
                &track(Some(30_000)),
                Some(&lyrics),
                &PlannerConfig::default(),
            )
            .unwrap();
        let calm = ProceduralPlanner
            .plan(
                &track(Some(30_000)),
                Some(&lyrics),
                &PlannerConfig {
                    preset: Preset::Calm,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_ne!(base.config_hash, calm.config_hash);
        assert_ne!(base.seed, calm.seed);
        assert!(
            calm.scenes
                .iter()
                .filter(|s| s.line.is_some())
                .all(|s| matches!(
                    s.effect,
                    Effect::EditorialHighlight | Effect::WordFocus | Effect::GeometryTunnel
                ))
        );
        let (other, _) = parse_lrc(&LRC.replace("glow", "shine"), Some(30_000)).unwrap();
        let changed = ProceduralPlanner
            .plan(
                &track(Some(30_000)),
                Some(&other),
                &PlannerConfig::default(),
            )
            .unwrap();
        assert_ne!(base.seed, changed.seed);
    }

    #[test]
    fn no_lyrics_and_instrumental_get_title_and_ambient() {
        let t = ProceduralPlanner
            .plan(&track(Some(60_000)), None, &PlannerConfig::default())
            .unwrap();
        // Title card, a show with the title and artist, calm pauses, closing card.
        assert!(!t.lyrics_available);
        assert!(t.lines.iter().all(|l| l.text == "T" || l.text == "A"));
        assert_eq!(t.scenes[0].effect, Effect::Title);
        assert_eq!(t.scenes.last().unwrap().effect, Effect::Outro);
        assert!(t.scenes.iter().any(|s| s.effect == Effect::Ambient));
        assert!(t.scenes.iter().filter(|s| s.line.is_some()).count() >= 8);
        assert!(t.scenes.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
        let day = ProceduralPlanner
            .plan(
                &track(Some(MAX_DURATION_MS)),
                None,
                &PlannerConfig::default(),
            )
            .unwrap();
        assert!(day.lines.len() < MAX_LINES);
        let inst = TimedLyrics::instrumental("i".into());
        let t = ProceduralPlanner
            .plan(&track(None), Some(&inst), &PlannerConfig::default())
            .unwrap();
        assert!(t.instrumental && t.duration_ms == NO_LYRICS_DURATION_MS);
    }

    #[test]
    fn background_never_changes_faster_than_hold() {
        // 40 rapid one-word lines, 250ms apart.
        let src: String = (0..40)
            .map(|i| format!("[00:{:02}.{:02}]w{i}\n", i / 4, (i % 4) * 25))
            .collect();
        let (lyrics, _) = parse_lrc(&src, Some(15_000)).unwrap();
        let t = ProceduralPlanner
            .plan(
                &track(Some(15_000)),
                Some(&lyrics),
                &PlannerConfig::default(),
            )
            .unwrap();
        let mut last_change = 0;
        for w in t.scenes.windows(2) {
            if w[0].palette.background != w[1].palette.background {
                assert!(
                    w[1].start_ms - last_change >= MIN_BACKGROUND_HOLD_MS || last_change == 0,
                    "{w:?}"
                );
                last_change = w[1].start_ms;
            }
        }
    }

    #[test]
    fn palettes_are_legible() {
        for theme in [Theme::Vivid, Theme::Dark, Theme::Mono] {
            for p in theme.palettes() {
                assert!(p.foreground.contrast(p.background) >= 4.5, "{p:?}");
                // Accent text must stay readable (the vivid set predates this
                // rule and uses some accents for decoration only).
                if theme != Theme::Vivid {
                    assert!(p.accent.contrast(p.background) >= 3.0, "{p:?}");
                }
            }
        }
    }

    #[test]
    fn printed_pages_are_legible() {
        for theme in [Theme::Vivid, Theme::Dark, Theme::Mono] {
            for p in print_palettes(theme) {
                assert!(p.foreground.contrast(p.background) >= 7.0, "{p:?}");
                // The marked word uses ink or paper, whichever reads better.
                let on_marker = p
                    .accent
                    .contrast(p.foreground)
                    .max(p.accent.contrast(p.background));
                assert!(on_marker >= 7.0, "{p:?}");
            }
        }
    }

    #[test]
    fn intro_and_outro_frame_the_song() {
        let (lyrics, _) = parse_lrc("[00:30.00]first line here\n", Some(60_000)).unwrap();
        let cfg = PlannerConfig::default();
        let plan = |d| {
            ProceduralPlanner
                .plan(&track(d), Some(&lyrics), &cfg)
                .unwrap()
        };
        let known = plan(Some(60_000));
        let shape: Vec<_> = known.scenes.iter().map(|s| (s.effect, s.end_ms)).collect();
        assert_eq!(shape[0], (Effect::Title, CARD_MS));
        assert_eq!(shape[1], (Effect::Ambient, 30_000));
        assert_eq!(shape[shape.len() - 1], (Effect::Outro, 60_000));
        // An unknown length must not fade out while the song goes on.
        let open = plan(None);
        assert!(open.open_ended && open.scenes.iter().all(|s| s.effect != Effect::Outro));
    }

    #[test]
    fn album_colours_reach_every_kind_of_scene() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        let cover =
            crate::cover::palettes(&[vec![[16, 48, 192]; 70], vec![[240, 128, 32]; 30]].concat())
                .unwrap();
        for preset in Preset::ALL {
            let cfg = PlannerConfig {
                preset,
                theme: Theme::Album,
                ..Default::default()
            };
            let plain = ProceduralPlanner
                .plan(&track(Some(30_000)), Some(&lyrics), &cfg)
                .unwrap();
            let t = restyle(&plain, &cfg, Some(&cover)).unwrap();
            for s in &t.scenes {
                let p = s.palette;
                assert!(p.foreground.contrast(p.background) >= 4.5, "{p:?}");
                let own = own_palettes(s.effect, Theme::Album).or(own_palettes(
                    preset.only().unwrap_or(s.effect),
                    Theme::Album,
                ));
                match own {
                    Some(own) => assert!(own.iter().any(|o| o.background == p.background)),
                    None => assert!(cover.contains(&p) || preset.is_mixed(), "{p:?}"),
                }
            }
        }
    }

    #[test]
    fn karaoke_uses_one_effect_and_one_palette() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        let cfg = PlannerConfig {
            preset: Preset::Karaoke,
            theme: Theme::Dark,
            ..Default::default()
        };
        let t = ProceduralPlanner
            .plan(&track(Some(30_000)), Some(&lyrics), &cfg)
            .unwrap();
        let lyric: Vec<_> = t.scenes.iter().filter(|s| s.line.is_some()).collect();
        assert!(!lyric.is_empty());
        assert!(lyric.iter().all(|s| s.effect == Effect::Karaoke));
        assert!(t.scenes.iter().all(|s| s.palette == t.scenes[0].palette));
        assert!(DARK_PALETTES.contains(&t.scenes[0].palette));
        assert_ne!(cfg.hash(), PlannerConfig::default().hash());
    }

    #[test]
    fn adaptive_mixes_in_karaoke_and_match_cut() {
        for theme in [Theme::Vivid, Theme::Dark, Theme::Mono] {
            // Alternate slow and rushed lines, so pages meet short scenes too.
            let src: String = (0..500)
                .map(|i| {
                    let ms = i / 2 * 3_500 + i % 2 * 3_000;
                    let (m, s, c) = (ms / 60_000, ms / 1_000 % 60, ms % 1_000 / 10);
                    format!("[{m:02}:{s:02}.{c:02}]line {i} has words\n")
                })
                .collect();
            let (lyrics, _) = parse_lrc(&src, Some(900_000)).unwrap();
            let cfg = PlannerConfig {
                theme,
                ..Default::default()
            };
            let t = ProceduralPlanner
                .plan(&track(Some(900_000)), Some(&lyrics), &cfg)
                .unwrap();
            let lyric: Vec<_> = t.scenes.iter().filter(|s| s.line.is_some()).collect();
            let count = |e| lyric.iter().filter(|s| s.effect == e).count();
            let (karaoke, cuts) = (count(Effect::Karaoke), count(Effect::MatchCut));
            assert!(karaoke >= 5 && cuts >= 5, "{karaoke} karaoke, {cuts} cuts");
            assert!(karaoke + cuts < lyric.len() / 2, "a mix, not a takeover");
            for e in [
                Effect::Typewriter,
                Effect::Neon,
                Effect::Credits,
                Effect::Handwritten,
                Effect::WordTunnel,
                Effect::City,
                Effect::Comic,
                Effect::CutOut,
                Effect::Board,
                Effect::Arcade,
            ] {
                assert!(count(e) >= 1, "{e:?}");
            }
            for s in &lyric {
                let set = own_palettes(s.effect, theme).unwrap_or(theme.palettes());
                assert!(set.contains(&s.palette), "{s:?}");
            }
            let mut last = None;
            for w in t.scenes.windows(2) {
                if w[0].palette.background != w[1].palette.background {
                    let at = w[1].start_ms;
                    assert!(last.is_none_or(|l| at - l >= MIN_BACKGROUND_HOLD_MS));
                    last = Some(at);
                }
            }
        }
    }

    /// Placeholder song: verse, chorus, verse, chorus, verse, chorus.
    fn structured() -> TimedLyrics {
        let chorus = ["shine on and on", "we are here tonight", "Go higher!"];
        let mut src = String::new();
        let mut t = 1;
        for part in 0..3 {
            for i in 0..6 {
                src += &format!("[00:{t:02}.00]verse {part} says thing number {i}\n");
                t += 2;
            }
            for l in chorus {
                src += &format!("[00:{t:02}.00]{l}\n");
                t += 2;
            }
        }
        parse_lrc(&src, Some(60_000)).unwrap().0
    }

    #[test]
    fn words_with_a_picture_get_one() {
        let src = "[00:02.00]let the rain come down\n[00:06.00]walk along with me\n[00:10.00]we carry the FIRE!\n[00:14.00]over the river\n";
        let (lyrics, _) = parse_lrc(src, Some(20_000)).unwrap();
        // Many songs, because the planner still has a choice.
        let pictures = |mix| {
            let cfg = PlannerConfig {
                mix,
                ..Default::default()
            };
            let mut found = [0; 4];
            for song in 0..40 {
                let mut track = track(Some(20_000));
                track.key = TrackKey::new("demo", format!("p{song}"));
                let t = ProceduralPlanner.plan(&track, Some(&lyrics), &cfg);
                let t = t.unwrap();
                let of = |s: &&Scene| s.effect == Effect::Picture;
                for s in t.scenes.iter().filter(of) {
                    let line = s.line.unwrap() as usize;
                    found[line] += 1;
                    // Rain is blue and fire is red.
                    assert_eq!(s.palette, crate::picture::PALETTES[line / 2]);
                }
            }
            found
        };
        let found = pictures(EffectMix::default());
        // Two pictures close together are rare on purpose.
        assert!(found[0] > 20 && found[2] > 4, "{found:?}");
        assert_eq!((found[1], found[3]), (0, 0));
        let mut off = EffectMix::default();
        off.set(EffectKind::Pictures, Amount::Off);
        assert_eq!(pictures(off), [0; 4]);
    }

    #[test]
    fn chorus_is_found_only_in_structured_songs() {
        let text =
            |l: &TimedLyrics| chorus_lines(&l.lines.iter().map(plain_text).collect::<Vec<_>>());
        let found = text(&structured());
        let expected: Vec<bool> = (0..27).map(|i| i % 9 >= 6).collect();
        assert_eq!(found, expected);
        let of = |v: &[&str]| chorus_lines(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(!of(&["a", "b", "c", "d"]).contains(&true), "no repeats");
        assert!(!of(&["a", "b", "a", "b"]).contains(&true), "all repeats");
        assert!(!of(&["a", "a", "b", "c", "d"]).contains(&true), "echo");
        assert!(of(&[]).is_empty() && !of(&["a"])[0]);
    }

    #[test]
    fn adaptive_keeps_the_chorus_look_and_saves_big_effects_for_it() {
        let lyrics = structured();
        let calm = |e: Effect| Section::Verse.weight(e) > 1;
        let (mut calm_verse, mut verse, mut calm_chorus, mut chorus) = (0, 0, 0, 0);
        for id in 0..20 {
            let mut track = track(Some(60_000));
            track.key.id = format!("song-{id}");
            let t = ProceduralPlanner
                .plan(&track, Some(&lyrics), &PlannerConfig::default())
                .unwrap();
            let at = |line: u32| {
                let s = t.scenes.iter().find(|s| s.line == Some(line)).unwrap();
                (s.effect, s.palette, s.variant)
            };
            // Lines 1 and 2 of the chorus always follow the same line.
            for l in [7, 8] {
                assert_eq!(at(l), at(l + 9), "song {id} line {l}");
                assert_eq!(at(l), at(l + 18), "song {id} line {l}");
            }
            for s in t.scenes.iter().filter(|s| s.line.is_some()) {
                let c = usize::from(calm(s.effect));
                if s.line.unwrap() % 9 >= 6 {
                    (calm_chorus, chorus) = (calm_chorus + c, chorus + 1);
                } else {
                    (calm_verse, verse) = (calm_verse + c, verse + 1);
                }
            }
        }
        assert!(
            calm_verse * 2 > verse,
            "{calm_verse} of {verse} verse lines calm"
        );
        assert!(
            calm_chorus * 4 < chorus,
            "{calm_chorus} of {chorus} chorus lines calm"
        );
    }

    #[test]
    fn effect_mix_turns_groups_off_and_up() {
        let lyrics = structured();
        let count = |mix: EffectMix, kind| {
            let cfg = PlannerConfig {
                mix,
                ..Default::default()
            };
            (0..20)
                .flat_map(|id| {
                    let mut track = track(Some(60_000));
                    track.key.id = format!("song-{id}");
                    ProceduralPlanner
                        .plan(&track, Some(&lyrics), &cfg)
                        .unwrap()
                        .scenes
                })
                .filter(|s| EffectKind::of(s.effect) == Some(kind))
                .count()
        };
        for kind in EffectKind::ALL {
            let [off, normal, more] = [Amount::Off, Amount::Normal, Amount::More].map(|a| {
                let mut mix = EffectMix::default();
                mix.set(kind, a);
                count(mix, kind)
            });
            assert!(
                off == 0 && normal > 0 && more > normal,
                "{kind:?} {off} {normal} {more}"
            );
        }
        // Everything off still shows the words.
        let mut none = EffectMix::default();
        EffectKind::ALL
            .into_iter()
            .for_each(|k| none.set(k, Amount::Off));
        assert!(count(none, EffectKind::BigWords) > 0);
        // Only the differences are written.
        let mut mix = EffectMix::default();
        mix.set(EffectKind::MatchCut, Amount::More);
        let json = serde_json::to_string(&mix).unwrap();
        assert_eq!(json, r#"{"match_cut":"more"}"#);
        assert_eq!(serde_json::from_str::<EffectMix>(&json).unwrap(), mix);
    }

    #[test]
    fn restyle_equals_planning_from_scratch() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        for lyrics in [Some(&lyrics), None] {
            for dur in [Some(30_000), None] {
                let plan =
                    |cfg: &PlannerConfig| ProceduralPlanner.plan(&track(dur), lyrics, cfg).unwrap();
                let to = PlannerConfig {
                    preset: Preset::MatchCut,
                    theme: Theme::Dark,
                    ..Default::default()
                };
                let from = plan(&PlannerConfig::default());
                assert_eq!(restyle(&from, &to, None).unwrap(), plan(&to));
            }
        }
    }

    #[test]
    fn planning_is_fast() {
        let src: String = (0..400)
            .map(|i| {
                format!(
                    "[{:02}:{:02}.00]line number {i} with several words to plan\n",
                    i * 2 / 60,
                    (i * 2) % 60
                )
            })
            .collect();
        let (lyrics, _) = parse_lrc(&src, Some(900_000)).unwrap();
        let start = std::time::Instant::now();
        let t = ProceduralPlanner
            .plan(
                &track(Some(900_000)),
                Some(&lyrics),
                &PlannerConfig::default(),
            )
            .unwrap();
        assert!(t.scenes.len() >= 400);
        // Generous bound for debug builds; README documents the release benchmark.
        assert!(start.elapsed().as_millis() < 1_000);
    }

    #[test]
    fn singers_have_their_own_readable_colours() {
        let src: String = (0..40)
            .map(|i| {
                let who = if i % 2 == 0 { "M" } else { "F" };
                format!("[00:{:02}]{who}: line number {i}\n", i + 5)
            })
            .collect();
        let lyrics = parse_lrc(&src, Some(60_000)).unwrap().0;
        for preset in Preset::ALL {
            for theme in Theme::ALL {
                let config = PlannerConfig {
                    preset,
                    theme,
                    ..Default::default()
                };
                let tl = ProceduralPlanner
                    .plan(&track(Some(60_000)), Some(&lyrics), &config)
                    .unwrap();
                for w in tl.scenes.windows(2) {
                    let (Some(a), Some(b)) = (w[0].line, w[1].line) else {
                        continue;
                    };
                    assert_ne!(tl.lines[a as usize].voice, tl.lines[b as usize].voice);
                    let colours = |s: &Scene| (s.palette.foreground, s.palette.accent);
                    assert_ne!(colours(&w[0]), colours(&w[1]), "{preset:?} {theme:?}");
                    for s in w {
                        let p = s.palette;
                        assert!(p.foreground.contrast(p.background) >= 4.5, "{p:?}");
                    }
                }
            }
        }
    }
}
