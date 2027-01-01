//! Immutable, versioned animation timeline produced by a planner and consumed by
//! the renderer. Compact typed instructions only, never executable code or frames.

use crate::lyrics::{MAX_LINE_CHARS, MAX_LINES, MAX_WORDS_PER_LINE, TimedLine, join_words};
use crate::model::TrackKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::OnceLock;
use thiserror::Error;

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_SCENES: usize = 8_000;
pub const MAX_TRANSITION_MS: u32 = 2_000;
/// 24 hours; anything longer is treated as corrupt input.
pub const MAX_DURATION_MS: u64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub [u8; 3]);

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Rgb([(v >> 16) as u8, (v >> 8) as u8, v as u8])
    }
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.0[0], self.0[1], self.0[2])
    }
    pub fn parse(s: &str) -> Option<Self> {
        let h = s.strip_prefix('#')?;
        if h.len() != 6 {
            return None;
        }
        u32::from_str_radix(h, 16).ok().map(Rgb::hex)
    }
    /// WCAG relative luminance.
    pub fn luminance(self) -> f32 {
        let c = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * c(self.0[0]) + 0.7152 * c(self.0[1]) + 0.0722 * c(self.0[2])
    }
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgb::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid color {s:?}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub accent: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    PunchZoom,
    WordFocus,
    EditorialHighlight,
    LetterFocus,
    RepetitionWall,
    GeometryTunnel,
    MotionTrails,
    GradientInvert,
    /// Word falls from an upper display into the lower one (gravity easing).
    CrossScreenDrop,
    /// Word rises from a lower display into the upper one.
    CrossScreenRise,
    /// Word slides between horizontally adjacent displays.
    CrossScreenSlide,
    /// Large word straddling the seam between two displays.
    SeamSpan,
    /// Drop with decaying bounces on arrival.
    CrossScreenBounce,
    /// Steady sing-along line: the sung word is highlighted, the next line
    /// is previewed below.
    Karaoke,
    /// Book-page text match cut: sung word highlighted in the centre of a
    /// page of the song's lines; each word cuts to a new page.
    MatchCut,
    /// A typed page: letters appear in time with the singing.
    Typewriter,
    /// Neon tubes that light up word by word.
    Neon,
    /// The song's lines roll up like the end credits of a film.
    Credits,
    /// Written by hand on notebook paper or a blackboard.
    Handwritten,
    /// A word that acts out its meaning: rain, fire, falling, stars.
    Picture,
    /// A flight through a tunnel with the lyrics on its walls.
    WordTunnel,
    /// A street between houses made of lyrics.
    City,
    /// A comic page with the sung word in a burst.
    Comic,
    /// Letters cut out of magazines.
    CutOut,
    /// A split-flap departure board.
    Board,
    /// A platform game with blocky letters.
    Arcade,
    /// Track title card (intro, missing lyrics).
    Title,
    /// Closing card after the last line; the track fades to dark.
    Outro,
    /// Instrumental gaps / no lyrics: calm procedural background.
    Ambient,
}

impl Effect {
    pub const LYRIC_EFFECTS: [Effect; 26] = [
        Effect::PunchZoom,
        Effect::WordFocus,
        Effect::EditorialHighlight,
        Effect::LetterFocus,
        Effect::RepetitionWall,
        Effect::GeometryTunnel,
        Effect::MotionTrails,
        Effect::GradientInvert,
        Effect::CrossScreenDrop,
        Effect::CrossScreenRise,
        Effect::CrossScreenSlide,
        Effect::SeamSpan,
        Effect::CrossScreenBounce,
        Effect::Karaoke,
        Effect::MatchCut,
        Effect::Typewriter,
        Effect::Neon,
        Effect::Credits,
        Effect::Handwritten,
        Effect::Picture,
        Effect::WordTunnel,
        Effect::City,
        Effect::Comic,
        Effect::CutOut,
        Effect::Board,
        Effect::Arcade,
    ];

    /// Effects with their own surface and colours: the way in and out is a
    /// dissolve, and the background stays steady.
    pub fn is_set_piece(self) -> bool {
        matches!(
            self,
            Effect::MatchCut
                | Effect::Typewriter
                | Effect::Neon
                | Effect::Credits
                | Effect::Handwritten
        ) || self.fills_canvas()
    }

    /// Scenes that paint the whole canvas, neighbouring displays included.
    pub fn fills_canvas(self) -> bool {
        matches!(
            self,
            Effect::Picture
                | Effect::WordTunnel
                | Effect::City
                | Effect::Comic
                | Effect::CutOut
                | Effect::Board
                | Effect::Arcade
        )
    }

    /// Printed or written on paper (or a blackboard).
    pub fn is_on_paper(self) -> bool {
        matches!(
            self,
            Effect::MatchCut | Effect::Typewriter | Effect::Handwritten | Effect::CutOut
        )
    }

    /// Spatial effects resolved against the display topology at render time
    /// (graceful in-screen variant on a single display).
    pub fn is_cross_screen(self) -> bool {
        matches!(
            self,
            Effect::CrossScreenDrop
                | Effect::CrossScreenRise
                | Effect::CrossScreenSlide
                | Effect::SeamSpan
                | Effect::CrossScreenBounce
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub start_ms: u64,
    pub end_ms: u64,
    /// Index into `Timeline::lines`; `None` for title/ambient scenes.
    pub line: Option<u32>,
    /// Half-open word range `[first_word, end_word)` within the line.
    pub first_word: u32,
    pub end_word: u32,
    pub effect: Effect,
    pub palette: Palette,
    /// 0..=1 animation strength.
    pub intensity: f32,
    /// Background crossfade/entry duration.
    pub transition_ms: u32,
    /// Seed-derived layout variant (direction, rotation, tiling...).
    pub variant: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub schema_version: u32,
    pub planner_version: String,
    pub track_key: TrackKey,
    pub title: String,
    pub artists: String,
    pub duration_ms: u64,
    /// Fingerprint of the lyrics source the timeline was planned from.
    pub source_fingerprint: String,
    pub config_hash: String,
    pub seed: u64,
    /// True when any word timing is estimated (never claim true word sync).
    pub estimated_words: bool,
    pub instrumental: bool,
    pub lyrics_available: bool,
    /// The track length was not known; `duration_ms` is a guess.
    #[serde(default)]
    pub open_ended: bool,
    /// Normalized lines: `text` is exactly the words joined by single spaces
    /// (none before a glued word). Without lyrics: the title and artists.
    pub lines: Vec<TimedLine>,
    pub scenes: Vec<Scene>,
    /// Built on first use by [`Timeline::page`]; never stored.
    #[serde(skip)]
    pub page: OnceLock<Page>,
}

/// The song as magazine copy, for effects that print it.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// The lyrics as running text, repeated. Every copy has the same length
    /// but is wrapped (`\n` for a space) to its own column width.
    pub text: String,
    /// Bytes per copy.
    pub copy_len: usize,
    /// First of [`Page::COLUMNS`] consecutive copies with text on both sides.
    pub first: usize,
    /// Track title and artists in capitals.
    pub headline: String,
    pub byline: String,
}

impl Page {
    /// Number of different column widths.
    pub const COLUMNS: usize = 3;
    const WIDTHS: [usize; Self::COLUMNS] = [17, 22, 27];
    /// Text kept on each side of the copies in use.
    const MARGIN_BYTES: usize = 1_200;

    fn new(tl: &Timeline) -> Self {
        let copy_len: usize = tl.lines.iter().map(|l| l.text.len() + 1).sum();
        let first = Self::MARGIN_BYTES.div_ceil(copy_len.max(1));
        let mut text = String::with_capacity(copy_len * (2 * first + Self::COLUMNS));
        for copy in 0..2 * first + Self::COLUMNS {
            let width = Self::WIDTHS[copy % Self::COLUMNS];
            let mut column = 0;
            for word in tl.lines.iter().flat_map(|l| l.text.split(' ')) {
                let n = word.chars().count();
                if column > 0 {
                    let wrap = column + 1 + n > width;
                    text.push(if wrap { '\n' } else { ' ' });
                    column = if wrap { 0 } else { column + 1 };
                }
                text.push_str(word);
                column += n;
            }
            text.push('\n');
        }
        Self {
            text,
            copy_len,
            first,
            headline: tl.title.to_uppercase(),
            byline: tl.artists.to_uppercase(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum TimelineError {
    #[error("unsupported schema version {0}")]
    Schema(u32),
    #[error("invalid timeline: {0}")]
    Invalid(String),
}

fn bad(msg: impl Into<String>) -> TimelineError {
    TimelineError::Invalid(msg.into())
}

impl Timeline {
    pub fn page(&self) -> &Page {
        self.page.get_or_init(|| Page::new(self))
    }

    /// Validate ordering, finiteness, bounds and references. Planner output and
    /// cached rows are both untrusted until this passes.
    pub fn validate(&self) -> Result<(), TimelineError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(TimelineError::Schema(self.schema_version));
        }
        if self.duration_ms == 0 || self.duration_ms > MAX_DURATION_MS {
            return Err(bad("duration out of range"));
        }
        if self.scenes.is_empty() || self.scenes.len() > MAX_SCENES {
            return Err(bad("scene count out of range"));
        }
        if self.lines.len() > MAX_LINES {
            return Err(bad("too many lines"));
        }
        let mut prev_start = 0;
        for line in &self.lines {
            if line.start_ms < prev_start
                || line.end_ms <= line.start_ms
                || line.end_ms > self.duration_ms
            {
                return Err(bad(format!(
                    "line out of order/bounds at {}",
                    line.start_ms
                )));
            }
            if line.words.is_empty() || line.words.len() > MAX_WORDS_PER_LINE {
                return Err(bad("line word count out of range"));
            }
            if line.text != join_words(&line.words) {
                return Err(bad("line text not normalized"));
            }
            if line.second.chars().nth(MAX_LINE_CHARS).is_some() {
                return Err(bad("second line too long"));
            }
            let mut wp = line.start_ms;
            for w in &line.words {
                if w.start_ms < wp
                    || w.end_ms < w.start_ms
                    || w.end_ms > line.end_ms
                    || w.text.is_empty()
                {
                    return Err(bad("word timing out of order/bounds"));
                }
                wp = w.start_ms;
            }
            prev_start = line.start_ms;
        }
        let mut prev_end = 0;
        for s in &self.scenes {
            if s.start_ms < prev_end || s.end_ms <= s.start_ms || s.end_ms > self.duration_ms {
                return Err(bad(format!("scene out of order/bounds at {}", s.start_ms)));
            }
            if !s.intensity.is_finite() || !(0.0..=1.0).contains(&s.intensity) {
                return Err(bad("intensity out of range"));
            }
            if s.transition_ms > MAX_TRANSITION_MS {
                return Err(bad("transition too long"));
            }
            match s.line {
                Some(l) => {
                    let line = self
                        .lines
                        .get(l as usize)
                        .ok_or_else(|| bad("scene references missing line"))?;
                    if s.first_word >= s.end_word || s.end_word as usize > line.words.len() {
                        return Err(bad("scene word range invalid"));
                    }
                }
                None => {
                    if !matches!(s.effect, Effect::Title | Effect::Ambient | Effect::Outro) {
                        return Err(bad("lyric effect without line"));
                    }
                }
            }
            prev_end = s.end_ms;
        }
        Ok(())
    }

    /// Scene active at `pos` (binary search). Scenes are sorted and disjoint.
    pub fn scene_at(&self, pos: u64) -> Option<usize> {
        let i = self.scenes.partition_point(|s| s.start_ms <= pos);
        let i = i.checked_sub(1)?;
        (pos < self.scenes[i].end_ms).then_some(i)
    }

    /// Line active at `pos` (binary search).
    pub fn line_at(&self, pos: u64) -> Option<usize> {
        let i = self
            .lines
            .partition_point(|l| l.start_ms <= pos)
            .checked_sub(1)?;
        (pos < self.lines[i].end_ms).then_some(i)
    }

    /// Most recent word started at or before `pos` within the line.
    pub fn word_at(&self, line: usize, pos: u64) -> Option<usize> {
        let words = &self.lines.get(line)?.words;
        words.partition_point(|w| w.start_ms <= pos).checked_sub(1)
    }

    pub fn approx_bytes(&self) -> usize {
        let words: usize = self
            .lines
            .iter()
            .map(|l| l.text.len() * 2 + l.words.len() * 48)
            .sum();
        256 + words + self.scenes.len() * std::mem::size_of::<Scene>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{TimedWord, TimingAccuracy};

    fn line(start: u64, end: u64, words: &[(&str, u64, u64)]) -> TimedLine {
        TimedLine {
            start_ms: start,
            end_ms: end,
            text: words.iter().map(|w| w.0).collect::<Vec<_>>().join(" "),
            words: words
                .iter()
                .map(|(t, s, e)| TimedWord {
                    glued: false,
                    start_ms: *s,
                    end_ms: *e,
                    text: (*t).into(),
                    accuracy: TimingAccuracy::Exact,
                })
                .collect(),
            second: String::new(),
            voice: 0,
        }
    }

    fn sample() -> Timeline {
        let p = Palette {
            foreground: Rgb::hex(0x1721EC),
            background: Rgb::hex(0xE5FA25),
            accent: Rgb::hex(0x000000),
        };
        let scene = |s, e, l: Option<u32>, fw, ew, effect| Scene {
            start_ms: s,
            end_ms: e,
            line: l,
            first_word: fw,
            end_word: ew,
            effect,
            palette: p,
            intensity: 0.8,
            transition_ms: 200,
            variant: 0,
        };
        Timeline {
            schema_version: SCHEMA_VERSION,
            planner_version: "test".into(),
            track_key: TrackKey::new("demo", "x"),
            title: "X".into(),
            artists: "Y".into(),
            duration_ms: 10_000,
            source_fingerprint: "f".into(),
            config_hash: "c".into(),
            seed: 1,
            estimated_words: false,
            instrumental: false,
            lyrics_available: true,
            open_ended: false,
            lines: vec![
                line(1000, 4000, &[("City", 1000, 1800), ("lights", 1800, 4000)]),
                line(4000, 7000, &[("We", 4000, 5000), ("move", 5000, 7000)]),
            ],
            scenes: vec![
                scene(0, 1000, None, 0, 0, Effect::Title),
                scene(1000, 4000, Some(0), 0, 2, Effect::PunchZoom),
                scene(4000, 7000, Some(1), 0, 2, Effect::WordFocus),
                scene(7000, 10_000, None, 0, 0, Effect::Ambient),
            ],
            page: Default::default(),
        }
    }

    #[test]
    fn color_roundtrip_and_contrast() {
        let c = Rgb::parse("#1721EC").unwrap();
        assert_eq!(c.to_hex(), "#1721EC");
        assert!(
            Rgb::parse("1721EC").is_none()
                && Rgb::parse("#12345").is_none()
                && Rgb::parse("#GGGGGG").is_none()
        );
        assert!((Rgb::hex(0).contrast(Rgb::hex(0xFFFFFF)) - 21.0).abs() < 0.01);
    }

    #[test]
    fn boundaries_are_half_open() {
        let t = sample();
        t.validate().unwrap();
        assert_eq!(t.scene_at(0), Some(0));
        assert_eq!(t.scene_at(999), Some(0));
        assert_eq!(t.scene_at(1000), Some(1));
        assert_eq!(t.scene_at(3999), Some(1));
        assert_eq!(t.scene_at(4000), Some(2));
        assert_eq!(t.scene_at(9999), Some(3));
        assert_eq!(t.scene_at(10_000), None);
        assert_eq!(t.line_at(999), None);
        assert_eq!(t.line_at(1000), Some(0));
        assert_eq!(t.line_at(7000), None);
        assert_eq!(t.word_at(0, 1799), Some(0));
        assert_eq!(t.word_at(0, 1800), Some(1));
        assert_eq!(t.word_at(0, 500), None);
    }

    #[test]
    fn json_roundtrip() {
        let t = sample();
        let json = serde_json::to_string(&t).unwrap();
        assert!(
            json.contains(r##""background":"#E5FA25""##)
                && json.contains(r#""effect":"punch_zoom""#)
        );
        let back: Timeline = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn validation_rejects_bad_timelines() {
        type Mutation = Box<dyn Fn(&mut Timeline)>;
        let mut cases: Vec<Mutation> = vec![
            Box::new(|t| t.schema_version = 99),
            Box::new(|t| t.scenes[1].intensity = f32::NAN),
            Box::new(|t| t.scenes[1].intensity = 1.5),
            Box::new(|t| t.scenes[2].start_ms = 3000),
            Box::new(|t| t.scenes[3].end_ms = 20_000),
            Box::new(|t| t.scenes[1].end_word = 9),
            Box::new(|t| t.scenes[1].line = Some(7)),
            Box::new(|t| t.scenes[0].effect = Effect::PunchZoom),
            Box::new(|t| t.scenes.clear()),
            Box::new(|t| t.lines[0].text = "city  lights".into()),
            Box::new(|t| t.lines[0].words[1].start_ms = 500),
            Box::new(|t| t.scenes[1].transition_ms = 60_000),
            Box::new(|t| t.duration_ms = 0),
        ];
        for (i, mutate) in cases.iter_mut().enumerate() {
            let mut t = sample();
            mutate(&mut t);
            assert!(t.validate().is_err(), "case {i} should fail");
        }
    }
}
