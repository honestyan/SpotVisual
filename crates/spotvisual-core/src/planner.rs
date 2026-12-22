//! Deterministic procedural composition planner.

use crate::hash::{Rng, fingerprint, fnv1a64};
use crate::lyrics::{TimedLine, TimedLyrics};
use crate::model::Track;
use crate::timeline::{
    Effect, MAX_DURATION_MS, MAX_SCENES, Palette, Rgb, SCHEMA_VERSION, Scene, Timeline,
    TimelineError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;

pub const PLANNER_VERSION: &str = "procedural-v4";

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
}

impl Theme {
    pub fn palettes(self) -> &'static [Palette] {
        match self {
            Theme::Vivid => &PALETTES,
            Theme::Dark => &DARK_PALETTES,
            Theme::Mono => &MONO_PALETTES,
        }
    }
}

/// Printed pages for the match cut (ink, paper, highlighter).
fn print_palettes(theme: Theme) -> &'static [Palette] {
    match theme {
        Theme::Vivid => {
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct PlannerConfig {
    pub preset: Preset,
    #[serde(default)]
    pub theme: Theme,
}

impl PlannerConfig {
    /// Part of the cache identity: changing the config invalidates timelines.
    pub fn hash(&self) -> String {
        fingerprint(&[
            PLANNER_VERSION.as_bytes(),
            format!("{:?}", self.preset).as_bytes(),
            format!("{:?}", self.theme).as_bytes(),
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
        let text = words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        out.push(TimedLine {
            start_ms: start,
            end_ms: end,
            text,
            words,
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
    match preset {
        Preset::Karaoke => return vec![(Karaoke, 1)],
        Preset::MatchCut => return vec![(MatchCut, 1)],
        _ => {}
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
    if c.is_empty() {
        c.push((WordFocus, 1));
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
        let lyric_end = lyrics.and_then(|l| l.lines.last()).map(|l| l.end_ms);
        let duration = track
            .duration_ms
            .filter(|d| *d > 0)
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

        let lines = lyrics
            .map(|l| normalize_lines(l, duration))
            .unwrap_or_default();
        let match_cut = config.preset == Preset::MatchCut;
        let palettes = if match_cut {
            print_palettes(config.theme)
        } else {
            config.theme.palettes()
        };
        // Highlighter colours are not readable as text on paper, so title and
        // ambient scenes of a printed page use ink only.
        let plain = |p: Palette| Palette {
            accent: if match_cut { p.foreground } else { p.accent },
            ..p
        };
        let mut palette_idx = rng.below(palettes.len());
        let mut scenes: Vec<Scene> = Vec::new();
        let preset_scale = match config.preset {
            Preset::Calm | Preset::Karaoke => 0.45,
            Preset::Adaptive => 0.8,
            Preset::Energetic | Preset::MatchCut => 1.0,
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
        // Intro: title card (whole track if there are no lyrics).
        let title_end = if chunks.is_empty() {
            duration.min(8_000)
        } else {
            first_start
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

        let mut seen: HashSet<&str> = HashSet::new();
        let mut recent: Vec<Effect> = Vec::new();
        let mut last_bg_change = 0u64;
        let mut was_print = false;
        for (i, c) in chunks.iter().enumerate() {
            let line = &lines[c.line];
            let words: Vec<&str> = line.words[c.first..c.end]
                .iter()
                .map(|w| w.text.as_str())
                .collect();
            let next_start = chunks.get(i + 1).map_or(duration, |n| n.start_ms);
            // Absorb short gaps so the screen never goes blank between lines.
            let gap = next_start.saturating_sub(c.end_ms);
            let end_ms = if gap < AMBIENT_GAP_MS {
                next_start
            } else {
                c.end_ms
            };
            let dur = end_ms - c.start_ms;
            let repeated = c.first == 0 && !seen.insert(line.text.as_str());
            let emphasis = line.text.ends_with('!')
                || words.iter().any(|w| {
                    w.chars().count() > 2
                        && w.chars().all(|ch| !ch.is_lowercase())
                        && w.chars().any(char::is_uppercase)
                });
            let held = c.start_ms.saturating_sub(last_bg_change) >= MIN_BACKGROUND_HOLD_MS;
            let mut cands = candidates(&words, dur, repeated, emphasis, config.preset);
            if !match_cut && !held {
                // Going to paper changes the background.
                cands.retain(|(e, _)| *e != Effect::MatchCut);
            }
            let effect = pick(&mut rng, &cands, &recent);
            recent.push(effect);
            if recent.len() > 2 {
                recent.remove(0);
            }
            // Karaoke keeps one palette for the whole song: a steady screen to read.
            // Leaving a printed page always changes it (the page was held long enough).
            if config.preset != Preset::Karaoke
                && held
                && (dur >= MIN_BACKGROUND_HOLD_MS || was_print)
            {
                palette_idx = (palette_idx + 1 + rng.below(palettes.len() - 1)) % palettes.len();
                last_bg_change = c.start_ms;
            }
            was_print = effect == Effect::MatchCut && !match_cut;
            let palette = if was_print {
                let print = print_palettes(config.theme);
                print[rng.below(print.len())]
            } else {
                palettes[palette_idx]
            };
            let intensity = ((0.55 + 0.45 * rng.unit() + if emphasis { 0.15 } else { 0.0 })
                * preset_scale)
                .clamp(0.0, 1.0);
            push(
                &mut scenes,
                Scene {
                    start_ms: c.start_ms,
                    end_ms,
                    line: Some(c.line as u32),
                    first_word: c.first as u32,
                    end_word: c.end as u32,
                    effect,
                    palette,
                    intensity,
                    transition_ms: (dur / 4).clamp(120, 400) as u32,
                    variant: rng.below(8) as u32,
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
        if chunks.is_empty() && title_end < duration {
            push(
                &mut scenes,
                ambient(
                    title_end,
                    duration,
                    plain(palettes[(palette_idx + 3) % palettes.len()]),
                    0,
                ),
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
            lyrics_available: !lines.is_empty(),
            lines,
            scenes,
            page: Default::default(),
        };
        timeline.validate()?;
        Ok(timeline)
    }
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
        assert_eq!(
            t.scenes.iter().map(|s| s.effect).collect::<Vec<_>>(),
            vec![Effect::Title, Effect::Ambient]
        );
        assert!(!t.lyrics_available && t.lines.is_empty());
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
    fn karaoke_uses_one_effect_and_one_palette() {
        let (lyrics, _) = parse_lrc(LRC, Some(30_000)).unwrap();
        let cfg = PlannerConfig {
            preset: Preset::Karaoke,
            theme: Theme::Dark,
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
            let src: String = (0..200)
                .map(|i| {
                    let ms = i / 2 * 3_500 + i % 2 * 3_000;
                    let (m, s, c) = (ms / 60_000, ms / 1_000 % 60, ms % 1_000 / 10);
                    format!("[{m:02}:{s:02}.{c:02}]line {i} has words\n")
                })
                .collect();
            let (lyrics, _) = parse_lrc(&src, Some(360_000)).unwrap();
            let cfg = PlannerConfig {
                preset: Preset::Adaptive,
                theme,
            };
            let t = ProceduralPlanner
                .plan(&track(Some(360_000)), Some(&lyrics), &cfg)
                .unwrap();
            let lyric: Vec<_> = t.scenes.iter().filter(|s| s.line.is_some()).collect();
            let count = |e| lyric.iter().filter(|s| s.effect == e).count();
            let (karaoke, cuts) = (count(Effect::Karaoke), count(Effect::MatchCut));
            assert!(karaoke >= 5 && cuts >= 5, "{karaoke} karaoke, {cuts} cuts");
            assert!(karaoke + cuts < lyric.len() / 2, "a mix, not a takeover");
            for s in &lyric {
                let set = if s.effect == Effect::MatchCut {
                    print_palettes(theme)
                } else {
                    theme.palettes()
                };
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
}
