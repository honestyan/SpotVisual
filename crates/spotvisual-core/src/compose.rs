//! Pure frame composition: (timeline, playback position, viewport) -> draw list.
//!
//! Every visual is a function of the playback position, so seeking is
//! deterministic and two displays sharing the clock stay in sync. The renderer
//! only maps the draw list onto pooled entities.

use crate::timeline::{Effect, Page, Palette, Rgb, Scene, Timeline};
use crate::topology::{DisplayTopology, Route, RouteKind};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

mod scenes;
mod shape;

pub use scenes::{ARRIVAL_MS, HANDOFF_MS, arrive, can_hand_off, hand_off};
pub use shape::{Act, Fill, Print, Shape, Swap, Tile, shared_letters};

pub const MAX_TEXTS: usize = 112;
pub const MAX_RECTS: usize = 48;
pub const MAX_SHAPES: usize = 3_000;
const MAX_TRAILS: usize = 5;
const WALL_ROWS: usize = 6;
const WALL_COLS: usize = 6;
const TUNNEL_RINGS: usize = 8;
/// Background of the idle screen; tracks fade in from it and out to it.
const INK: Rgba = Rgba {
    r: 0.05,
    g: 0.05,
    b: 0.06,
    a: 1.0,
};
const FADE_IN_MS: f32 = 500.0;
const FADE_OUT_MS: f32 = 1_200.0;

/// Typeface of a text item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Face {
    #[default]
    Display,
    /// Print, for magazine pages and film credits.
    Serif,
    Typewriter,
    Hand,
    Neon,
    Anton,
    Unbounded,
    Bowlby,
    Abril,
    Slab,
    Righteous,
    Fredoka,
    Pacifico,
    Comic,
    Board,
    /// Blocky letters of old video games.
    Pixel,
}

impl Face {
    pub const ALL: [Face; 16] = [
        Face::Display,
        Face::Serif,
        Face::Typewriter,
        Face::Hand,
        Face::Neon,
        Face::Anton,
        Face::Unbounded,
        Face::Bowlby,
        Face::Abril,
        Face::Slab,
        Face::Righteous,
        Face::Fredoka,
        Face::Pacifico,
        Face::Comic,
        Face::Board,
        Face::Pixel,
    ];

    /// Size that makes this face as wide as [`Face::Display`], for faces that
    /// stand in for it. Narrow ones keep their size, they are tall instead.
    pub fn relative(self) -> f32 {
        match self {
            Face::Unbounded => 0.77,
            Face::Bowlby => 0.81,
            Face::Slab => 0.88,
            _ => 1.0,
        }
    }

    /// Average advance in ems, for fitting. Exact for the typewriter.
    fn advance_em(self) -> f32 {
        match self {
            Face::Display => 0.64,
            Face::Serif => 0.5,
            Face::Typewriter => 0.6,
            Face::Hand => 0.42,
            Face::Neon => 0.56,
            Face::Anton => 0.5,
            Face::Unbounded => 0.83,
            Face::Bowlby => 0.79,
            Face::Abril | Face::Righteous | Face::Fredoka => 0.6,
            Face::Slab => 0.72,
            Face::Pacifico => 0.56,
            Face::Comic => 0.46,
            Face::Board => 0.44,
            Face::Pixel => 1.0,
        }
    }
}

/// The lettering of ordinary lyrics. Styles with letters of their own, such as
/// neon or comic, keep those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lettering {
    #[default]
    Inter,
    Anton,
    Unbounded,
    BowlbyOne,
    AbrilFatface,
    AlfaSlab,
    Righteous,
    Fredoka,
    Pacifico,
}

impl Lettering {
    pub const ALL: [Lettering; 9] = [
        Lettering::Inter,
        Lettering::Anton,
        Lettering::Unbounded,
        Lettering::BowlbyOne,
        Lettering::AbrilFatface,
        Lettering::AlfaSlab,
        Lettering::Righteous,
        Lettering::Fredoka,
        Lettering::Pacifico,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Lettering::Inter => "Inter Display",
            Lettering::Anton => "Anton",
            Lettering::Unbounded => "Unbounded",
            Lettering::BowlbyOne => "Bowlby One",
            Lettering::AbrilFatface => "Abril Fatface",
            Lettering::AlfaSlab => "Alfa Slab One",
            Lettering::Righteous => "Righteous",
            Lettering::Fredoka => "Fredoka",
            Lettering::Pacifico => "Pacifico",
        }
    }

    pub fn face(self) -> Face {
        match self {
            Lettering::Inter => Face::Display,
            Lettering::Anton => Face::Anton,
            Lettering::Unbounded => Face::Unbounded,
            Lettering::BowlbyOne => Face::Bowlby,
            Lettering::AbrilFatface => Face::Abril,
            Lettering::AlfaSlab => Face::Slab,
            Lettering::Righteous => Face::Righteous,
            Lettering::Fredoka => Face::Fredoka,
            Lettering::Pacifico => Face::Pacifico,
        }
    }
}

/// Chinese, Japanese and Korean characters fill a whole em.
pub fn is_wide(c: char) -> bool {
    matches!(u32::from(c),
        0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

/// Estimated width of `text` in ems.
fn width_em(text: &str, face: Face) -> f32 {
    text.graphemes(true)
        .map(|g| {
            if g.starts_with(|c| matches!(c, '\u{AC00}'..='\u{D7A3}')) {
                0.92 // Korean fonts set their syllables a little tighter.
            } else if g.starts_with(is_wide) {
                1.0
            } else {
                face.advance_em()
            }
        })
        .sum()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const CLEAR: Rgba = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    pub fn from_rgb(c: Rgb, a: f32) -> Self {
        Self {
            r: f32::from(c.0[0]) / 255.0,
            g: f32::from(c.0[1]) / 255.0,
            b: f32::from(c.0[2]) / 255.0,
            a: a.clamp(0.0, 1.0),
        }
    }
    pub fn lerp(self, o: Rgba, t: f32) -> Rgba {
        let t = t.clamp(0.0, 1.0);
        Rgba {
            r: lerp(self.r, o.r, t),
            g: lerp(self.g, o.g, t),
            b: lerp(self.b, o.b, t),
            a: lerp(self.a, o.a, t),
        }
    }
    pub fn with_alpha(self, a: f32) -> Rgba {
        Rgba {
            a: (self.a * a).clamp(0.0, 1.0),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
}

impl Viewport {
    fn min_dim(self) -> f32 {
        self.width.min(self.height)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioLevels {
    /// 0..1 smoothed loudness.
    pub rms: f32,
    /// 0..1 onset confidence. Never treated as a beat grid.
    pub onset: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ComposeOptions {
    pub reduced_motion: bool,
    /// Per-display variation (0 = as planned).
    pub palette_shift: u8,
    pub audio: AudioLevels,
    pub cover: Option<CoverArt>,
    /// Bigger text, to read from across a room.
    pub party: bool,
    pub lettering: Lettering,
}

/// The album cover, shown on cards without lyrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoverArt {
    /// Width / height.
    pub aspect: f32,
    /// 0 while it loads: its place is kept free.
    pub alpha: f32,
    /// Only ever shown whole and as it is (Spotify's rules for its covers).
    pub untouched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span<'a> {
    pub text: &'a str,
    pub color: Rgba,
}

/// Up to three coloured spans laid out as one centred text block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextItem<'a> {
    pub spans: [Span<'a>; 3],
    /// Centre position in logical pixels, origin at viewport centre, +y up.
    pub x: f32,
    pub y: f32,
    pub size_px: f32,
    pub scale: f32,
    pub rotation: f32,
    /// Lower layers draw first.
    pub layer: u8,
    /// Highlighter colour behind this text, fitted to its measured size.
    pub marked: Option<Rgba>,
    /// The renderer shifts the block so the centre of span 1, not of the
    /// whole block, sits on (`x`, `y`).
    pub pivot: bool,
    pub face: Face,
}

impl<'a> TextItem<'a> {
    fn single(text: &'a str, color: Rgba, x: f32, y: f32, size_px: f32) -> Self {
        let empty = Span { text: "", color };
        Self {
            spans: [Span { text, color }, empty, empty],
            x,
            y,
            size_px,
            scale: 1.0,
            rotation: 0.0,
            layer: 2,
            marked: None,
            pivot: false,
            face: Face::Display,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectItem {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame<'a> {
    pub background: Rgba,
    /// Under everything else, in this order.
    pub shapes: Vec<Shape<'a>>,
    pub rects: Vec<RectItem>,
    pub texts: Vec<TextItem<'a>>,
    /// Over everything else.
    pub front: Vec<Shape<'a>>,
    /// Where the album cover goes, whole and in its own colours: only the
    /// alpha of `color` counts. Over the rects, under the texts.
    pub cover: Option<RectItem>,
    pub scene: Option<usize>,
    pub effect: Option<Effect>,
    pub line: Option<usize>,
    pub word: Option<usize>,
    /// 0..1 printed look: strength of the renderer's paper grain and vignette.
    pub paper: f32,
}

impl Frame<'_> {
    /// Toward the dark idle screen: 1 = as it is, 0 = dark.
    pub fn dim(&mut self, k: f32) {
        self.fade(k);
        self.background = INK.lerp(self.background, k);
        self.paper *= k;
    }

    fn fade(&mut self, alpha: f32) {
        for t in &mut self.texts {
            t.spans.iter_mut().for_each(|s| s.color.a *= alpha);
            if let Some(m) = &mut t.marked {
                m.a *= alpha;
            }
        }
        let rects = self.rects.iter_mut().chain(&mut self.cover);
        rects.for_each(|r| r.color.a *= alpha);
        let shapes = self.shapes.iter_mut().chain(&mut self.front);
        shapes.for_each(|s| s.fade(alpha));
    }

    /// Put the user's choice of lettering in the place of the usual one.
    fn letter(&mut self, lettering: Lettering) {
        let face = lettering.face();
        if face == Face::Display {
            return;
        }
        for t in self.texts.iter_mut().filter(|t| t.face == Face::Display) {
            t.face = face;
            t.size_px = (t.size_px * face.relative()).max(8.0);
        }
        for s in self.shapes.iter_mut().chain(&mut self.front) {
            let old = match s {
                Shape::Print(p) => &mut p.face,
                Shape::Act(a) => &mut a.face,
                _ => continue,
            };
            if *old == Face::Display {
                *old = face;
            }
        }
        for s in &mut self.shapes {
            if let Shape::Act(a) = s
                && a.face == face
            {
                a.size *= face.relative();
            }
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}
fn smoothstep(t: f32) -> f32 {
    let t = clamp01(t);
    t * t * (3.0 - 2.0 * t)
}
fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - clamp01(t)).powi(3)
}

/// Largest font size (≤ max) whose estimated width fits `max_w`.
pub fn fit_size(text: &str, max_w: f32, max_size: f32) -> f32 {
    fit_face(text, Face::Display, max_w, max_size)
}

fn fit_face(text: &str, face: Face, max_w: f32, max_size: f32) -> f32 {
    let w = width_em(text, face).max(face.advance_em());
    (max_w / w).min(max_size).max(8.0)
}

fn shifted(p: Palette, shift: u8) -> Palette {
    match shift % 3 {
        0 => p,
        1 => Palette {
            foreground: p.background,
            background: p.foreground,
            accent: p.accent,
        },
        _ => Palette {
            foreground: p.accent,
            background: p.background,
            accent: p.foreground,
        },
    }
}

/// Another display of the shared canvas, relative to the composition centre.
#[derive(Clone, Copy)]
struct Panel {
    x: f32,
    y: f32,
    vp: Viewport,
}

/// Context for one evaluation inside the active scene.
struct Ctx<'a> {
    tl: &'a Timeline,
    scene: &'a Scene,
    pos: u64,
    vp: Viewport,
    opts: ComposeOptions,
    pal: Palette,
    /// Active word index within the line, clamped to the scene's range.
    word: usize,
    /// ms since the active word started.
    word_t: f32,
    /// 0..1 progress through the scene.
    scene_p: f32,
    /// Fade multiplier for text lingering after its line ended.
    linger: f32,
    /// Resolved travel for cross-screen effects (output-local frame).
    route: Route,
    /// Displays a full-page effect has to fill besides the current one.
    others: Vec<Panel>,
    out: Frame<'a>,
}

impl<'a> Ctx<'a> {
    /// Put the album cover, if there is one, in a square of `side` around
    /// `y` (both in screen heights). It is never cropped, moved or covered.
    fn cover(&mut self, y: f32, side: f32, a: f32) -> bool {
        let Some(art) = self.opts.cover else {
            return false;
        };
        let side = (self.vp.height * side).min(self.vp.width * 0.7);
        let aspect = art.aspect.clamp(0.2, 5.0);
        self.out.cover = Some(RectItem {
            x: 0.0,
            y: self.vp.height * y,
            w: side * aspect.min(1.0),
            h: side / aspect.max(1.0),
            color: Rgba {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: art.alpha * a,
            },
        });
        true
    }

    fn fg(&self, a: f32) -> Rgba {
        Rgba::from_rgb(self.pal.foreground, a * self.linger)
    }
    fn accent(&self, a: f32) -> Rgba {
        Rgba::from_rgb(self.pal.accent, a * self.linger)
    }
    fn word_text(&self, i: usize) -> Option<&'a str> {
        let line = &self.tl.lines[self.scene.line? as usize];
        line.words.get(i).map(|w| w.text.as_str())
    }
    fn active(&self) -> &'a str {
        self.word_text(self.word).unwrap_or("")
    }
    fn text(&mut self, item: TextItem<'a>) {
        if self.out.texts.len() < MAX_TEXTS && item.size_px.is_finite() && item.scale.is_finite() {
            self.out.texts.push(item);
        }
    }
    fn rect(&mut self, r: RectItem) {
        if self.out.rects.len() < MAX_RECTS && r.w > 0.0 && r.h > 0.0 {
            self.out.rects.push(r);
        }
    }
    fn outline(&mut self, w: f32, h: f32, thick: f32, color: Rgba) {
        let (hw, hh) = (w / 2.0, h / 2.0);
        self.rect(RectItem {
            x: 0.0,
            y: hh,
            w,
            h: thick,
            color,
        });
        self.rect(RectItem {
            x: 0.0,
            y: -hh,
            w,
            h: thick,
            color,
        });
        self.rect(RectItem {
            x: -hw,
            y: 0.0,
            w: thick,
            h,
            color,
        });
        self.rect(RectItem {
            x: hw,
            y: 0.0,
            w: thick,
            h,
            color,
        });
    }
    /// Punch: fast scale-in then smooth decay, from word onset.
    fn punch(&self, strength: f32) -> f32 {
        if self.opts.reduced_motion {
            return 1.0;
        }
        let t = self.word_t;
        let peak = 1.0 + 0.35 * strength * self.scene.intensity;
        let s = if t < 70.0 {
            lerp(0.88, peak, t / 70.0)
        } else {
            1.0 + (peak - 1.0) * (-(t - 70.0) / 180.0).exp()
        };
        s * (1.0 + 0.12 * self.opts.audio.onset)
    }
    fn alternating(&self, a: f32) -> Rgba {
        if self.word.is_multiple_of(2) {
            self.fg(a)
        } else {
            self.accent(a)
        }
    }
}

/// Byte range of word `i` within a normalized line.
fn word_byte_range(tl: &Timeline, line: usize, i: usize) -> (usize, usize) {
    let words = &tl.lines[line].words;
    let start: usize = words[..i].iter().map(|w| w.text.len()).sum();
    let spaces = words[..=i].iter().skip(1).filter(|w| !w.glued).count();
    let start = start + spaces;
    (start, start + words[i].text.len())
}

fn chunk_text<'a>(tl: &'a Timeline, s: &Scene) -> (&'a str, usize) {
    let line = s.line.unwrap_or(0) as usize;
    let (a, _) = word_byte_range(tl, line, s.first_word as usize);
    let (_, b) = word_byte_range(tl, line, s.end_word as usize - 1);
    (&tl.lines[line].text[a..b], a)
}

fn punch_zoom(c: &mut Ctx) {
    let vp = c.vp;
    let w = c.active();
    let size = fit_size(w, vp.width * 0.86, vp.height * 0.55);
    let mut item = TextItem::single(w, c.alternating(1.0), 0.0, 0.0, size);
    item.scale = c.punch(1.0);
    c.text(item);
}

fn word_focus(c: &mut Ctx) {
    let vp = c.vp;
    let w = c.active();
    let size = fit_size(w, vp.width * 0.8, vp.height * 0.34);
    let rise = if c.opts.reduced_motion {
        0.0
    } else {
        (1.0 - ease_out_cubic(c.word_t / 220.0)) * vp.height * 0.06
    };
    let mut main = TextItem::single(w, c.fg(1.0), 0.0, -rise, size);
    main.scale = c.punch(0.4);
    c.text(main);
    let small = size * 0.34;
    if let Some(prev) = c
        .word
        .checked_sub(1)
        .filter(|i| *i >= c.scene.first_word as usize)
        .and_then(|i| c.word_text(i))
    {
        let item = TextItem::single(prev, c.accent(0.55), 0.0, size * 0.62 + small * 0.5, small);
        c.text(item);
    }
    if let Some(next) = Some(c.word + 1)
        .filter(|i| *i < c.scene.end_word as usize)
        .and_then(|i| c.word_text(i))
    {
        let item = TextItem::single(next, c.fg(0.3), 0.0, -(size * 0.62 + small * 0.5), small);
        c.text(item);
    }
}

fn editorial(c: &mut Ctx) {
    let vp = c.vp;
    let line = c.scene.line.unwrap_or(0) as usize;
    let (from, to) = word_byte_range(c.tl, line, c.word);
    let rows = if c.opts.party {
        Rows::new(
            c,
            Face::Display,
            vp.width * 0.9,
            vp.height * 0.6,
            vp.height * 0.26,
        )
    } else {
        Rows::single(c, vp.width * 0.9, vp.height * 0.16)
    };
    let size = rows.size;
    // Giant faint active word as an editorial backdrop.
    let w = c.active();
    let mut back = TextItem::single(
        w,
        c.accent(0.12),
        0.0,
        0.0,
        fit_size(w, vp.width * 1.1, vp.height * 0.9),
    );
    back.layer = 1;
    c.text(back);
    let scale = if c.opts.reduced_motion {
        1.0
    } else {
        1.0 + 0.02 * c.scene_p
    };
    let colors = [c.fg(1.0), c.accent(1.0), c.fg(0.35)];
    rows.draw(c, from, to, 0.0, scale, colors);
    // Underline rule that grows with scene progress.
    let rule_w = vp.width
        * 0.9
        * if c.opts.reduced_motion {
            1.0
        } else {
            ease_out_cubic(c.scene_p * 1.6)
        };
    let col = c.accent(0.9);
    c.rect(RectItem {
        x: 0.0,
        y: rows.y(rows.rows.len() - 1) - size * 0.75,
        w: rule_w,
        h: (size * 0.06).max(2.0),
        color: col,
    });
}

/// Sing-along line: words already sung, the sung word in the accent and the
/// rest dimmed, a progress rule under the chunk and the next lyric below.
fn karaoke(c: &mut Ctx) {
    let vp = c.vp;
    let line = c.scene.line.unwrap_or(0) as usize;
    let (from, to) = word_byte_range(c.tl, line, c.word);
    let rows = if c.opts.party {
        Rows::new(
            c,
            Face::Display,
            vp.width * 0.9,
            vp.height * 0.52,
            vp.height * 0.24,
        )
    } else {
        Rows::single(c, vp.width * 0.9, vp.height * 0.13)
    };
    let size = rows.size;
    let colors = [c.fg(0.9), c.accent(1.0), c.fg(0.35)];
    rows.draw(c, from, to, size * 0.45, 1.0, colors);
    let last = rows.y(rows.rows.len() - 1) + size * 0.45;
    // Progress through the chunk by time, so the rule moves with the singing.
    let words = &c.tl.lines[line].words;
    let (from, to) = (
        words[c.scene.first_word as usize].start_ms,
        words[c.scene.end_word as usize - 1].end_ms,
    );
    let p = clamp01(c.pos.saturating_sub(from) as f32 / to.saturating_sub(from).max(1) as f32);
    let full = vp.width * 0.9;
    let col = c.accent(0.9);
    c.rect(RectItem {
        x: -full / 2.0 + full * p / 2.0,
        y: last - size * 0.75,
        w: full * p,
        h: (size * 0.05).max(2.0),
        color: col,
    });
    let next = c
        .out
        .scene
        .and_then(|si| c.tl.scenes[si + 1..].iter().find(|s| s.line.is_some()));
    if let Some(n) = next {
        let (text, _) = chunk_text(c.tl, n);
        // Between the QR code and the note of the next song in party mode.
        let (width, max) = if c.opts.party {
            (0.64, (size * 0.55).min(vp.height * 0.06))
        } else {
            (0.8, size * 0.55)
        };
        let small = fit_size(text, vp.width * width, max);
        let y = last - size * 0.75 - (size * 0.75).min(vp.height * 0.1) - small * 0.5;
        let item = TextItem::single(text, c.fg(0.4), 0.0, y, small);
        c.text(item);
    }
}

/// One printed sheet: everything on it shares a tilt, a zoom and a blur centre.
#[derive(Clone, Copy)]
struct Sheet {
    x: f32,
    y: f32,
    tilt: f32,
    zoom: f32,
}

/// Leading of the print face in ems (the renderer uses the same).
pub const LINE_HEIGHT_EM: f32 = 1.1;

impl Sheet {
    /// Print `text` with its centre (or its span 1) at `at`, turned by `turn`.
    /// Lens blur: faint copies at slightly different zooms coincide in the
    /// centre of the sheet and spread toward its edges.
    fn print<'a>(
        self,
        c: &mut Ctx<'a>,
        text: [&'a str; 3],
        at: (f32, f32),
        size: f32,
        turn: f32,
        pivot: bool,
    ) {
        const COPIES: i32 = 8;
        const STEP: f32 = 0.0035;
        let color = Rgba::from_rgb(c.pal.foreground, 0.35);
        let mut spans = text.map(|text| Span { text, color });
        if pivot {
            spans[1].color.a = 0.0; // the highlighted word is printed once, on top
        }
        let (sin, cos) = self.tilt.sin_cos();
        for k in 0..COPIES {
            let f = self.zoom * (1.0 + (k as f32 - (COPIES - 1) as f32 / 2.0) * STEP);
            c.text(TextItem {
                spans,
                x: self.x + (at.0 * cos - at.1 * sin) * f,
                y: self.y + (at.0 * sin + at.1 * cos) * f,
                size_px: size,
                scale: f,
                rotation: self.tilt + turn,
                layer: 1,
                marked: None,
                pivot,
                face: Face::Serif,
            });
        }
    }
}

/// Up to `n` whole lines of the page from somewhere at random.
fn passage<'a>(page: &'a Page, rng: &mut crate::hash::Rng, n: usize) -> (&'a str, usize) {
    // The last copy is only there to be read into.
    let mut at = rng.below(page.text.len() - page.copy_len.min(page.text.len() - 1));
    while page.text.as_bytes()[at] != b'\n' {
        at += 1; // every copy ends with a newline
    }
    let rest = page.text[at..].trim_start_matches('\n');
    let end = rest
        .match_indices('\n')
        .nth(n - 1)
        .map_or(rest.len(), |m| m.0);
    let t = rest[..end].trim_end();
    (t, t.lines().count())
}

/// Text match cut (magazine style): a printed paragraph of the song's own
/// words with the sung word under a highlighter in the centre, the title as a
/// vertical headline and small print around it, blurred toward the edges.
/// Every word hard-cuts to a new layout that has the next word in the same
/// spot. The paper keeps its colour (no flashing).
fn match_cut<'a>(c: &mut Ctx<'a>) {
    let Viewport {
        width: w,
        height: h,
    } = c.vp;
    let tl = c.tl;
    let page = tl.page();
    let line = c.scene.line.unwrap_or(0) as usize;
    let seed =
        tl.seed ^ ((line as u64) << 16) ^ c.word as u64 ^ (u64::from(c.opts.palette_shift) << 48);
    let mut rng = crate::hash::Rng::new(seed);
    let mut sheet = |x, y| {
        let (tilt, zoom) = ((rng.unit() * 2.0 - 1.0) * 0.035, 1.0 + 0.12 * rng.unit());
        let still = c.opts.reduced_motion;
        Sheet {
            x,
            y,
            tilt: if still { 0.0 } else { tilt },
            zoom: if still { 1.0 } else { zoom },
        }
    };
    let main = sheet(0.0, 0.0);
    let sides: Vec<(Sheet, Viewport)> = std::mem::take(&mut c.others)
        .into_iter()
        .map(|p| (sheet(p.x, p.y), p.vp))
        .collect();

    // The paragraph around the word, from a copy with a random column width.
    let text = page.text.as_str();
    let line_at: usize = tl.lines[..line].iter().map(|l| l.text.len() + 1).sum();
    let (a, b) = word_byte_range(tl, line, c.word);
    let copy = (page.first + rng.below(Page::COLUMNS)) * page.copy_len + line_at;
    let (a, b) = (copy + a, copy + b);
    let (above, below) = [(1, 1), (2, 1), (1, 2)][rng.below(3)];
    let from = text[..a]
        .rmatch_indices('\n')
        .nth(above)
        .map_or(0, |m| m.0 + 1);
    let to = text[b..]
        .match_indices('\n')
        .nth(below)
        .map_or(text.len(), |m| b + m.0);
    let word = &text[a..b];
    let size = (h * (0.1 + 0.02 * rng.unit())).min(fit_size(word, w * 0.7, h));
    main.print(
        c,
        [&text[from..a], word, &text[b..to]],
        (0.0, 0.0),
        size,
        0.0,
        true,
    );
    let ems = |t: &str| width_em(t, Face::Serif);
    let on = |ems: f32| ems * size;
    let left = on(ems(text[from..a].rsplit('\n').next().unwrap_or(""))) + on(ems(word)) / 2.0;
    let widest = |t: &str| t.lines().map(ems).fold(0.0, f32::max);
    let longest = widest(&text[from..to]);
    let right = on(longest) - left;

    // Headline and byline up the side that the paragraph leaves free.
    let (side, extent) = if left <= right {
        (-1.0, left)
    } else {
        (1.0, right)
    };
    let turn = std::f32::consts::FRAC_PI_2;
    let mut edge = extent.max(on(ems(word)) / 2.0) + size * 0.6;
    for (t, len, max) in [(&page.headline, 1.0, 0.27), (&page.byline, 0.8, 0.12)] {
        let room = w / 2.0 / main.zoom - edge;
        // Capitals are wider than the average `fit_size` assumes.
        let s = fit_size(t, h * len, h * max).min(room);
        if s < h * 0.05 || t.is_empty() {
            break;
        }
        main.print(
            c,
            [t, "", ""],
            (side * (edge + s / 2.0), 0.0),
            s,
            turn,
            false,
        );
        edge += s;
    }

    // Small print above or below the paragraph: as many lines as fit, because
    // the rest would run onto a neighbouring display.
    let small = size * 0.5;
    let lead = LINE_HEIGHT_EM * size;
    let (dir, rows) = if rng.below(3) == 0 {
        (1.0, above)
    } else {
        (-1.0, below)
    };
    let start = (rows as f32 + 0.5) * lead + h * 0.05;
    let room = h * 0.47 / main.zoom - start;
    let fits = (room / (LINE_HEIGHT_EM * small)).max(0.0) as usize;
    if fits > 0 {
        let (t, n) = passage(page, &mut rng, fits.min(4));
        let y = dir * (start + n as f32 * LINE_HEIGHT_EM * small / 2.0);
        let x = (right - left) / 2.0 * 0.6 + (rng.unit() - 0.5) * w * 0.1;
        // Clear of the headline.
        let half = widest(t) * small / 2.0;
        let x = if side < 0.0 {
            x.max(half - left)
        } else {
            x.min(right - half)
        };
        main.print(c, [t, "", ""], (x, y), small, 0.0, false);
    }

    // Other displays: a spread with the headline and more of the text.
    for (s, vp) in sides {
        let flip = if rng.below(2) == 0 { 1.0 } else { -1.0 };
        let big = fit_size(&page.headline, vp.width * 0.72, vp.height * 0.3);
        let at = (0.0, flip * vp.height * 0.22);
        s.print(c, [&page.headline, "", ""], at, big, 0.0, false);
        let (t, _) = passage(page, &mut rng, 4);
        let at = (
            (rng.unit() - 0.5) * vp.width * 0.4,
            -flip * vp.height * 0.18,
        );
        s.print(c, [t, "", ""], at, vp.height * 0.085, 0.0, false);
    }

    // The highlighted word on top. Ink or paper colour, whichever reads better.
    let (fg, bg, marker) = (c.pal.foreground, c.pal.background, c.pal.accent);
    let ink = if marker.contrast(fg) >= marker.contrast(bg) {
        fg
    } else {
        bg
    };
    c.text(TextItem {
        scale: main.zoom,
        rotation: main.tilt,
        layer: 3,
        marked: Some(Rgba::from_rgb(marker, 1.0)),
        face: Face::Serif,
        ..TextItem::single(word, Rgba::from_rgb(ink, 1.0), 0.0, 0.0, size)
    });
}

fn letter_focus(c: &mut Ctx) {
    let vp = c.vp;
    let w = c.active();
    let graphemes: Vec<(usize, &str)> = w.grapheme_indices(true).collect();
    if graphemes.is_empty() {
        return;
    }
    let word = &c.tl.lines[c.scene.line.unwrap_or(0) as usize].words[c.word];
    let span = (word.end_ms - word.start_ms).max(1) as f32;
    let idx = ((c.word_t / span) * graphemes.len() as f32)
        .floor()
        .clamp(0.0, graphemes.len() as f32 - 1.0) as usize;
    let (byte, g) = graphemes[idx];
    let letter: &str = &w[byte..byte + g.len()];
    let letter_t = c.word_t - idx as f32 * span / graphemes.len() as f32;
    let mut big = TextItem::single(
        letter,
        c.accent(1.0),
        0.0,
        vp.height * 0.06,
        vp.min_dim() * 0.7,
    );
    if !c.opts.reduced_motion {
        big.scale = 1.0 + 0.25 * c.scene.intensity * (-letter_t / 140.0).exp();
        big.rotation = if c.scene.variant.is_multiple_of(2) {
            0.06
        } else {
            -0.06
        } * (-letter_t / 200.0).exp();
    }
    big.layer = 1;
    c.text(big);
    let size = fit_size(w, vp.width * 0.6, vp.height * 0.12);
    let item = TextItem::single(w, c.fg(1.0), 0.0, -vp.height * 0.36, size);
    c.text(item);
}

fn repetition_wall(c: &mut Ctx) {
    let vp = c.vp;
    let w = c.active();
    let row_h = vp.height / WALL_ROWS as f32;
    let size = (row_h * 0.78).min(fit_size(w, vp.width * 0.45, row_h));
    let tile_w = (width_em(w, Face::Display) * size + size * 0.6).max(size);
    let cols = ((vp.width / tile_w).ceil() as usize + 2).min(WALL_COLS);
    let speed = if c.opts.reduced_motion {
        0.0
    } else {
        0.06 + 0.08 * c.scene.intensity
    };
    let active_row = (c.word + c.scene.variant as usize) % WALL_ROWS;
    for r in 0..WALL_ROWS {
        let dir = if r % 2 == 0 { 1.0 } else { -1.0 };
        let shift = (c.pos as f32 * speed * dir).rem_euclid(tile_w);
        let y = vp.height / 2.0 - row_h * (r as f32 + 0.5);
        let color = if r == active_row {
            c.accent(1.0)
        } else {
            c.fg(0.28)
        };
        for k in 0..cols {
            let x = -vp.width / 2.0 - tile_w + shift + k as f32 * tile_w + tile_w / 2.0;
            let mut item = TextItem::single(w, color, x, y, size);
            item.layer = if r == active_row { 2 } else { 1 };
            c.text(item);
        }
    }
}

fn tunnel_rings(c: &mut Ctx, alpha: f32, speed_ms: f32) {
    let vp = c.vp;
    let phase = if c.opts.reduced_motion {
        0.35
    } else {
        (c.pos as f32 / speed_ms).fract()
    };
    let thick = (vp.min_dim() * 0.008).max(2.0);
    for k in 0..TUNNEL_RINGS {
        let s = ((k as f32 + phase) / TUNNEL_RINGS as f32).fract();
        let s2 = s * s * (1.0 + 0.04 * c.opts.audio.rms);
        let a = alpha * smoothstep(s * 3.0) * (1.0 - s * 0.4);
        let col = if k % 2 == 0 {
            c.accent(a)
        } else {
            c.fg(a * 0.7)
        };
        c.outline(vp.width * s2 * 1.05, vp.height * s2 * 1.05, thick, col);
    }
}

fn geometry_tunnel(c: &mut Ctx) {
    tunnel_rings(c, 0.9, 2_400.0 - 1_200.0 * c.scene.intensity);
    let vp = c.vp;
    let w = c.active();
    let size = fit_size(w, vp.width * 0.6, vp.height * 0.26);
    let mut item = TextItem::single(w, c.fg(1.0), 0.0, 0.0, size);
    item.scale = c.punch(0.6);
    c.text(item);
}

fn motion_trails(c: &mut Ctx) {
    let vp = c.vp;
    let w = c.active();
    let size = fit_size(w, vp.width * 0.7, vp.height * 0.4);
    // Deterministic path: glide in from one side, settle at centre.
    let dir = if c.scene.variant.is_multiple_of(2) {
        1.0
    } else {
        -1.0
    };
    let pos_at = |t: f32| -> (f32, f32) {
        let k = 1.0 - ease_out_cubic(t / 380.0);
        (
            dir * k * vp.width * 0.35,
            k * vp.height * 0.08 * if c.scene.variant % 4 < 2 { 1.0 } else { -1.0 },
        )
    };
    let trails = if c.opts.reduced_motion { 0 } else { MAX_TRAILS };
    for k in (1..=trails).rev() {
        let (x, y) = pos_at(c.word_t - k as f32 * 45.0);
        let mut item = TextItem::single(
            w,
            c.accent(0.5 * (1.0 - k as f32 / (trails as f32 + 1.0))),
            x,
            y,
            size,
        );
        item.layer = 1;
        c.text(item);
    }
    let (x, y) = if c.opts.reduced_motion {
        (0.0, 0.0)
    } else {
        pos_at(c.word_t)
    };
    let item = TextItem::single(w, c.fg(1.0), x, y, size);
    c.text(item);
}

fn gradient_invert(c: &mut Ctx) {
    let vp = c.vp;
    // Smooth inversion over at least 40% of the scene (never a hard flash).
    let t = if c.opts.reduced_motion {
        0.0
    } else {
        smoothstep(c.scene_p / 0.4)
    };
    // Start from the crossfaded background so the scene entry never flashes.
    let bg = c
        .out
        .background
        .lerp(Rgba::from_rgb(c.pal.foreground, 1.0), t);
    let fg = Rgba::from_rgb(c.pal.foreground, 1.0)
        .lerp(Rgba::from_rgb(c.pal.background, 1.0), t)
        .with_alpha(c.linger);
    c.out.background = bg;
    // Vertical gradient bands toward the accent colour.
    const BANDS: usize = 8;
    let band_h = vp.height / BANDS as f32;
    for i in 0..BANDS {
        let k = i as f32 / (BANDS - 1) as f32;
        let col = bg.lerp(Rgba::from_rgb(c.pal.accent, 1.0), k * 0.55);
        c.rect(RectItem {
            x: 0.0,
            y: -vp.height / 2.0 + band_h * (i as f32 + 0.5),
            w: vp.width,
            h: band_h + 1.0,
            color: col,
        });
    }
    let w = c.active();
    let size = fit_size(w, vp.width * 0.84, vp.height * 0.42);
    let mut item = TextItem::single(w, fg, 0.0, 0.0, size);
    item.scale = c.punch(0.5);
    c.text(item);
}

/// The track title in up to three rows that rise one after the other, a rule
/// that draws itself and the artists below. Leaves again before the song starts.
fn title_card<'a>(c: &mut Ctx<'a>) {
    let vp = c.vp;
    let title: &'a str = &c.tl.title;
    let artists: &'a str = &c.tl.artists;
    let still = c.opts.reduced_motion;
    let t = c.pos.saturating_sub(c.scene.start_ms) as f32;
    let left = (c.scene.end_ms - c.pos.min(c.scene.end_ms)) as f32;
    // Too short a card just stays.
    let leave = if c.scene.end_ms - c.scene.start_ms > 2_500 {
        smoothstep(left / 450.0)
    } else {
        1.0
    };
    // With a cover the text moves to the lower part of the screen.
    let covered = c.cover(0.2, 0.46, smoothstep(t / 600.0) * leave);
    let (centre, max_h, max_size) = if covered {
        (-0.17, 0.2, 0.12)
    } else {
        (0.07, 0.46, 0.24)
    };
    let (rows, size) = balanced_rows(
        title,
        Face::Display,
        vp.width * 0.84,
        vp.height * max_h,
        vp.height * max_size,
    );
    let lead = size * LINE_HEIGHT_EM;
    let top = vp.height * centre + (rows.len() as f32 - 1.0) * lead / 2.0;
    let out_y = if still {
        0.0
    } else {
        (1.0 - leave) * size * 0.4
    };
    for (i, row) in rows.iter().enumerate() {
        let k = ease_out_cubic((t - 150.0 - 140.0 * i as f32) / 600.0);
        let rise = if still { 0.0 } else { (1.0 - k) * size * 0.7 };
        let y = top - i as f32 * lead - rise + out_y;
        let mut item = TextItem::single(row, c.fg(k * leave), 0.0, y, size);
        if !still {
            item.scale = 1.0 + 0.02 * c.scene_p;
        }
        c.text(item);
    }
    let below = top - (rows.len() as f32 - 1.0) * lead - size * 0.78;
    let col = c.accent(0.9 * leave);
    c.rect(RectItem {
        x: 0.0,
        y: below,
        w: vp.width * 0.3 * ease_out_cubic((t - 500.0) / 900.0) * leave,
        h: (vp.height * 0.006).max(2.0),
        color: col,
    });
    if !artists.is_empty() {
        let small = fit_size(artists, vp.width * 0.7, vp.height * 0.06);
        let a = smoothstep((t - 750.0) / 600.0) * leave;
        let item = TextItem::single(artists, c.fg(0.85 * a), 0.0, below - small * 1.3, small);
        c.text(item);
    }
}

/// Closing card: the title once more, and a rule that shrinks to nothing as
/// the track ends. [`bookends`] fades it to dark.
fn outro<'a>(c: &mut Ctx<'a>) {
    let vp = c.vp;
    let title: &'a str = &c.tl.title;
    let artists: &'a str = &c.tl.artists;
    let a = smoothstep(c.pos.saturating_sub(c.scene.start_ms) as f32 / 900.0);
    if scenes::mosaic(c) {
        return;
    }
    let mid = if c.cover(0.2, 0.42, a) {
        -vp.height * 0.23
    } else {
        0.0
    };
    let size = fit_size(title, vp.width * 0.6, vp.height * 0.09);
    let item = TextItem::single(title, c.fg(a), 0.0, mid + size * 0.5, size);
    c.text(item);
    if !artists.is_empty() {
        let small = fit_size(artists, vp.width * 0.5, size * 0.45);
        let item = TextItem::single(artists, c.fg(0.7 * a), 0.0, mid - size * 0.95, small);
        c.text(item);
    }
    let col = c.accent(0.9 * a);
    c.rect(RectItem {
        x: 0.0,
        y: mid - size * 0.3,
        w: vp.width * 0.3 * (1.0 - clamp01(c.scene_p)),
        h: (vp.height * 0.004).max(2.0),
        color: col,
    });
}

/// `text` broken at spaces into one to three rows of similar length, whichever
/// allows the largest size within the bounds.
fn balanced_rows(
    text: &str,
    face: Face,
    max_w: f32,
    max_h: f32,
    max_size: f32,
) -> (Vec<&str>, f32) {
    let mut best: (Vec<&str>, f32) = (vec![text], 0.0);
    let breaks = crate::lyrics::row_breaks(text);
    for n in 1..=3 {
        let mut rows: Vec<&str> = Vec::new();
        let mut rest = text;
        for left in (1..=n).rev() {
            let target = width_em(rest, face) / left as f32;
            // Break at the word nearest to the ideal width.
            let done = text.len() - rest.len();
            let cut = breaks
                .iter()
                .filter(|i| left > 1 && **i > done)
                .map(|i| i - done)
                .min_by(|a, b| {
                    let off = |i: usize| (width_em(rest[..i].trim_end(), face) - target).abs();
                    off(*a).total_cmp(&off(*b))
                })
                .unwrap_or(rest.len());
            rows.push(rest[..cut].trim_end());
            rest = &rest[cut..];
            if rest.is_empty() {
                break;
            }
        }
        let widest = rows.iter().map(|r| width_em(r, face)).fold(0.1, f32::max);
        let size = (max_w / widest)
            .min(max_h / (rows.len() as f32 * LINE_HEIGHT_EM))
            .min(max_size)
            .max(8.0);
        if size > best.1 * 1.05 {
            best = (rows, size);
        }
    }
    best
}

fn second_line(c: &mut Ctx<'_>) {
    let Some(line) = c.scene.line.map(|i| &c.tl.lines[i as usize]) else {
        return;
    };
    let text = line.second.trim();
    if text.is_empty() {
        return;
    }
    let face = Face::Serif;
    let max_w = c.vp.width * 0.90;
    let (rows, size) = balanced_rows(text, face, max_w, c.vp.height * 0.16, c.vp.height * 0.045);
    let widest = rows.iter().map(|r| width_em(r, face)).fold(0.1, f32::max);
    let size = size.min(max_w / widest);
    let step = size * LINE_HEIGHT_EM;
    let pad = size * 0.45;
    // Keep glyphs inside the camera's small beat zoom.
    let margin = c.vp.height * 0.03;
    let bottom = -c.vp.height * 0.5;
    let height = rows.len() as f32 * step + 2.0 * pad + margin;
    // Keep the caption even in scenes that fill the frame's item budget.
    c.out.rects.truncate(MAX_RECTS - 1);
    c.out.texts.truncate(MAX_TEXTS - rows.len());
    c.rect(RectItem {
        x: 0.0,
        y: bottom + height * 0.5,
        w: c.vp.width,
        h: height,
        color: Rgba::from_rgb(Rgb::hex(0x000000), 0.76 * c.linger),
    });
    let color = Rgba::from_rgb(Rgb::hex(0xFFFFFF), c.linger);
    for (i, row) in rows.into_iter().rev().enumerate() {
        let mut item = TextItem::single(
            row,
            color,
            0.0,
            bottom + margin + pad + (i as f32 + 0.5) * step,
            size,
        );
        item.face = face;
        item.layer = 6;
        // Renderer rasterizes at a minimum of 8 px; fit longer unbroken text via scale.
        item.scale = (size / 8.0).min(1.0);
        c.text(item);
    }
}

/// A row of the scene's lyrics as bytes of the line, for effects that colour
/// text by how far it has been sung.
struct Rows<'a> {
    line: &'a str,
    rows: Vec<(usize, usize)>,
    size: f32,
}

impl<'a> Rows<'a> {
    fn new(c: &Ctx<'a>, face: Face, max_w: f32, max_h: f32, max_size: f32) -> Self {
        let line: &'a str = &c.tl.lines[c.scene.line.unwrap_or(0) as usize].text;
        let (chunk, base) = chunk_text(c.tl, c.scene);
        let (rows, size) = balanced_rows(chunk, face, max_w, max_h, max_size);
        let offset = |r: &str| base + (r.as_ptr() as usize - chunk.as_ptr() as usize);
        Self {
            line,
            rows: rows
                .iter()
                .map(|r| (offset(r), offset(r) + r.len()))
                .collect(),
            size,
        }
    }

    /// All of the chunk in one row.
    fn single(c: &Ctx<'a>, max_w: f32, max_size: f32) -> Self {
        let (chunk, base) = chunk_text(c.tl, c.scene);
        Self {
            line: &c.tl.lines[c.scene.line.unwrap_or(0) as usize].text,
            rows: vec![(base, base + chunk.len())],
            size: fit_size(chunk, max_w, max_size),
        }
    }

    /// Draw the rows in the colours of sung text, the word at `from..to`, and
    /// text still to come.
    fn draw(
        &self,
        c: &mut Ctx<'a>,
        from: usize,
        to: usize,
        dy: f32,
        scale: f32,
        colors: [Rgba; 3],
    ) {
        for i in 0..self.rows.len() {
            let parts = self.split(i, from, to);
            c.text(TextItem {
                spans: std::array::from_fn(|k| Span {
                    text: parts[k],
                    color: colors[k],
                }),
                scale,
                ..TextItem::single("", colors[0], 0.0, self.y(i) * scale + dy, self.size)
            });
        }
    }

    /// Row `i` split into the parts before `from`, up to `to`, and after it.
    fn split(&self, i: usize, from: usize, to: usize) -> [&'a str; 3] {
        let (a, b) = self.rows[i];
        let (from, to) = (from.clamp(a, b), to.clamp(a, b));
        [&self.line[a..from], &self.line[from..to], &self.line[to..b]]
    }

    fn y(&self, i: usize) -> f32 {
        ((self.rows.len() as f32 - 1.0) / 2.0 - i as f32) * self.size * LINE_HEIGHT_EM
    }
}

/// How far the active word has been written: byte positions in the line of the
/// letter being written now, and how complete it is (0..1).
fn writing(c: &Ctx, share: f32) -> (usize, usize, f32) {
    let line = c.scene.line.unwrap_or(0) as usize;
    let (a, _) = word_byte_range(c.tl, line, c.word);
    let word = &c.tl.lines[line].words[c.word];
    let n = word.text.graphemes(true).count().max(1) as f32;
    // Hurry enough to finish the word in time, but never dawdle.
    let ms = ((word.end_ms - word.start_ms) as f32 * share).clamp(60.0, n * 110.0);
    let p = c.word_t / ms * n;
    word.text
        .grapheme_indices(true)
        .enumerate()
        .find(|(k, _)| p < (*k + 1) as f32)
        .map_or(
            (a + word.text.len(), a + word.text.len(), 1.0),
            |(k, (i, g))| (a + i, a + i + g.len(), clamp01(p - k as f32)),
        )
}

/// A typed page. Letters land in time with the singing, the finished lines
/// move up, and the word being typed is in red.
fn typewriter<'a>(c: &mut Ctx<'a>) {
    let vp = c.vp;
    let em = Face::Typewriter.advance_em();
    let (columns, tall) = if c.opts.party {
        (22.0, 0.12)
    } else {
        (30.0, 0.085)
    };
    let size = (vp.height * tall).min(vp.width * 0.8 / (columns * em));
    let lead = size * 1.45;
    let left = -columns * em * size / 2.0;
    let tl = c.tl;
    let current = c.scene.line.unwrap_or(0) as usize;
    let (from, to, _) = writing(c, 0.7);
    let (word, _) = word_byte_range(tl, current, c.word);

    // Break lines at the right margin like a typist: (line, start, end).
    let mut rows: Vec<(usize, usize, usize)> = Vec::new();
    for l in current.saturating_sub(4)..=current {
        let text = tl.lines[l].text.as_str();
        let mut start = 0;
        for (i, _) in text.match_indices(' ').chain([(text.len(), "")]) {
            let last_break = rows
                .last()
                .filter(|r| r.0 == l && r.1 == start)
                .map(|r| r.2);
            if width_em(&text[start..i], Face::Typewriter) > columns * em
                && let Some(b) = last_break
            {
                start = b + 1;
                rows.push((l, start, i));
            } else if last_break.is_some() {
                rows.last_mut().expect("just seen").2 = i;
            } else {
                rows.push((l, start, i));
            }
        }
    }
    let at = rows
        .iter()
        .rposition(|r| r.0 == current && r.1 <= from)
        .unwrap_or(rows.len() - 1);
    // Carriage return: the page moves up as a new row begins.
    let (_, start, _) = rows[at];
    let fresh = start == word || (start == 0 && c.word == 0);
    let turn = if fresh && !c.opts.reduced_motion {
        1.0 - ease_out_cubic(c.word_t / 160.0)
    } else {
        0.0
    };
    for (i, &(l, a, b)) in rows.iter().enumerate().take(at + 1) {
        let up = (at - i) as f32 - turn;
        let y = -vp.height * 0.08 + up * lead;
        if y > vp.height * 0.45 {
            continue;
        }
        let text = tl.lines[l].text.as_str();
        let old = c.fg(0.75 / (1.0 + 0.35 * up.max(0.0)));
        let clear = Rgba { a: 0.0, ..old };
        let spans = if i == at {
            let (typed, red) = (to.clamp(a, b), word.clamp(a, b));
            [
                Span {
                    text: &text[a..red.min(typed)],
                    color: c.fg(1.0),
                },
                Span {
                    text: &text[red.min(typed)..typed],
                    color: c.accent(1.0),
                },
                Span {
                    text: &text[typed..b],
                    color: clear,
                },
            ]
        } else {
            [&text[a..b], "", ""].map(|text| Span { text, color: old })
        };
        let width = |t: &str| width_em(t, Face::Typewriter) * size;
        c.text(TextItem {
            spans,
            x: left + width(&text[a..b]) / 2.0,
            y,
            size_px: size,
            scale: 1.0,
            rotation: 0.0,
            layer: 2,
            marked: None,
            pivot: false,
            face: Face::Typewriter,
        });
        if i == at {
            let x = left + width(&text[a..to.clamp(a, b)]) + size * 0.32;
            let col = c.fg(0.8);
            c.rect(RectItem {
                x,
                y: y - size * 0.42,
                w: size * 0.52,
                h: (size * 0.09).max(2.0),
                color: col,
            });
        }
    }
}

/// Neon tubes: dark until their word is sung, then they flicker on and glow.
fn neon(c: &mut Ctx) {
    let vp = c.vp;
    let rows = Rows::new(
        c,
        Face::Neon,
        vp.width * 0.78,
        vp.height * 0.6,
        vp.height * 0.26,
    );
    let line = c.scene.line.unwrap_or(0) as usize;
    let (from, to) = word_byte_range(c.tl, line, c.word);
    // Two short dips while the gas catches; one word only, so no flash.
    let on = if c.opts.reduced_motion {
        smoothstep(c.word_t / 200.0)
    } else {
        match c.word_t {
            t if t < 45.0 => 0.7,
            t if t < 85.0 => 0.3,
            t if t < 130.0 => 0.9,
            t if t < 155.0 => 0.5,
            _ => 1.0,
        }
    };
    let hum = 1.0 + 0.25 * c.opts.audio.onset;
    // The frame of the sign.
    let (w, h) = (
        rows.rows
            .iter()
            .map(|(a, b)| width_em(&rows.line[*a..*b], Face::Neon) * rows.size)
            .fold(0.0, f32::max)
            + rows.size * 1.1,
        rows.rows.len() as f32 * rows.size * LINE_HEIGHT_EM + rows.size * 0.7,
    );
    let tube = (rows.size * 0.035).max(2.0);
    for (k, a) in [(7.0, 0.05), (4.0, 0.09), (2.2, 0.16), (1.0, 0.8)] {
        let col = c.accent(a * hum);
        c.outline(w, h, tube * k, col);
    }
    for i in 0..rows.rows.len() {
        let parts = rows.split(i, from, to);
        let item = |colors: [Rgba; 3], dx: f32, dy: f32, layer: u8| TextItem {
            spans: std::array::from_fn(|k| Span {
                text: parts[k],
                color: colors[k],
            }),
            x: dx,
            y: rows.y(i) + dy,
            size_px: rows.size,
            scale: 1.0,
            rotation: 0.0,
            layer,
            marked: None,
            pivot: false,
            face: Face::Neon,
        };
        let lit = !parts[0].is_empty() || !parts[1].is_empty();
        if lit {
            // Halo: faint copies in rings around the letters.
            const STEPS: usize = 8;
            for (radius, a) in [(0.035, 0.11), (0.08, 0.055)] {
                for k in 0..STEPS {
                    let (sin, cos) = (k as f32 / STEPS as f32 * std::f32::consts::TAU).sin_cos();
                    let r = radius * rows.size;
                    let glow = [
                        c.accent(a * 0.7 * hum),
                        c.accent(a * 1.6 * on * hum),
                        c.accent(0.0),
                    ];
                    let t = item(glow, cos * r, sin * r, 1);
                    c.text(t);
                }
            }
        }
        let off = c.accent(0.2);
        let core = [
            c.fg(0.85).lerp(c.accent(0.85), 0.35),
            off.lerp(c.fg(1.0), on),
            off,
        ];
        let t = item(core, 0.0, 0.0, 2);
        c.text(t);
    }
}

/// Film credits: every line of the song on one roll that moves steadily, with
/// the line being sung in the middle.
fn credits(c: &mut Ctx) {
    let vp = c.vp;
    let big = if c.opts.party { 1.5 } else { 1.0 };
    let lead = vp.height * 0.115 * big;
    let lines = &c.tl.lines;
    let current = c.scene.line.unwrap_or(0) as usize;
    let start = lines[current].start_ms;
    let next = lines
        .get(current + 1)
        .map_or(lines[current].end_ms, |l| l.start_ms);
    let p = if c.opts.reduced_motion {
        0.5
    } else {
        clamp01((c.pos.saturating_sub(start)) as f32 / next.saturating_sub(start).max(1) as f32)
    };
    let (from, to) = word_byte_range(c.tl, current, c.word);
    let near = lines.iter().enumerate().take(current + 6);
    for (i, line) in near.skip(current.saturating_sub(4)) {
        let y = (current as f32 - i as f32 + p - 0.5) * lead;
        let edge = 1.0 - (y.abs() / (vp.height * 0.48)).powi(2);
        if edge <= 0.0 {
            continue;
        }
        let text = line.text.as_str();
        let size = fit_face(text, Face::Serif, vp.width * 0.8, vp.height * 0.07 * big);
        let dim = c.fg(0.38 * edge);
        let spans = if i == current {
            [
                Span {
                    text: &text[..from],
                    color: c.fg(1.0),
                },
                Span {
                    text: &text[from..to],
                    color: c.accent(1.0),
                },
                Span {
                    text: &text[to..],
                    color: c.fg(0.6),
                },
            ]
        } else {
            [text, "", ""].map(|text| Span { text, color: dim })
        };
        c.text(TextItem {
            spans,
            x: 0.0,
            y,
            size_px: size,
            scale: 1.0,
            rotation: 0.0,
            layer: 2,
            marked: None,
            pivot: false,
            face: Face::Serif,
        });
    }
}

/// Handwriting on ruled paper (or a blackboard), letter by letter.
fn handwritten(c: &mut Ctx) {
    let vp = c.vp;
    let rows = Rows::new(
        c,
        Face::Hand,
        vp.width * 0.76,
        vp.height * 0.66,
        vp.height * 0.3,
    );
    let lead = rows.size * LINE_HEIGHT_EM;
    // Notebook rules under every row of the page, on light paper only.
    if c.pal.background.luminance() > 0.5 {
        let thick = (vp.height * 0.002).max(1.0);
        let base = rows.y(0) - rows.size * 0.36;
        let above = ((vp.height / 2.0 - base) / lead).floor() as i32;
        for k in -above..=((vp.height / 2.0 + base) / lead) as i32 {
            let col = c.fg(0.16);
            c.rect(RectItem {
                x: 0.0,
                y: base - k as f32 * lead,
                w: vp.width,
                h: thick,
                color: col,
            });
        }
        let col = c.accent(0.4);
        c.rect(RectItem {
            x: -vp.width * 0.42,
            y: 0.0,
            w: thick * 1.5,
            h: vp.height,
            color: col,
        });
    }
    let (from, to, ink) = writing(c, 0.8);
    for i in 0..rows.rows.len() {
        let parts = rows.split(i, from, to);
        let colors = [c.fg(1.0), c.fg(ink), c.fg(0.0)];
        c.text(TextItem {
            spans: std::array::from_fn(|k| Span {
                text: parts[k],
                color: colors[k],
            }),
            x: 0.0,
            y: rows.y(i),
            size_px: rows.size,
            scale: 1.0,
            rotation: 0.0,
            layer: 2,
            marked: None,
            pivot: false,
            face: Face::Hand,
        });
    }
    // A stroke under the last row once everything is written.
    let words = &c.tl.lines[c.scene.line.unwrap_or(0) as usize].words;
    let last = &words[c.scene.end_word as usize - 1];
    let done = c.pos as f32 - (last.start_ms + (last.end_ms - last.start_ms) * 4 / 5) as f32;
    let i = rows.rows.len() - 1;
    let (a, b) = rows.rows[i];
    let full = width_em(&rows.line[a..b], Face::Hand) * rows.size;
    let w = full * ease_out_cubic(done / 350.0);
    let col = c.accent(0.9);
    c.rect(RectItem {
        x: (w - full) / 2.0,
        y: rows.y(i) - rows.size * 0.52,
        w,
        h: (rows.size * 0.045).max(2.0),
        color: col,
    });
}

fn ambient<'a>(c: &mut Ctx<'a>) {
    tunnel_rings(c, 0.35, 6_000.0);
    let since = c.pos.saturating_sub(c.scene.start_ms) as f32;
    let left = c.scene.end_ms.saturating_sub(c.pos) as f32;
    c.cover(
        0.04,
        0.46,
        smoothstep(since / 600.0) * smoothstep(left / 450.0),
    );
    let vp = c.vp;
    let title: &'a str = &c.tl.title;
    let size = fit_size(title, vp.width * 0.4, vp.height * 0.05);
    let item = TextItem::single(title, c.fg(0.6), 0.0, -vp.height * 0.42, size);
    c.text(item);
}

fn ease_out_bounce(t: f32) -> f32 {
    let t = clamp01(t);
    let (n, d) = (7.5625, 2.75);
    if t < 1.0 / d {
        n * t * t
    } else if t < 2.0 / d {
        let t = t - 1.5 / d;
        n * t * t + 0.75
    } else if t < 2.5 / d {
        let t = t - 2.25 / d;
        n * t * t + 0.9375
    } else {
        let t = t - 2.625 / d;
        n * t * t + 0.984_375
    }
}

/// Word travels along the route from its onset, evaluated from absolute time
/// (seek/pause safe). Travel time adapts to the word so text never lags.
fn cross_travel(c: &mut Ctx) {
    let r = c.route;
    let w = c.active();
    let size = fit_size(w, c.vp.width * 0.8, r.max_size);
    let word = &c.tl.lines[c.scene.line.unwrap_or(0) as usize].words[c.word];
    let word_ms = (word.end_ms - word.start_ms) as f32;
    let travel = (word_ms * 0.7).clamp(120.0, 700.0);
    let color = c.alternating(1.0);
    if c.opts.reduced_motion {
        // Low motion: slow fade in place, no travel.
        let mut item = TextItem::single(
            w,
            color.with_alpha(smoothstep(c.word_t / 400.0).max(0.15)),
            r.to.0,
            r.to.1,
            size,
        );
        item.scale = 1.0;
        c.text(item);
        return;
    }
    let u = c.word_t / travel;
    let e = match c.scene.effect {
        Effect::CrossScreenDrop => clamp01(u).powi(2),
        Effect::CrossScreenRise => ease_out_cubic(u),
        Effect::CrossScreenBounce => ease_out_bounce(u / 1.4),
        _ => smoothstep(u),
    };
    let x = lerp(r.from.0, r.to.0, e);
    let y = lerp(r.from.1, r.to.1, e);
    let mut item = TextItem::single(w, color, x, y, size);
    // Slight squash on landing for drops/bounces.
    if matches!(
        c.scene.effect,
        Effect::CrossScreenDrop | Effect::CrossScreenBounce
    ) && u >= 1.0
    {
        item.scale = 1.0 + 0.08 * c.scene.intensity * (-(c.word_t - travel) / 120.0).exp();
    }
    c.text(item);
}

/// Large word centred on the seam so its glyphs straddle both displays.
fn seam_span(c: &mut Ctx) {
    let r = c.route;
    let w = c.active();
    let size = fit_size(
        w,
        c.vp.width * 0.9,
        (r.max_size * 1.8).min(c.vp.height * 0.6),
    );
    let mut item = TextItem::single(w, c.fg(1.0), r.seam.0, r.seam.1, size);
    item.scale = c.punch(0.5);
    c.text(item);
    let thick = (c.vp.height * 0.006).max(2.0);
    let col = c.accent(0.8);
    c.rect(RectItem {
        x: r.seam.0,
        y: r.seam.1,
        w: c.vp.width,
        h: thick,
        color: col,
    });
}

/// Idle frame when no timeline is available yet (or nothing is playing).
pub fn idle_frame<'a>(title: Option<&'a str>, subtitle: &'a str, vp: Viewport) -> Frame<'a> {
    let bg = INK;
    let fg = Rgba {
        r: 0.95,
        g: 0.95,
        b: 0.92,
        a: 1.0,
    };
    let mut texts = Vec::new();
    if let Some(t) = title {
        texts.push(TextItem::single(
            t,
            fg,
            0.0,
            vp.height * 0.04,
            fit_size(t, vp.width * 0.8, vp.height * 0.14),
        ));
    }
    texts.push(TextItem::single(
        subtitle,
        fg.with_alpha(0.55),
        0.0,
        -vp.height * 0.12,
        vp.height * 0.035,
    ));
    Frame {
        background: bg,
        shapes: Vec::new(),
        rects: Vec::new(),
        texts,
        front: Vec::new(),
        cover: None,
        scene: None,
        effect: None,
        line: None,
        word: None,
        paper: 0.0,
    }
}

/// Compose a frame for the timeline at `lyric_pos_ms` (already offset-adjusted).
pub fn compose<'a>(
    tl: &'a Timeline,
    lyric_pos_ms: u64,
    vp: Viewport,
    opts: ComposeOptions,
) -> Frame<'a> {
    let mut frame = dissolve(tl, lyric_pos_ms, opts, |pos| {
        compose_inner(tl, pos, vp, opts, None, Vec::new())
    });
    frame.letter(opts.lettering);
    bookends(tl, lyric_pos_ms, frame)
}

/// Fade in from dark at the start of a track and out to dark at its end, so
/// that one song leads into the next. No fade-out for an unknown length.
fn bookends<'a>(tl: &Timeline, lyric_pos_ms: u64, mut frame: Frame<'a>) -> Frame<'a> {
    let closing = tl.scenes.last().is_some_and(|s| s.effect == Effect::Outro);
    let left = if closing {
        tl.duration_ms.saturating_sub(lyric_pos_ms) as f32 / FADE_OUT_MS
    } else {
        1.0
    };
    let k = smoothstep((lyric_pos_ms as f32 / FADE_IN_MS).min(left));
    if k < 1.0 {
        frame.dim(k);
    }
    frame
}

/// The time, for a song that has been paused for a while, with the cover and
/// what is paused.
pub fn clock_frame<'a>(
    time: &'a str,
    title: &'a str,
    artists: &'a str,
    cover: Option<CoverArt>,
    vp: Viewport,
) -> Frame<'a> {
    let mut f = idle_frame(None, "", vp);
    f.texts.clear();
    let fg = Rgba::from_rgb(Rgb::hex(0xF2F2EC), 1.0);
    let h = vp.height;
    let (mid, tall) = match cover {
        Some(art) => {
            let side = (h * 0.42).min(vp.width * 0.7);
            let aspect = art.aspect.clamp(0.2, 5.0);
            f.cover = Some(RectItem {
                x: 0.0,
                y: h * 0.21,
                w: side * aspect.min(1.0),
                h: side / aspect.max(1.0),
                color: Rgba { a: art.alpha, ..fg },
            });
            (-0.14, 0.22)
        }
        None => (0.08, 0.36),
    };
    let size = fit_size(time, vp.width * 0.8, h * tall);
    f.texts.push(TextItem::single(time, fg, 0.0, h * mid, size));
    let below = h * mid - size * 0.5;
    for (text, a, y, max) in [(title, 0.8, 0.045, 0.045), (artists, 0.5, 0.1, 0.032)] {
        let size = fit_size(text, vp.width * 0.8, h * max);
        f.texts.push(TextItem::single(
            text,
            fg.with_alpha(a),
            0.0,
            below - h * y,
            size,
        ));
    }
    f
}

/// Screen for tapping along: the line with the next word marked, the line
/// after it, and the keys.
pub fn tap_frame<'a>(
    lines: &'a [crate::lyrics::TimedLine],
    line: usize,
    word: usize,
    vp: Viewport,
) -> Frame<'a> {
    let mut f = idle_frame(None, "", vp);
    f.texts.clear();
    let fg = Rgba::from_rgb(Rgb::hex(0xF2F2EC), 1.0);
    let accent = Rgba::from_rgb(Rgb::hex(0xFAC252), 1.0);
    let mut put = |text: &'a str, color, y: f32, max: f32| {
        let size = fit_size(text, vp.width * 0.88, vp.height * max);
        f.texts
            .push(TextItem::single(text, color, 0.0, vp.height * y, size));
    };
    let mut spans = None;
    match lines.get(line) {
        Some(l) => {
            let words = &l.words;
            let at = |i: usize| {
                let text: usize = words[..i].iter().map(|w| w.text.len()).sum();
                text + words[..=i].iter().skip(1).filter(|w| !w.glued).count()
            };
            let w = word.min(words.len() - 1);
            let (a, b) = (at(w), at(w) + words[w].text.len());
            put(&l.text, fg, 0.12, 0.11);
            if let Some(next) = lines.get(line + 1) {
                put(&next.text, fg.with_alpha(0.4), -0.06, 0.055);
            }
            spans = Some(
                [
                    (&l.text[..a], fg.with_alpha(0.5)),
                    (&l.text[a..b], accent),
                    (&l.text[b..], fg),
                ]
                .map(|(text, color)| Span { text, color }),
            );
        }
        None => put("All lines done. Press W to save.", fg, 0.08, 0.07),
    }
    put(
        "Space: tap when the marked word is sung  ·  Backspace: line again",
        fg.with_alpha(0.7),
        -0.3,
        0.03,
    );
    put(
        "W: save and leave  ·  Delete: forget all taps  ·  Esc: leave without saving",
        fg.with_alpha(0.7),
        -0.35,
        0.03,
    );
    if let Some(spans) = spans {
        f.texts[0].spans = spans;
    }
    f
}

/// Whether scene `i` starts by going onto or off an effect with its own surface.
fn is_set_edge(tl: &Timeline, i: usize) -> bool {
    if i == 0 || i >= tl.scenes.len() {
        return false;
    }
    let (a, b) = (tl.scenes[i - 1].effect, tl.scenes[i].effect);
    a != b && (a.is_set_piece() || b.is_set_piece())
}

/// Dissolve between a set piece (such as a printed page) and the scene next to it: the old print
/// fades out while the background, the paper and the new print fade in. Starts
/// a little early so the first new word is readable when it is sung. `at`
/// composes a single scene; the one that is not playing is held still.
fn dissolve<'a>(
    tl: &'a Timeline,
    lyric_pos_ms: u64,
    opts: ComposeOptions,
    at: impl Fn(u64) -> Frame<'a>,
) -> Frame<'a> {
    let pos = lyric_pos_ms.min(tl.duration_ms.saturating_sub(1));
    let live = at(pos);
    let Some(si) = live.scene else {
        return live;
    };
    let total = if opts.reduced_motion { 900 } else { 450 };
    let lead = total / 3;
    let edge = |i: usize| is_set_edge(tl, i).then(|| tl.scenes[i].start_ms);
    let (start, mut old, mut new, playing_new) = match (edge(si), edge(si + 1)) {
        (Some(s), _) if pos < s + total - lead => (s, at(s - 1), live, true),
        (_, Some(s)) if pos + lead >= s => (s, live, at(s), false),
        _ => return live,
    };
    let p = (pos + lead - start.min(pos + lead)) as f32 / total as f32;
    old.fade(1.0 - smoothstep(p / 0.55));
    new.fade(smoothstep((p - 0.2) / 0.5));
    let t = smoothstep(p);
    let (background, paper) = (
        old.background.lerp(new.background, t),
        lerp(old.paper, new.paper, t),
    );
    // Old before new on both sides of the edge, so that items keep their slot
    // (and text layout) in the renderer when the new scene starts.
    let mut texts = old.texts;
    texts.append(&mut new.texts);
    texts.truncate(MAX_TEXTS);
    let mut rects = old.rects;
    rects.append(&mut new.rects);
    rects.truncate(MAX_RECTS);
    let (mut shapes, mut front) = (old.shapes, old.front);
    shapes.append(&mut new.shapes);
    front.append(&mut new.front);
    // One cover at a time: the old one leaves before the new one comes.
    let cover = match (old.cover, new.cover) {
        (Some(a), Some(b)) => Some(if a.color.a > b.color.a { a } else { b }),
        (a, b) => a.or(b),
    };
    let (scene, effect, line, word) = if playing_new {
        (new.scene, new.effect, new.line, new.word)
    } else {
        (old.scene, old.effect, old.line, old.word)
    };
    Frame {
        background,
        shapes,
        rects,
        texts,
        front,
        cover,
        scene,
        effect,
        line,
        word,
        paper,
    }
}

/// In-screen variant of a cross-screen route for a single viewport.
fn in_screen_route(effect: Effect, vp: Viewport) -> Route {
    let (w, h) = (vp.width, vp.height);
    let from = match effect {
        Effect::CrossScreenRise => (0.0, -h * 0.75),
        Effect::CrossScreenSlide => (-w * 0.75, 0.0),
        _ => (0.0, h * 0.75),
    };
    Route {
        from,
        to: (0.0, 0.0),
        seam: (0.0, 0.0),
        max_size: h * 0.4,
        source: 0,
        target: 0,
    }
}

fn route_kind(effect: Effect, variant: u32) -> RouteKind {
    match effect {
        Effect::CrossScreenRise => RouteKind::Up,
        Effect::CrossScreenSlide => RouteKind::Sideways,
        Effect::SeamSpan if variant % 2 == 1 => RouteKind::Sideways,
        _ => RouteKind::Down,
    }
}

/// Compose one logical scene across all displays of a shared canvas.
/// Output coordinates are WORLD coordinates (canvas centre origin, +y up);
/// each display's camera sits at `topology.world_center(i)` and clips to its
/// own rectangle, so a word crossing a seam is split, never duplicated.
pub fn compose_canvas<'a>(
    tl: &'a Timeline,
    lyric_pos_ms: u64,
    topo: &DisplayTopology,
    opts: ComposeOptions,
) -> Frame<'a> {
    let mut frame = dissolve(tl, lyric_pos_ms, opts, |pos| {
        canvas_scene(tl, pos, topo, opts)
    });
    frame.letter(opts.lettering);
    bookends(tl, lyric_pos_ms, frame)
}

fn canvas_scene<'a>(
    tl: &'a Timeline,
    lyric_pos_ms: u64,
    topo: &DisplayTopology,
    opts: ComposeOptions,
) -> Frame<'a> {
    let n = topo.displays().len();
    let pos = lyric_pos_ms.min(tl.duration_ms.saturating_sub(1));
    let scene = tl.scene_at(pos).map(|i| tl.scenes[i]);
    let mut route = None;
    let mut home = topo.primary();
    if let Some(s) = scene {
        if s.effect.is_cross_screen() {
            let kind = route_kind(s.effect, s.variant);
            route = topo.route(kind, s.variant).or_else(|| {
                // SeamSpan may use either orientation: try the other one.
                let other = if kind == RouteKind::Sideways {
                    RouteKind::Down
                } else {
                    RouteKind::Sideways
                };
                (s.effect == Effect::SeamSpan)
                    .then(|| topo.route(other, s.variant))
                    .flatten()
            });
        }
        home = match (route, s.line) {
            (Some(r), _) => r.target,
            // Alternate lyric lines between displays.
            (None, Some(l)) if n > 1 => (l as usize + s.variant as usize) % n,
            _ => home,
        };
    }
    let b = topo.displays()[home].bounds;
    let (cx, cy) = topo.world_center(home);
    let others = match scene {
        Some(s) if s.effect == Effect::MatchCut || s.effect.fills_canvas() => (0..n)
            .filter(|i| *i != home)
            .map(|i| {
                let ((x, y), d) = (topo.world_center(i), topo.displays()[i].bounds);
                Panel {
                    x: x - cx,
                    y: y - cy,
                    vp: Viewport {
                        width: d.w,
                        height: d.h,
                    },
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut frame = compose_inner(
        tl,
        lyric_pos_ms,
        Viewport {
            width: b.w,
            height: b.h,
        },
        opts,
        route,
        others,
    );
    for t in &mut frame.texts {
        t.x += cx;
        t.y += cy;
    }
    for r in frame.rects.iter_mut().chain(&mut frame.cover) {
        r.x += cx;
        r.y += cy;
    }
    for s in frame.shapes.iter_mut().chain(&mut frame.front) {
        s.shift(cx, cy);
    }
    // Other displays show the current line as faint context.
    // (match cut and scenes that fill the canvas paint them too).
    if let (Some(s), Some(l)) = (scene, frame.line)
        && s.effect != Effect::MatchCut
        && !s.effect.fills_canvas()
    {
        let text: &'a str = &tl.lines[l].text;
        let pal = shifted(s.palette, opts.palette_shift);
        for i in (0..n).filter(|i| *i != home && route.is_none_or(|r| r.source != *i)) {
            let d = topo.displays()[i].bounds;
            let (x, y) = topo.world_center(i);
            let mut item = TextItem::single(
                text,
                Rgba::from_rgb(pal.foreground, 0.22),
                x,
                y,
                fit_size(text, d.w * 0.8, d.h * 0.09),
            );
            item.layer = 0;
            if frame.texts.len() < MAX_TEXTS {
                frame.texts.insert(0, item);
            }
        }
    }
    frame
}

fn compose_inner<'a>(
    tl: &'a Timeline,
    lyric_pos_ms: u64,
    vp: Viewport,
    opts: ComposeOptions,
    route: Option<Route>,
    others: Vec<Panel>,
) -> Frame<'a> {
    let pos = lyric_pos_ms.min(tl.duration_ms.saturating_sub(1));
    let Some(si) = tl.scene_at(pos) else {
        return idle_frame(Some(&tl.title), "", vp);
    };
    let scene = &tl.scenes[si];
    // Paper stays paper: swapping ink, paper and marker is unreadable.
    let palette = |s: &Scene| match s.effect {
        e if e.is_set_piece() => s.palette,
        _ => shifted(s.palette, opts.palette_shift),
    };
    let pal = palette(scene);

    // Background crossfade from the previous scene (slower in reduced motion).
    // A preceding gradient/invert scene ends on its foreground colour.
    let prev_bg = si
        .checked_sub(1)
        .map(|p| {
            let prev = palette(&tl.scenes[p]);
            if tl.scenes[p].effect == Effect::GradientInvert && !opts.reduced_motion {
                prev.foreground
            } else {
                prev.background
            }
        })
        .unwrap_or(pal.background);
    let fade_ms = if opts.reduced_motion {
        900.0
    } else {
        (scene.transition_ms as f32).max(250.0)
    };
    let since = (pos - scene.start_ms) as f32;
    // `dissolve` does the whole transition on and off paper.
    let fade = if is_set_edge(tl, si) {
        1.0
    } else {
        smoothstep(since / fade_ms)
    };
    let background = Rgba::from_rgb(prev_bg, 1.0).lerp(Rgba::from_rgb(pal.background, 1.0), fade);

    let (word, word_t, linger) = match scene.line {
        Some(l) => {
            let line = &tl.lines[l as usize];
            let w = tl
                .word_at(l as usize, pos)
                .unwrap_or(scene.first_word as usize)
                .clamp(scene.first_word as usize, scene.end_word as usize - 1);
            let wt = pos.saturating_sub(line.words[w].start_ms) as f32;
            let linger = 1.0 - smoothstep(pos.saturating_sub(line.end_ms) as f32 / 500.0) * 0.85;
            (w, wt, linger)
        }
        None => (0, 0.0, 1.0),
    };
    // Beat pulse: the background leans toward the accent on audio onsets
    // (local playback) or on each sung word (no audio, e.g. Spotify). Small
    // amplitude, far from a flash, and off in reduced motion.
    // Karaoke and match cut keep a steady page to read.
    let steady = scene.effect == Effect::Karaoke || scene.effect.is_set_piece();
    let background = if opts.reduced_motion || scene.line.is_none() || steady {
        background
    } else {
        let word_pulse = (-word_t / 160.0).exp();
        let beat = opts.audio.onset.max(word_pulse).clamp(0.0, 1.0);
        background.lerp(
            Rgba::from_rgb(pal.accent, 1.0),
            0.07 * beat * scene.intensity,
        )
    };
    let mut c = Ctx {
        tl,
        scene,
        pos,
        vp,
        opts,
        pal,
        word,
        word_t,
        scene_p: since / (scene.end_ms - scene.start_ms) as f32,
        linger,
        route: route.unwrap_or_else(|| in_screen_route(scene.effect, vp)),
        others,
        out: Frame {
            background,
            shapes: Vec::new(),
            rects: Vec::new(),
            texts: Vec::new(),
            front: Vec::new(),
            cover: None,
            scene: Some(si),
            effect: Some(scene.effect),
            line: scene.line.map(|l| l as usize),
            word: scene.line.map(|_| word),
            paper: f32::from(u8::from(scene.effect.is_on_paper())),
        },
    };
    match scene.effect {
        Effect::PunchZoom => punch_zoom(&mut c),
        Effect::WordFocus => word_focus(&mut c),
        Effect::EditorialHighlight => editorial(&mut c),
        Effect::LetterFocus => letter_focus(&mut c),
        Effect::RepetitionWall => repetition_wall(&mut c),
        Effect::GeometryTunnel => geometry_tunnel(&mut c),
        Effect::MotionTrails => motion_trails(&mut c),
        Effect::GradientInvert => gradient_invert(&mut c),
        Effect::Title => title_card(&mut c),
        Effect::Ambient => ambient(&mut c),
        Effect::CrossScreenDrop
        | Effect::CrossScreenRise
        | Effect::CrossScreenSlide
        | Effect::CrossScreenBounce => cross_travel(&mut c),
        Effect::SeamSpan => seam_span(&mut c),
        Effect::Karaoke => karaoke(&mut c),
        Effect::MatchCut => match_cut(&mut c),
        Effect::Typewriter => typewriter(&mut c),
        Effect::Neon => neon(&mut c),
        Effect::Credits => credits(&mut c),
        Effect::Handwritten => handwritten(&mut c),
        Effect::Picture => scenes::picture(&mut c),
        Effect::WordTunnel => scenes::word_tunnel(&mut c),
        Effect::City => scenes::city(&mut c),
        Effect::Comic => scenes::comic(&mut c),
        Effect::CutOut => scenes::cut_out(&mut c),
        Effect::Board => scenes::board(&mut c),
        Effect::Arcade => scenes::arcade(&mut c),
        Effect::Outro => outro(&mut c),
    }
    second_line(&mut c);
    c.out.texts.sort_by_key(|t| t.layer);
    c.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{TimedLyrics, parse_lrc};
    use crate::model::{Track, TrackKey};
    use crate::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};

    const VPS: [Viewport; 3] = [
        Viewport {
            width: 1920.0,
            height: 1200.0,
        },
        Viewport {
            width: 2560.0,
            height: 1080.0,
        },
        Viewport {
            width: 3840.0,
            height: 2160.0,
        },
    ];

    fn timeline() -> Timeline {
        let src = "[00:01.00]City lights begin to glow\n[00:04.00]We move where the night winds blow\n[00:07.00]Find a rhythm of our own\n[00:09.00]Glow!\n[00:10.00]City lights begin to glow\n[00:14.00]\n[00:18.00]Ünïcødé 夜の街 ✨ fades\n";
        let (lyrics, _) = parse_lrc(src, Some(24_000)).unwrap();
        plan_lyrics(&lyrics)
    }

    fn plan_lyrics(lyrics: &TimedLyrics) -> Timeline {
        let track = Track {
            key: TrackKey::new("demo", "c"),
            title: "City Lights".into(),
            artists: vec!["Demo".into()],
            album: None,
            duration_ms: Some(24_000),
            art: None,
            link: None,
        };
        ProceduralPlanner
            .plan(&track, Some(lyrics), &PlannerConfig::default())
            .unwrap()
    }

    /// Force every scene to a given effect so each primitive is exercised.
    fn with_effect(mut tl: Timeline, e: Effect) -> Timeline {
        for s in tl.scenes.iter_mut().filter(|s| s.line.is_some()) {
            s.effect = e;
        }
        tl
    }

    #[test]
    fn planned_second_line_draws_at_bottom_in_both_modes() {
        let (mut lyrics, _) = parse_lrc("[00:03]primary\n[00:06]next", Some(24_000)).unwrap();
        let (second, _) = parse_lrc("[00:03.10]second line", Some(24_000)).unwrap();
        lyrics.add_second(&second);
        let tl = with_effect(plan_lyrics(&lyrics), Effect::Karaoke);
        let tl: Timeline = serde_json::from_slice(&serde_json::to_vec(&tl).unwrap()).unwrap();
        let opts = ComposeOptions::default();
        let at = 4_000;
        let caption = |f: &Frame<'_>| {
            f.texts
                .iter()
                .find(|t| t.spans[0].text == "second line" && t.spans[0].color.a > 0.5)
                .map(|t| (t.x, t.y, t.size_px))
        };
        let f = compose(&tl, at, VPS[0], opts);
        let (x, y, size) = caption(&f).unwrap();
        assert_eq!(x, 0.0);
        let strip = f.rects.last().unwrap();
        assert_eq!(strip.w, VPS[0].width);
        assert!((strip.y - strip.h * 0.5 + VPS[0].height * 0.5).abs() < 0.01);
        assert!(y - size * 0.5 > strip.y - strip.h * 0.5);
        assert!(y + size * 0.5 < strip.y + strip.h * 0.5);
        assert!(caption(&compose(&tl, 6_500, VPS[0], opts)).is_none());

        let topo = DisplayTopology::stacked_example();
        let f = compose_canvas(&tl, at, &topo, opts);
        let scene = tl.scenes[f.scene.unwrap()];
        let home = (scene.line.unwrap() as usize + scene.variant as usize) % topo.displays().len();
        let (cx, cy) = topo.world_center(home);
        let h = topo.displays()[home].bounds.h;
        let (x, y, _) = caption(&f).unwrap();
        assert_eq!(x, cx);
        assert!(y > cy - h * 0.5 && y < cy - h * 0.35);
    }

    #[test]
    fn every_effect_is_bounded_finite_and_deterministic() {
        let base = timeline();
        for e in Effect::LYRIC_EFFECTS {
            let tl = with_effect(base.clone(), e);
            for vp in VPS {
                for reduced in [false, true] {
                    let opts = ComposeOptions {
                        reduced_motion: reduced,
                        ..Default::default()
                    };
                    for pos in (0..24_000).step_by(37) {
                        let f = compose(&tl, pos, vp, opts);
                        assert_eq!(f, compose(&tl, pos, vp, opts), "deterministic {e:?}");
                        assert!(f.texts.len() <= MAX_TEXTS && f.rects.len() <= MAX_RECTS);
                        for t in &f.texts {
                            assert!(
                                t.x.is_finite()
                                    && t.y.is_finite()
                                    && t.size_px > 0.0
                                    && t.scale > 0.0,
                                "{e:?} {t:?}"
                            );
                            // Legibility: never shrinks below 8 px, never wildly above viewport.
                            assert!(t.size_px <= vp.height, "{e:?} {t:?}");
                        }
                        if reduced {
                            assert!(
                                f.texts.iter().all(|t| t.scale <= 1.03),
                                "{e:?} reduced motion scale"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn active_word_follows_position_and_seeking_is_stateless() {
        let tl = with_effect(timeline(), Effect::PunchZoom);
        let vp = VPS[0];
        let at = |p| compose(&tl, p, vp, ComposeOptions::default());
        let f = at(1000);
        assert_eq!(f.texts[0].spans[0].text, "City");
        let last_word_start = tl.lines[0].words.last().unwrap().start_ms;
        assert_eq!(at(last_word_start).texts[0].spans[0].text, "glow");
        // Seeking backwards yields the same frame as arriving there linearly.
        let forward = at(2500);
        let _ = at(20_000);
        assert_eq!(at(2500), forward);
    }

    #[test]
    fn editorial_spans_partition_the_chunk() {
        let tl = with_effect(timeline(), Effect::EditorialHighlight);
        for pos in (1000..9000).step_by(50) {
            let f = compose(&tl, pos, VPS[1], ComposeOptions::default());
            let main = f
                .texts
                .iter()
                .find(|t| !t.spans[1].text.is_empty())
                .expect("editorial line");
            let joined: String = main.spans.iter().map(|s| s.text).collect();
            let line = &tl.lines[f.line.unwrap()];
            assert!(line.text.contains(&joined));
            assert_eq!(main.spans[1].text, line.words[f.word.unwrap()].text);
        }
    }

    #[test]
    fn karaoke_highlights_sung_word_and_previews_next_line() {
        let tl = with_effect(timeline(), Effect::Karaoke);
        let f = compose(&tl, 2500, VPS[1], ComposeOptions::default());
        let main = &f
            .texts
            .iter()
            .find(|t| !t.spans[1].text.is_empty())
            .unwrap();
        let line = &tl.lines[f.line.unwrap()];
        assert_eq!(main.spans[1].text, line.words[f.word.unwrap()].text);
        let joined: String = main.spans.iter().map(|s| s.text).collect();
        assert_eq!(joined, line.text);
        // The next line is shown below, smaller.
        let next = &tl.lines[f.line.unwrap() + 1].text;
        let preview = f.texts.iter().find(|t| t.spans[0].text == next).unwrap();
        assert!(preview.y < main.y && preview.size_px < main.size_px);
        assert_eq!(f.rects.len(), 1, "progress rule");
    }

    #[test]
    fn match_cut_puts_every_word_in_the_centre_of_a_new_layout() {
        let tl = with_effect(timeline(), Effect::MatchCut);
        let at = |p| compose(&tl, p, VPS[0], ComposeOptions::default());
        let mut cuts = Vec::new();
        for line in &tl.lines {
            for w in &line.words {
                let f = at(w.start_ms);
                let top = f.texts.last().unwrap();
                assert_eq!((top.spans[0].text, top.x, top.y), (&*w.text, 0.0, 0.0));
                assert!(top.marked.is_some());
                // The paragraph below it has the same word on the same spot.
                let body = f.texts.iter().find(|t| t.pivot).unwrap();
                assert_eq!((body.spans[1].text, body.x, body.y), (&*w.text, 0.0, 0.0));
                assert_eq!((body.size_px, body.rotation), (top.size_px, top.rotation));
                let lines = body.spans.map(|s| s.text).concat().lines().count();
                assert!((3..=4).contains(&lines), "{lines} lines");
                cuts.push(
                    f.texts
                        .iter()
                        .map(|t| (t.spans[0].text, t.x))
                        .collect::<Vec<_>>(),
                );
            }
        }
        assert!(cuts.windows(2).all(|w| w[0] != w[1]), "each word cuts");
        let start = tl.lines[0].words[2].start_ms; // after the dissolve
        assert_eq!(at(start).texts, at(start + 10).texts, "no motion in a cut");
    }

    #[test]
    fn match_cut_prints_on_every_display() {
        let tl = with_effect(timeline(), Effect::MatchCut);
        let topo = DisplayTopology::stacked_example();
        for l in &tl.lines {
            let f = compose_canvas(&tl, l.start_ms, &topo, ComposeOptions::default());
            assert!(f.texts.len() < MAX_TEXTS, "nothing was dropped");
            for i in 0..topo.displays().len() {
                let hit = |t: &TextItem| topo.world_to_local(i, (t.x, t.y)).is_some();
                assert!(f.texts.iter().filter(|t| hit(t)).count() >= 10);
            }
        }
    }

    #[test]
    fn match_cut_handles_one_word_songs() {
        let (lyrics, _) = parse_lrc("[00:01.00]Oh\n", Some(5_000)).unwrap();
        let track = Track {
            key: TrackKey::new("demo", "o"),
            title: String::new(),
            artists: vec![],
            album: None,
            duration_ms: Some(5_000),
            art: None,
            link: None,
        };
        let tl = ProceduralPlanner
            .plan(&track, Some(&lyrics), &PlannerConfig::default())
            .unwrap();
        let tl = with_effect(tl, Effect::MatchCut);
        let f = compose(&tl, 1_500, VPS[0], ComposeOptions::default());
        assert_eq!(f.texts.last().unwrap().spans[0].text, "Oh");
    }

    #[test]
    fn background_pulses_on_words_except_in_reduced_motion() {
        let tl = with_effect(timeline(), Effect::EditorialHighlight);
        let onset = tl.lines[0].words[1].start_ms;
        let bg = |pos, reduced_motion| {
            let opts = ComposeOptions {
                reduced_motion,
                ..Default::default()
            };
            compose(&tl, pos, VPS[0], opts).background
        };
        assert_ne!(bg(onset, false), bg(onset + 400, false));
        // Reduced motion: no pulse once the scene's crossfade has finished.
        let settled = onset.max(tl.scenes[1].start_ms + 900);
        assert_eq!(bg(settled, true), bg(settled + 50, true));
    }

    #[test]
    fn letter_focus_is_grapheme_safe() {
        let tl = with_effect(timeline(), Effect::LetterFocus);
        let l = tl.lines.iter().position(|l| l.text.contains('✨')).unwrap();
        for pos in (tl.lines[l].start_ms..tl.lines[l].end_ms).step_by(10) {
            let f = compose(&tl, pos, VPS[0], ComposeOptions::default());
            let big = f.texts.iter().find(|t| t.layer == 1).unwrap();
            assert_eq!(big.spans[0].text.graphemes(true).count(), 1);
        }
    }

    #[test]
    fn background_transitions_are_smooth() {
        background_is_smooth(&timeline());
        // On and off paper, between the darkest and lightest backgrounds.
        let mut tl = timeline();
        for (i, s) in tl.scenes.iter_mut().enumerate() {
            let white = i % 2 == 1;
            s.palette.background = Rgb::hex(if white { 0xFFFFFF } else { 0 });
            if white && s.line.is_some() {
                s.effect = Effect::MatchCut;
            }
        }
        assert!(tl.scenes.iter().any(|s| s.effect == Effect::MatchCut));
        background_is_smooth(&tl);
    }

    #[test]
    fn paper_dissolves_in_both_directions() {
        // Paper on every other lyric line.
        let mut tl = timeline();
        for s in &mut tl.scenes {
            if let Some(l) = s.line {
                s.effect = [Effect::MatchCut, Effect::Karaoke][l as usize % 2];
            }
        }
        let topo = DisplayTopology::stacked_example();
        let opts = ComposeOptions::default();
        // Strongest text of each face: print and display.
        let ink = |f: &Frame, face: Face| {
            let of_face = f.texts.iter().filter(|t| t.face == face);
            of_face.fold(0.0_f32, |a, t| a.max(t.spans[0].color.a))
        };
        let edges: Vec<usize> = (0..tl.scenes.len())
            .filter(|i| is_set_edge(&tl, *i))
            .collect();
        assert!(edges.len() >= 3);
        for e in edges {
            let start = tl.scenes[e].start_ms;
            let onto = tl.scenes[e].effect == Effect::MatchCut;
            for canvas in [false, true] {
                let at = |p| match canvas {
                    true => compose_canvas(&tl, p, &topo, opts),
                    false => compose(&tl, p, VPS[0], opts),
                };
                let mut prev = at(start - 200);
                assert_eq!(prev.paper, f32::from(u8::from(!onto)));
                for p in (start - 184..start + 400).step_by(16) {
                    let f = at(p);
                    assert!((f.paper - prev.paper).abs() < 0.2, "paper pops at {p}");
                    assert!(f.texts.len() < MAX_TEXTS, "nothing was dropped");
                    prev = f;
                }
                assert_eq!(prev.paper, f32::from(u8::from(onto)));
                // Both scenes are on screen at the edge, and the new one is
                // readable soon after it.
                let f = at(start);
                assert!(ink(&f, Face::Serif) > 0.0 && ink(&f, Face::Display) > 0.0);
                if tl.scenes[e].line.is_some() {
                    assert!(
                        ink(
                            &at(start + 120),
                            if onto { Face::Serif } else { Face::Display }
                        ) > 0.7
                    );
                }
            }
        }
    }

    fn background_is_smooth(tl: &Timeline) {
        let mut prev: Option<Rgba> = None;
        // Sample at 60 fps: the background never jumps more than a fraction per frame.
        for pos in (0..24_000).step_by(16) {
            let f = compose(tl, pos, VPS[0], ComposeOptions::default());
            if let Some(p) = prev {
                let d = (p.r - f.background.r)
                    .abs()
                    .max((p.g - f.background.g).abs())
                    .max((p.b - f.background.b).abs());
                assert!(d < 0.2, "background jump {d} at {pos}");
            }
            prev = Some(f.background);
        }
    }

    #[test]
    fn fit_size_shrinks_long_text() {
        assert!(
            fit_size("a much longer line of words", 1000.0, 400.0) < fit_size("hi", 1000.0, 400.0)
        );
        assert_eq!(fit_size("", 1000.0, 50.0), 50.0);
    }

    #[test]
    fn palette_shift_changes_second_display() {
        let tl = with_effect(timeline(), Effect::PunchZoom);
        let a = compose(&tl, 2000, VPS[0], ComposeOptions::default());
        let b = compose(
            &tl,
            2000,
            VPS[0],
            ComposeOptions {
                palette_shift: 1,
                ..Default::default()
            },
        );
        assert_ne!(a.background, b.background);
        assert_eq!(
            a.texts[0].spans[0].text, b.texts[0].spans[0].text,
            "same word on both screens"
        );
    }

    // ---------------------------------------------------------------- shared canvas

    use crate::topology::{DisplaySpec, GlobalRect, Rotation};

    fn word_items<'a>(f: &'a Frame<'a>, word: &str) -> Vec<&'a TextItem<'a>> {
        f.texts
            .iter()
            .filter(|t| t.spans[0].text == word && t.spans[0].color.a > 0.5)
            .collect()
    }

    /// Estimated world-space vertical extent of a text item.
    fn v_extent(t: &TextItem) -> (f32, f32) {
        let h = t.size_px * t.scale * 0.5;
        (t.y - h, t.y + h)
    }

    fn drop_timeline(effect: Effect) -> (Timeline, u64, u64, String) {
        let tl = with_effect(timeline(), effect);
        let line = &tl.lines[0];
        let w = &line.words[0];
        (tl.clone(), w.start_ms, w.end_ms, w.text.clone())
    }

    #[test]
    fn stacked_drop_crosses_seam_as_one_word() {
        let topo = DisplayTopology::stacked_example();
        let (tl, start, end, word) = drop_timeline(Effect::CrossScreenDrop);
        let seam_y = topo.global_to_world(0.0, 1080.0).1;
        let (upper, lower) = (topo.world_center(0).1, topo.world_center(1).1);
        let mut saw_straddle = false;
        let mut prev_y: Option<f32> = None;
        let mut prev_size: Option<f32> = None;
        for pos in (start..end).step_by(16) {
            let f = compose_canvas(&tl, pos, &topo, ComposeOptions::default());
            let items = word_items(&f, &word);
            assert_eq!(
                items.len(),
                1,
                "exactly one instance of the word at {pos} (no duplicate per screen)"
            );
            let t = items[0];
            assert!(
                t.y <= upper + 1.0 && t.y >= lower - 1.0,
                "path stays between display centres"
            );
            if let Some(p) = prev_y {
                assert!(t.y <= p + 0.01, "monotonic fall");
            }
            if let Some(s) = prev_size {
                assert_eq!(s, t.size_px, "no abrupt scale change while crossing");
            }
            let (lo, hi) = v_extent(t);
            if lo < seam_y && hi > seam_y {
                saw_straddle = true; // part visible on each display
            }
            prev_y = Some(t.y);
            prev_size = Some(t.size_px);
        }
        assert!(
            saw_straddle,
            "some frame shows the glyphs split across the seam"
        );
        // Lands in the lower display centre.
        let f = compose_canvas(&tl, end - 1, &topo, ComposeOptions::default());
        assert_eq!(word_items(&f, &word)[0].y, lower);
    }

    #[test]
    fn seam_span_straddles_stacked_seam_for_every_variant() {
        let topo = DisplayTopology::stacked_example();
        let seam_y = topo.global_to_world(0.0, 1080.0).1;
        for variant in 0..4 {
            let (mut tl, start, end, word) = drop_timeline(Effect::SeamSpan);
            for s in &mut tl.scenes {
                s.variant = variant;
            }
            let f = compose_canvas(&tl, (start + end) / 2, &topo, ComposeOptions::default());
            let (lo, hi) = v_extent(word_items(&f, &word)[0]);
            assert!(
                lo < seam_y && hi > seam_y,
                "variant {variant}: word spans {lo}..{hi}, seam at {seam_y}"
            );
        }
    }

    #[test]
    fn rise_and_sideways_routes() {
        let topo = DisplayTopology::stacked_example();
        let (tl, start, end, word) = drop_timeline(Effect::CrossScreenRise);
        let a = compose_canvas(&tl, start, &topo, ComposeOptions::default());
        let b = compose_canvas(&tl, end - 1, &topo, ComposeOptions::default());
        assert!(
            word_items(&a, &word)[0].y < word_items(&b, &word)[0].y,
            "rises"
        );
        assert_eq!(word_items(&b, &word)[0].y, topo.world_center(0).1);

        let side = DisplayTopology::new(
            vec![
                DisplaySpec {
                    id: "l".into(),
                    bounds: GlobalRect {
                        x: -1920.0,
                        y: 120.0,
                        w: 1920.0,
                        h: 1200.0,
                    },
                    scale: 1.0,
                    rotation: Rotation::Normal,
                },
                DisplaySpec {
                    id: "r".into(),
                    bounds: GlobalRect {
                        x: 0.0,
                        y: 0.0,
                        w: 2560.0,
                        h: 1080.0,
                    },
                    scale: 1.5,
                    rotation: Rotation::Normal,
                },
            ],
            0.0,
        )
        .unwrap();
        let (tl, start, end, word) = drop_timeline(Effect::CrossScreenSlide);
        let a = compose_canvas(&tl, start, &side, ComposeOptions::default());
        let b = compose_canvas(&tl, end - 1, &side, ComposeOptions::default());
        let (ta, tb) = (word_items(&a, &word)[0], word_items(&b, &word)[0]);
        assert!(
            ta.x < tb.x && ta.y == tb.y,
            "horizontal slide within the shared band"
        );
    }

    #[test]
    fn pause_and_seek_mid_crossing_are_deterministic() {
        let topo = DisplayTopology::stacked_example();
        let (tl, start, end, _) = drop_timeline(Effect::CrossScreenBounce);
        let mid = (start + end) / 2;
        let reference = compose_canvas(&tl, mid, &topo, ComposeOptions::default());
        // "Paused": same position evaluated repeatedly; "seek": jump away and back.
        let _ = compose_canvas(&tl, end + 5_000, &topo, ComposeOptions::default());
        assert_eq!(
            compose_canvas(&tl, mid, &topo, ComposeOptions::default()),
            reference
        );
    }

    #[test]
    fn single_display_and_hotplug_fallback() {
        let (tl, start, end, word) = drop_timeline(Effect::CrossScreenDrop);
        let single = DisplayTopology::single(1920.0, 1200.0);
        for pos in (start..end).step_by(40) {
            let f = compose_canvas(&tl, pos, &single, ComposeOptions::default());
            assert_eq!(word_items(&f, &word).len(), 1);
        }
        let f = compose_canvas(&tl, end - 1, &single, ComposeOptions::default());
        assert_eq!(
            (word_items(&f, &word)[0].x, word_items(&f, &word)[0].y),
            (0.0, 0.0),
            "in-screen drop lands centred"
        );
        // Hotplug mid-scene: switching topology gives a valid frame immediately.
        let stacked = DisplayTopology::stacked_example();
        let a = compose_canvas(&tl, start + 100, &stacked, ComposeOptions::default());
        let b = compose_canvas(&tl, start + 100, &single, ComposeOptions::default());
        assert_eq!(a.word, b.word, "same word identity regardless of topology");
    }

    #[test]
    fn reduced_motion_disables_travel() {
        let topo = DisplayTopology::stacked_example();
        let (tl, start, end, word) = drop_timeline(Effect::CrossScreenDrop);
        let opts = ComposeOptions {
            reduced_motion: true,
            ..Default::default()
        };
        let ys: Vec<f32> = (start..end)
            .step_by(50)
            .map(|p| {
                word_items(&compose_canvas(&tl, p, &topo, opts), &word)
                    .first()
                    .map_or(f32::NAN, |t| t.y)
            })
            .collect();
        let landed = topo.world_center(1).1;
        assert!(ys.iter().filter(|y| y.is_finite()).all(|y| *y == landed));
    }

    #[test]
    fn other_display_gets_faint_line_context() {
        let topo = DisplayTopology::stacked_example();
        let tl = with_effect(timeline(), Effect::PunchZoom);
        let f = compose_canvas(&tl, 1500, &topo, ComposeOptions::default());
        assert!(
            f.texts
                .iter()
                .any(|t| t.spans[0].text == tl.lines[0].text && t.spans[0].color.a < 0.3)
        );
    }

    #[test]
    fn cover_is_whole_and_clear_of_the_text() {
        let tl = timeline();
        let base = ComposeOptions::default();
        assert!((0..24_000).all(|p| compose(&tl, p, VPS[0], base).cover.is_none()));
        for (aspect, vp) in [(1.0, VPS[0]), (1.5, VPS[1]), (0.7, VPS[2])] {
            let opts = ComposeOptions {
                cover: Some(CoverArt {
                    aspect,
                    alpha: 1.0,
                    untouched: true,
                }),
                ..base
            };
            let mut shown = std::collections::HashSet::new();
            for pos in (0..24_000).step_by(50) {
                let f = compose(&tl, pos, vp, opts);
                let Some(r) = f.cover.filter(|r| r.color.a > 0.05) else {
                    continue;
                };
                assert!((r.w / r.h - aspect).abs() < 0.01);
                assert!(r.y + r.h / 2.0 < vp.height / 2.0 && r.w < vp.width);
                let effect = f.effect.unwrap();
                shown.insert(format!("{effect:?}"));
                if matches!(effect, Effect::Title | Effect::Ambient | Effect::Outro) {
                    for t in f.texts.iter().filter(|t| t.spans[0].color.a > 0.05) {
                        let half = (r.h + t.size_px) / 2.0;
                        assert!((t.y - r.y).abs() > half, "{effect:?} at {pos}: {t:?} {r:?}");
                    }
                }
            }
            assert!(shown.contains("Ambient"), "{shown:?}");
        }
    }

    #[test]
    fn party_text_is_bigger_and_stays_on_screen() {
        let party = ComposeOptions {
            party: true,
            ..Default::default()
        };
        for e in [
            Effect::Karaoke,
            Effect::EditorialHighlight,
            Effect::Typewriter,
            Effect::Credits,
        ] {
            let tl = with_effect(timeline(), e);
            for vp in VPS {
                let i = tl.scenes.iter().position(|s| s.line.is_some()).unwrap();
                let at = (tl.scenes[i].start_ms + tl.scenes[i].end_ms) / 2;
                let biggest = |o| {
                    let f = compose(&tl, at, vp, o);
                    let main = f.texts.iter().filter(|t| t.layer == 2);
                    main.map(|t| t.size_px).fold(0.0, f32::max)
                };
                let (normal, big) = (biggest(ComposeOptions::default()), biggest(party));
                assert!(big > normal * 1.2, "{e:?} {normal} {big}");
                for r in compose(&tl, at, vp, party).rects {
                    assert!(r.y.abs() < vp.height / 2.0, "{e:?}");
                }
            }
        }
    }

    #[test]
    fn clock_shows_the_time_and_the_whole_cover() {
        for vp in VPS {
            let art = CoverArt {
                aspect: 1.0,
                alpha: 1.0,
                untouched: true,
            };
            let f = clock_frame("20:15", "Song", "Band", Some(art), vp);
            let time = f.texts.iter().find(|t| t.spans[0].text == "20:15").unwrap();
            let c = f.cover.unwrap();
            assert!(c.y - c.h / 2.0 > time.y + time.size_px * 0.4);
            assert!(c.y + c.h / 2.0 < vp.height / 2.0);
            for t in &f.texts {
                assert!(t.y - t.size_px > -vp.height / 2.0);
            }
        }
    }

    /// A song with a long rest at the end.
    fn song(id: &str, src: &str, end_ms: u64) -> Timeline {
        let (lyrics, _) = parse_lrc(src, Some(end_ms)).unwrap();
        let track = Track {
            key: TrackKey::new("demo", id),
            title: id.into(),
            artists: vec!["Band".into()],
            album: None,
            duration_ms: Some(end_ms),
            art: None,
            link: None,
        };
        ProceduralPlanner
            .plan(&track, Some(&lyrics), &PlannerConfig::default())
            .unwrap()
    }

    fn two_songs() -> (Timeline, Timeline) {
        (
            song("a", "[00:01.00]hold on to the light,\n[00:04.00]\n", 12_000),
            song("b", "[00:09.00]Night is ours again\n[00:12.00]\n", 20_000),
        )
    }

    #[test]
    fn full_canvas_scenes_reach_every_display_within_their_limits() {
        let topo = DisplayTopology::stacked_example();
        for e in Effect::LYRIC_EFFECTS
            .into_iter()
            .filter(|e| e.fills_canvas())
        {
            let tl = with_effect(timeline(), e);
            for pos in (1_000..24_000).step_by(331) {
                let f = compose_canvas(&tl, pos, &topo, ComposeOptions::default());
                assert!(f.shapes.len() < MAX_SHAPES, "{e:?}: {}", f.shapes.len());
                assert!(f.texts.len() < MAX_TEXTS, "{e:?}: nothing was dropped");
            }
        }
    }

    #[test]
    fn lettering_replaces_only_the_usual_face() {
        let tl = with_effect(timeline(), Effect::PunchZoom);
        let with = |tl: &Timeline, lettering| {
            let opts = ComposeOptions {
                lettering,
                ..Default::default()
            };
            let t = compose(tl, 1_500, VPS[0], opts).texts[0];
            (t.face, t.size_px)
        };
        let (usual, wide) = (with(&tl, Lettering::Inter), with(&tl, Lettering::Unbounded));
        assert_eq!((usual.0, wide.0), (Face::Display, Face::Unbounded));
        assert!(wide.1 < usual.1, "wide letters are smaller");
        let neon = with_effect(tl, Effect::Neon);
        assert_eq!(with(&neon, Lettering::Unbounded).0, Face::Neon);
    }

    #[test]
    fn words_come_together_as_the_cover_at_the_end() {
        let (a, _) = two_songs();
        let art = |untouched| {
            Some(CoverArt {
                aspect: 1.0,
                alpha: 1.0,
                untouched,
            })
        };
        let at = |ms: u64, cover| {
            let opts = ComposeOptions {
                cover,
                ..Default::default()
            };
            compose(&a, ms, VPS[0], opts)
        };
        let tiles = |f: &Frame| -> Vec<(f32, f32, bool)> {
            let tile = |s: &Shape| match s {
                Shape::Tile(t) if t.colors[0].a > 0.05 => Some((t.x, t.y, t.sampled)),
                _ => None,
            };
            f.shapes.iter().filter_map(tile).collect()
        };
        assert_eq!(a.scenes.last().unwrap().effect, Effect::Outro);
        let (early, late) = (at(5_500, None), at(10_000, None));
        let spread = |t: &[(f32, f32, bool)]| t.iter().map(|t| t.1.abs()).fold(0.0, f32::max);
        assert!(spread(&tiles(&early)) > spread(&tiles(&late)));
        assert!(tiles(&late).len() > 80);
        // An own cover colours the words, a Spotify cover stays whole.
        assert!(tiles(&at(10_000, art(false))).iter().all(|t| t.2));
        let whole = at(10_000, art(true));
        assert!(tiles(&whole).is_empty() && whole.cover.unwrap().color.a > 0.9);
        assert!(tiles(&at(5_500, art(true))).iter().all(|t| !t.2));
    }

    #[test]
    fn last_word_turns_into_the_first_word_of_the_next_song() {
        let (a, b) = two_songs();
        assert!(can_hand_off(&a, &b));
        assert!(!can_hand_off(&a, &a), "a repeated song just ends");
        let vp = VPS[0];
        let area = [-960.0, -600.0, 960.0, 600.0];
        let opts = ComposeOptions::default();
        let at = |ms| {
            let live = compose(&a, ms, vp, opts);
            hand_off(live, &a, &b, ms, vp, (0.0, 0.0), area, opts)
        };
        let swap = |f: &Frame| {
            f.front.iter().find_map(|s| match s {
                Shape::Swap(s) => Some((s.from.to_owned(), s.to.to_owned(), s.letters, s.wipe)),
                _ => None,
            })
        };
        assert_eq!(swap(&at(12_000 - HANDOFF_MS - 10)), None);
        let first = swap(&at(12_000 - HANDOFF_MS + 400)).unwrap();
        assert_eq!(first, ("light".into(), "Night".into(), 0.0, 0.0));
        let last = swap(&at(12_000)).unwrap();
        assert_eq!((last.2, last.3), (1.0, 1.0));
        // The next song goes on with the same colours, without a dark gap.
        let f = arrive(compose(&b, 0, vp, opts), &b, 0, vp, (0.0, 0.0), area, opts);
        let ground = Rgba::from_rgb(b.scenes[0].palette.background, 1.0);
        assert_eq!(f.background, ground);
        assert_eq!(swap(&f).unwrap().1, "Night");
        let later = compose(&b, 2_000, vp, opts);
        let same = arrive(later.clone(), &b, 2_000, vp, (0.0, 0.0), area, opts);
        assert_eq!(same, later);
    }
}
