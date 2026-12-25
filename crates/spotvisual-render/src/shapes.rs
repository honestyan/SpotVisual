//! Turns the shapes of a frame into one mesh: letters as outlines that can
//! stand in space, burn, fall or drip, and the plain shapes around them.

use crate::{Pool, PoolRect, PoolText};
use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::SystemParam;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::text::{FontCx, FontWeight};
use lyon_tessellation::math::point;
use lyon_tessellation::path::{Path, iterator::PathIterator};
use lyon_tessellation::{BuffersBuilder, FillOptions, FillTessellator, FillVertex, VertexBuffers};
use parley::fontique::{Attributes, GenericFamily, QueryFamily, QueryStatus, Script};
use skrifa::instance::{Location, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use spotvisual_core::compose::{
    Act, Face, Fill, Frame, Print, Rgba, Shape, Swap, Tile, is_wide, shared_letters,
};
use spotvisual_core::hash::Rng;
use spotvisual_core::picture::Picture;
use std::borrow::Cow;
use std::f32::consts::TAU;
use std::sync::Arc;

type P2 = [f32; 2];

/// A letter in ems, on its baseline.
#[derive(Default)]
struct Glyph {
    advance: f32,
    points: Vec<P2>,
    triangles: Vec<u32>,
    contours: Vec<Vec<P2>>,
}

/// Letter forms of the bundled faces, and of the system's fonts for scripts
/// those lack.
#[derive(Resource)]
pub(crate) struct Outlines {
    /// In the order of `Face::ALL`.
    fonts: [Cow<'static, [u8]>; Face::ALL.len()],
    /// The last field is true for letters fine enough to fill the screen.
    known: HashMap<(Face, char, bool), Arc<Glyph>>,
}

/// Collects an outline as a path; curves are kept.
struct Pen {
    path: lyon_tessellation::path::path::Builder,
    open: bool,
    em: f32,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.path.begin(point(x / self.em, y / self.em));
        self.open = true;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(point(x / self.em, y / self.em));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let k = self.em;
        self.path
            .quadratic_bezier_to(point(cx / k, cy / k), point(x / k, y / k));
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let k = self.em;
        self.path.cubic_bezier_to(
            point(ax / k, ay / k),
            point(bx / k, by / k),
            point(x / k, y / k),
        );
    }
    fn close(&mut self) {
        if self.open {
            self.path.end(true);
            self.open = false;
        }
    }
}

/// `None` when the font has no such letter.
fn read_glyph(data: &[u8], index: u32, c: char, fine: bool, bold: bool) -> Option<Glyph> {
    let font = FontRef::from_index(data, index).ok()?;
    let id = font.charmap().map(c)?;
    let location = if bold {
        font.axes().location([("wght", 700.0)])
    } else {
        Location::default()
    };
    let em = f32::from(font.metrics(Size::unscaled(), &location).units_per_em).max(1.0);
    let metrics = font.glyph_metrics(Size::unscaled(), &location);
    let mut out = Glyph {
        advance: metrics.advance_width(id)? / em,
        ..default()
    };
    let Some(outline) = font.outline_glyphs().get(id) else {
        return Some(out); // a space
    };
    let mut pen = Pen {
        path: Path::builder(),
        open: false,
        em,
    };
    let settings = DrawSettings::unhinted(Size::unscaled(), &location);
    outline.draw(settings, &mut pen).ok()?;
    pen.close();
    let tolerance = if fine { 0.0012 } else { 0.007 };
    let path = pen.path.build();
    let mut flat = Path::builder();
    path.iter()
        .flattened(tolerance)
        .for_each(|e| flat.path_event(e));
    let path = flat.build();
    for e in &path {
        use lyon_tessellation::path::Event;
        match e {
            Event::Begin { at } => out.contours.push(vec![at.to_array()]),
            Event::Line { to, .. } => out.contours.last_mut()?.push(to.to_array()),
            _ => {}
        }
    }
    let mut buffers: VertexBuffers<P2, u32> = VertexBuffers::new();
    let filled = FillTessellator::new().tessellate_path(
        &path,
        &FillOptions::non_zero().with_tolerance(tolerance),
        &mut BuffersBuilder::new(&mut buffers, |v: FillVertex| v.position().to_array()),
    );
    if let Err(e) = filled {
        tracing::debug!("letter {c:?} cannot be filled: {e:?}");
    }
    out.points = buffers.vertices;
    out.triangles = buffers.indices;
    Some(out)
}

fn script_of(c: char) -> [u8; 4] {
    match u32::from(c) {
        0x3040..=0x30FF => *b"Hira",
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => *b"Hang",
        0x0E00..=0x0E7F => *b"Thai",
        0x0600..=0x06FF => *b"Arab",
        0x0900..=0x097F => *b"Deva",
        0x0590..=0x05FF => *b"Hebr",
        _ if is_wide(c) => *b"Hani",
        _ => *b"Latn",
    }
}

/// The letter from a font of this computer.
fn system_glyph(cx: &mut FontCx, c: char, fine: bool) -> Option<Glyph> {
    let cx = &mut cx.context;
    let mut query = cx.collection.query(&mut cx.source_cache);
    query.set_families([QueryFamily::Generic(GenericFamily::SansSerif)]);
    query.set_attributes(Attributes {
        weight: parley::fontique::FontWeight::BOLD,
        ..default()
    });
    query.set_fallbacks(Script::from_bytes(script_of(c)));
    let mut found = None;
    query.matches_with(|font| {
        found = read_glyph(font.blob.as_ref(), font.index, c, fine, true);
        match found {
            Some(_) => QueryStatus::Stop,
            None => QueryStatus::Continue,
        }
    });
    found
}

impl Outlines {
    pub(crate) fn new(fonts: [Cow<'static, [u8]>; Face::ALL.len()]) -> Self {
        Self {
            fonts,
            known: HashMap::default(),
        }
    }

    fn glyph(&mut self, cx: &mut FontCx, face: Face, c: char, fine: bool) -> Arc<Glyph> {
        // Thousands of East Asian letters must not pile up.
        if self.known.len() > 3_000 {
            self.known.clear();
        }
        let font = &self.fonts[face as usize];
        self.known
            .entry((face, c, fine))
            .or_insert_with(|| {
                let bold = crate::weight(face) == FontWeight::BOLD;
                let g = read_glyph(font, 0, c, fine, bold)
                    .or_else(|| system_glyph(cx, c, fine))
                    .unwrap_or(Glyph {
                        advance: 0.4,
                        ..default()
                    });
                Arc::new(g)
            })
            .clone()
    }

    fn word(&mut self, cx: &mut FontCx, face: Face, text: &str, fine: bool, caps: bool) -> Word {
        let chars: Vec<char> = if caps {
            text.chars().flat_map(char::to_uppercase).collect()
        } else {
            text.chars().collect()
        };
        let mut width = 0.0;
        let letters = chars
            .iter()
            .map(|c| {
                let g = self.glyph(cx, face, *c, fine);
                let x = width;
                width += g.advance;
                (x, g)
            })
            .collect();
        let h = self.glyph(cx, face, 'H', fine);
        let cap = h.points.iter().map(|p| p[1]).fold(0.5, f32::max);
        Word {
            chars,
            letters,
            width,
            cap,
        }
    }
}

struct Word {
    chars: Vec<char>,
    /// Where each letter starts, in ems.
    letters: Vec<(f32, Arc<Glyph>)>,
    width: f32,
    /// Height of a capital in ems.
    cap: f32,
}

/// Small version of a cover, for words in its colours.
pub(crate) struct Thumb {
    width: usize,
    pixels: Vec<[f32; 3]>,
}

impl Thumb {
    const SIDE: usize = 64;

    pub(crate) fn new(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let (w, h) = (width as usize, height as usize);
        if w == 0 || h == 0 || rgba.len() < w * h * 4 {
            return None;
        }
        let n = Self::SIDE;
        let pixels = (0..n * n).map(|i| {
            // Mean of the pixels that fall into this cell.
            let (cx, cy) = (i % n, i / n);
            let range = |c: usize, len: usize| {
                let from = c * len / n;
                from..((c + 1) * len / n).clamp(from + 1, len.max(from + 1))
            };
            let mut sum = [0f32; 3];
            let mut count = 0.0;
            for y in range(cy, h).step_by((h / n / 4).max(1)) {
                for x in range(cx, w).step_by((w / n / 4).max(1)) {
                    let at = (y.min(h - 1) * w + x.min(w - 1)) * 4;
                    (0..3).for_each(|k| sum[k] += f32::from(rgba[at + k]) / 255.0);
                    count += 1.0;
                }
            }
            sum.map(|s| s / count)
        });
        Some(Self {
            width: n,
            pixels: pixels.collect(),
        })
    }

    /// `v` counts from the bottom.
    fn at(&self, u: f32, v: f32) -> [f32; 3] {
        let n = self.width;
        let cell = |k: f32| ((k * n as f32) as usize).min(n - 1);
        self.pixels[cell(1.0 - v) * n + cell(u)]
    }
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}
fn smooth(t: f32) -> f32 {
    let t = clamp01(t);
    t * t * (3.0 - 2.0 * t)
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
/// A steady random number (0..1) for the `i`-th thing of its kind.
fn hash(seed: u64, i: u64) -> f32 {
    Rng::new(seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15)).unit()
}
fn linear(c: Rgba) -> [f32; 4] {
    Color::srgba(c.r, c.g, c.b, c.a).to_linear().to_f32_array()
}

/// Where letters go: size, position of the middle, turn around it.
#[derive(Clone, Copy)]
struct Pose {
    x: f32,
    y: f32,
    size: f32,
    turn: f32,
}

#[derive(Default)]
struct Build {
    positions: Vec<[f32; 3]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
}

impl Build {
    fn vertex(&mut self, p: P2, c: [f32; 4]) -> u32 {
        self.positions.push([p[0], p[1], 0.0]);
        self.colors.push(c);
        self.positions.len() as u32 - 1
    }

    fn polygon(&mut self, points: &[P2], colors: &[[f32; 4]]) {
        let first = self.positions.len() as u32;
        for (p, c) in points.iter().zip(colors.iter().cycle()) {
            self.vertex(*p, *c);
        }
        for i in 1..points.len().saturating_sub(1) as u32 {
            self.indices.extend([first, first + i, first + i + 1]);
        }
    }

    fn disc(&mut self, at: P2, r: f32, core: Rgba, rim: Rgba) {
        if r <= 0.0 || core.a.max(rim.a) <= 0.003 {
            return;
        }
        let n = ((r.sqrt() * 3.0) as u32).clamp(6, 40);
        let (core, rim) = (linear(core), linear(rim));
        let middle = self.vertex(at, core);
        for i in 0..n {
            let (sin, cos) = (i as f32 / n as f32 * TAU).sin_cos();
            self.vertex([at[0] + cos * r, at[1] + sin * r], rim);
            self.indices
                .extend([middle, middle + 1 + i, middle + 1 + (i + 1) % n]);
        }
    }

    fn line(&mut self, a: P2, b: P2, thick: f32, from: Rgba, to: Rgba) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let k = thick / 2.0 / dx.hypot(dy).max(1e-3);
        let (nx, ny) = (-dy * k, dx * k);
        let (f, t) = (linear(from), linear(to));
        self.polygon(
            &[
                [a[0] - nx, a[1] - ny],
                [b[0] - nx, b[1] - ny],
                [b[0] + nx, b[1] + ny],
                [a[0] + nx, a[1] + ny],
            ],
            &[f, t, t, f],
        );
    }

    /// A letter with each point moved by `place` and coloured by `paint`.
    fn letter(
        &mut self,
        g: &Glyph,
        mut place: impl FnMut(P2) -> P2,
        mut paint: impl FnMut(P2) -> [f32; 4],
    ) {
        let first = self.positions.len() as u32;
        for p in &g.points {
            let at = place(*p);
            let c = paint(*p);
            self.vertex(at, c);
        }
        self.indices.extend(g.triangles.iter().map(|i| first + i));
    }

    fn mesh(self) -> Mesh {
        Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, self.colors)
        .with_inserted_indices(Indices::U32(self.indices))
    }
}

/// A letter of `word` turned around its own middle.
fn posed(word: &Word, g: &Glyph, pose: Pose) -> impl Fn(P2) -> P2 + use<> {
    let (sin, cos) = pose.turn.sin_cos();
    let middle = [g.advance / 2.0, word.cap / 2.0];
    move |p| {
        let (x, y) = (
            (p[0] - middle[0]) * pose.size,
            (p[1] - middle[1]) * pose.size,
        );
        [pose.x + x * cos - y * sin, pose.y + x * sin + y * cos]
    }
}

fn print(b: &mut Build, word: &Word, p: &Print) {
    let (scale, along, above, span, repeat) = match p.fill {
        Fill::Fit { w, h } => {
            let s = (h / word.cap).min(w / word.width.max(0.1));
            let (x, y) = ((w - word.width * s) / 2.0, (h - word.cap * s) / 2.0);
            (s, x, y, w, false)
        }
        Fill::Repeat { span, phase } => {
            // The gap between two copies is a space.
            let len = (word.width + 0.32) * p.size;
            (p.size, -phase.rem_euclid(len), 0.0, span, true)
        }
    };
    let near = p.focal * 0.2;
    let mut start = along;
    loop {
        for (x, g) in &word.letters {
            let from = start + x * scale;
            let to = from + g.advance * scale;
            if g.points.is_empty() || to < 0.0 {
                continue;
            }
            if from > span {
                return;
            }
            let depth = |along: f32| p.at[2] + p.right[2] * along;
            if depth(from).min(depth(to)) < near {
                continue;
            }
            let fog = clamp01((depth((from + to) / 2.0) - near) / (p.far - near).max(1.0));
            let color = linear(p.color.lerp(p.fog, fog * fog));
            if color[3] < 0.01 {
                continue;
            }
            b.letter(
                g,
                |q| {
                    let (u, v) = (from + q[0] * scale, above + q[1] * scale);
                    let at: [f32; 3] =
                        std::array::from_fn(|i| p.at[i] + p.right[i] * u + p.up[i] * v);
                    let k = p.focal / at[2].max(1.0);
                    [p.centre.0 + at[0] * k, p.centre.1 + at[1] * k]
                },
                |_| color,
            );
        }
        start += (word.width + 0.32) * scale;
        if !repeat || start > span || scale <= 0.0 {
            return;
        }
    }
}

/// A picture for songs without a cover: a sun over the horizon.
fn sunset(u: f32, v: f32, [top, bottom]: [Rgba; 2]) -> Rgba {
    let sun = (u - 0.5).hypot(v - 0.52) < 0.24;
    let wave = 0.36 + 0.035 * (u * 11.0).sin();
    match (v < wave, sun) {
        (true, _) => bottom.lerp(
            Rgba {
                a: bottom.a,
                ..Rgba::CLEAR
            },
            0.65 - v,
        ),
        (_, true) => top,
        _ => bottom.lerp(top, (v - wave) * 0.35).lerp(
            Rgba {
                a: bottom.a,
                ..Rgba::CLEAR
            },
            0.25 + 0.3 * v,
        ),
    }
}

fn tile(b: &mut Build, word: &Word, t: &Tile, thumb: Option<&Thumb>) {
    let (sx, sy) = (
        t.w / (word.width + 0.12).max(0.1),
        t.h * 0.88 / word.cap.max(0.1),
    );
    let (sin, cos) = t.rotation.sin_cos();
    let [u0, v0, u1, v1] = t.place;
    for (x, g) in &word.letters {
        let local = |q: P2| {
            (
                (x + q[0] - word.width / 2.0) * sx,
                (q[1] - word.cap / 2.0) * sy,
            )
        };
        b.letter(
            g,
            |q| {
                let (px, py) = local(q);
                let (px, py) = (px * t.scale, py * t.scale);
                [t.x + px * cos - py * sin, t.y + px * sin + py * cos]
            },
            |q| {
                let (px, py) = local(q);
                let u = lerp(u0, u1, clamp01(px / t.w + 0.5));
                let v = lerp(v0, v1, clamp01(py / t.h + 0.5));
                let a = t.colors[0].a;
                linear(match thumb.filter(|_| t.sampled) {
                    Some(thumb) => {
                        let [r, g, b] = thumb.at(u, v).map(|c| (c * 1.08 + 0.05).min(1.0));
                        Rgba { r, g, b, a }
                    }
                    None => sunset(u, v, t.colors),
                })
            },
        );
    }
}

/// Outline of a whole word in pixels, to find its upper and lower edges.
struct Edges {
    segments: Vec<(P2, P2)>,
    left: f32,
    right: f32,
}

impl Edges {
    fn new(word: &Word, place: impl Fn(P2) -> P2) -> Self {
        let mut segments = Vec::new();
        for (x, g) in &word.letters {
            for c in &g.contours {
                for i in 0..c.len() {
                    let at = |p: P2| place([p[0] + x, p[1]]);
                    segments.push((at(c[i]), at(c[(i + 1) % c.len()])));
                }
            }
        }
        let xs = segments.iter().map(|s| s.0[0]);
        Self {
            left: xs.clone().fold(f32::MAX, f32::min),
            right: xs.fold(f32::MIN, f32::max),
            segments,
        }
    }

    /// Heights at which the outline is crossed at `x`, from the bottom up.
    fn crossings(&self, x: f32) -> Vec<f32> {
        let mut ys: Vec<f32> = self
            .segments
            .iter()
            .filter(|(a, b)| (a[0] <= x) != (b[0] <= x))
            .map(|(a, b)| lerp(a[1], b[1], (x - a[0]) / (b[0] - a[0])))
            .collect();
        ys.sort_by(f32::total_cmp);
        ys
    }
}

fn act(b: &mut Build, word: &Word, a: &Act) {
    if word.letters.is_empty() {
        return;
    }
    // Capitals can be wider than expected.
    let size = a.size;
    let (left, base) = (a.x - word.width * size / 2.0, a.y - word.cap * size / 2.0);
    let place = |p: P2| [left + p[0] * size, base + p[1] * size];
    let on = if a.still {
        1.0
    } else {
        smooth((a.t + 60.0) / 220.0)
    };
    let shown = lerp(0.25, 1.0, on);
    let whole = |b: &mut Build, color: [f32; 4]| {
        for (x, g) in &word.letters {
            b.letter(g, |p| place([p[0] + x, p[1]]), |_| color);
        }
    };
    let [l, bottom, r, top] = a.area;
    let (w, h) = (r - l, top - bottom);
    let clock = if a.still { 0.0 } else { a.clock };
    let rnd = |i: usize, n: u64| hash(a.seed, i as u64 * 8 + n);
    match a.picture {
        Picture::Rain => {
            for i in 0..260 {
                let len = size * lerp(0.08, 0.3, rnd(i, 0));
                let speed = lerp(1.1, 1.9, rnd(i, 1)) * size * 0.004;
                let y = top + len - (clock * speed + rnd(i, 2) * (h + len)) % (h + len);
                let x = l + rnd(i, 3) * w * 1.1;
                let c = a.accent.with_alpha(lerp(0.12, 0.5, rnd(i, 4)));
                let tail = [x - len * 0.15, y - len];
                b.line([x, y], tail, size * 0.006, c.with_alpha(0.3), c);
            }
            // The puddle: the word upside down, with waves.
            let water = base - size * 0.05;
            let mirror = linear(a.accent.with_alpha(0.2 * shown));
            for (x, g) in &word.letters {
                b.letter(
                    g,
                    |p| {
                        let q = place([p[0] + x, p[1]]);
                        let down = (q[1] - base) * 0.8;
                        let wave = (down * 0.05 + clock * 0.003).sin() * size * 0.012;
                        [q[0] + wave, water - down]
                    },
                    |_| mirror,
                );
            }
            for i in 0..9 {
                let p = (clock / 1_500.0 + rnd(i, 5)).fract();
                let turn = (clock / 1_500.0 + rnd(i, 5)) as u64;
                let x = lerp(l, r, hash(a.seed, 900 + i as u64 + turn * 31));
                let y = water - size * lerp(0.1, 0.6, rnd(i, 6));
                let radius = size * 0.22 * p;
                let c = a.accent.with_alpha(0.6 * (1.0 - p));
                let at = |k: usize| {
                    let (sin, cos) = (k as f32 / 28.0 * TAU).sin_cos();
                    [x + cos * radius, y + sin * radius * 0.2]
                };
                (0..28).for_each(|k| b.line(at(k), at(k + 1), size * 0.007, c, c));
            }
            whole(b, linear(a.color.with_alpha(shown)));
            let edges = Edges::new(word, place);
            let span = edges.right - edges.left;
            for i in 0..26 {
                // Drips: grow, let go, fall.
                let x = edges.left + rnd(i, 7) * span;
                let thick = size * lerp(0.011, 0.02, rnd(i, 1));
                let ys = edges.crossings(x);
                let (Some(y), true) = (ys.first(), on > 0.3) else {
                    continue;
                };
                let solid = [-1.0, 1.0].iter().all(|s| {
                    let near = edges.crossings(x + s * thick);
                    near.first().is_some_and(|n| (n - y).abs() < size * 0.04)
                });
                if !solid {
                    continue;
                }
                let p = (clock / 1_900.0 + rnd(i, 2)).fract();
                let full = size * lerp(0.08, 0.32, rnd(i, 3)) * on;
                let c = a.color;
                let hang = |b: &mut Build, len: f32| {
                    let end = [x, y - len];
                    b.line([x, y + size * 0.02], end, thick * 2.0, c, c);
                    b.disc(end, thick * 1.35, c, c);
                };
                if p < 0.65 {
                    hang(b, full * smooth(p / 0.65));
                } else {
                    let q = (p - 0.65) / 0.35;
                    hang(b, full * (1.0 - smooth(q * 1.5)));
                    let drop = y - full - q * q * size * 1.2;
                    let c = c.with_alpha(1.0 - q);
                    b.disc([x, drop], thick * 1.5, c, c);
                }
            }
            for i in 0..90 {
                // Splashes on the upper edges.
                let life = clock / 420.0 + rnd(i, 4);
                let turn = life as u64;
                let x = edges.left + hash(a.seed, 5_000 + i as u64 + turn * 97) * span;
                let Some(y) = edges.crossings(x).last().copied() else {
                    continue;
                };
                let q = life.fract();
                let side = (rnd(i, 6) - 0.5) * size * 0.14;
                let up = (q - q * q) * 4.0 * size * 0.07;
                let c = a.accent.with_alpha(0.9 * (1.0 - q) * shown);
                b.disc([x + side * q, y + up + 2.0], size * 0.007, c, c);
            }
        }
        Picture::Fire => {
            let edges = Edges::new(word, place);
            let span = edges.right - edges.left;
            let heat = if a.still { 0.8 } else { on };
            let deep = a.accent.lerp(
                Rgba {
                    r: 0.55,
                    g: 0.02,
                    b: 0.0,
                    a: 1.0,
                },
                if a.accent.r > a.accent.b + 0.1 {
                    0.7
                } else {
                    0.0
                },
            );
            let flames = |b: &mut Build, range: std::ops::Range<usize>, strength: f32| {
                for i in range {
                    let life = clock / lerp(520.0, 980.0, rnd(i, 0)) + rnd(i, 1);
                    let (p, turn) = (life.fract(), life as u64);
                    let x = edges.left + hash(a.seed, i as u64 + turn * 7_919 + 11) * span;
                    let ys = edges.crossings(x);
                    if ys.len() < 2 {
                        continue;
                    }
                    // Any upper edge: those of the holes and bars burn too,
                    // but the top of the word burns most.
                    let pairs = ys.len() / 2;
                    let which = if rnd(i, 3) < 0.65 {
                        pairs - 1
                    } else {
                        (rnd(i, 2) * pairs as f32) as usize
                    };
                    let y = ys[which.min(pairs - 1) * 2 + 1];
                    // Tongues: some places burn higher than others.
                    let tongue = 0.55
                        + 0.3 * (x * 0.021 + clock * 0.0021).sin()
                        + 0.3 * (x * 0.047 - clock * 0.0033).sin();
                    let rise = p * size * 0.8 * tongue.max(0.2) * heat;
                    let sway = (y * 0.02 + rise * 0.03 + clock * 0.004 + x).sin() * rise * 0.16;
                    let radius = size * 0.075 * (1.0 - p) + size * 0.012;
                    let color = if p < 0.35 {
                        a.color.lerp(a.accent, p / 0.35)
                    } else {
                        a.accent.lerp(deep, (p - 0.35) / 0.5)
                    };
                    let alpha = strength * (1.0 - p).powf(0.8) * heat * smooth(p * 8.0 + 0.3);
                    let core = color.with_alpha(alpha);
                    let at = [x + sway, y + rise - size * 0.02];
                    b.disc(at, radius, core, core.with_alpha(0.0));
                }
            };
            // Several sizes, so that no edge shows.
            let glow = a.accent.with_alpha(0.1 * heat);
            for k in -1..=1 {
                for r in [0.7, 1.1, 1.6] {
                    let at = [a.x + k as f32 * span * 0.3, a.y];
                    b.disc(at, size * r, glow, glow.with_alpha(0.0));
                }
            }
            flames(b, 0..420, 0.55);
            let (hot, red) = (linear(a.color.with_alpha(shown)), a.accent.lerp(deep, 0.5));
            let red = linear(red.with_alpha(shown));
            for (x, g) in &word.letters {
                b.letter(
                    g,
                    |p| place([p[0] + x, p[1]]),
                    |p| {
                        let k = clamp01(p[1] / word.cap);
                        std::array::from_fn(|i| lerp(red[i], hot[i], k))
                    },
                );
            }
            flames(b, 420..620, 0.35);
            for i in 0..110 {
                let life = clock / lerp(1_800.0, 3_600.0, rnd(i, 4)) + rnd(i, 5);
                let (p, turn) = (life.fract(), life as u64);
                let x = lerp(l, r, hash(a.seed, 70_000 + i as u64 + turn * 53));
                let x = x + (p * 9.0 + rnd(i, 6) * 6.0).sin() * size * 0.06;
                let c = a.accent.lerp(a.color, rnd(i, 7) * 0.7);
                let c = c.with_alpha(0.9 * (1.0 - p) * smooth(p * 6.0));
                b.disc([x, bottom + p * h * 1.05], size * 0.008, c, c);
            }
        }
        Picture::Fall => {
            let color = a.color.with_alpha(shown);
            let ground = linear(a.color);
            b.polygon(
                &[[l, bottom], [r, bottom], [r, a.floor], [l, a.floor]],
                &[ground],
            );
            for (i, (x, g)) in word.letters.iter().enumerate() {
                let home = [
                    left + (x + g.advance / 2.0) * size,
                    base + word.cap / 2.0 * size,
                ];
                let (side, lean) = (rnd(i, 0) - 0.5, rnd(i, 1));
                // Come to rest well away from upright.
                let rest = side.signum() * lerp(0.35, 1.5, lean);
                let drift = side * size * 0.3;
                let still = Pose {
                    x: home[0],
                    y: home[1],
                    size,
                    turn: 0.0,
                };
                let lowest = |turn: f32| {
                    let at = posed(word, g, Pose { turn, ..still });
                    let ys = g.points.iter().map(|p| at(*p)[1]);
                    ys.fold(home[1], f32::min) - home[1]
                };
                let land = a.floor - lowest(rest);
                let drop = (home[1] - land).max(1.0);
                let gravity = size * 0.000_011;
                let falls = (2.0 * drop / gravity).sqrt();
                let at = |t: f32| {
                    if t <= 0.0 {
                        // A little shiver before it goes.
                        let k = smooth((t + 300.0) / 300.0) * on;
                        let turn = (t * 0.05).sin() * 0.03 * k;
                        return Pose { turn, ..still };
                    }
                    let k = (t / falls).min(1.0);
                    let after = (t - falls).max(0.0);
                    let hop = (after * 0.011).sin().abs() * (-after / 150.0).exp();
                    Pose {
                        x: home[0] + drift * k,
                        y: home[1] - drop * k * k + hop * size * 0.13,
                        size,
                        turn: rest * k * k + (after * 0.02).sin() * (-after / 130.0).exp() * 0.1,
                    }
                };
                let order = (rnd(i, 2) * 2.0 + i as f32) * 95.0;
                let t = if a.still {
                    -1_000.0
                } else {
                    a.t - 420.0 - order
                };
                if t > 0.0 && t < falls {
                    for k in 1..=4 {
                        let c = linear(color.with_alpha(0.22 - 0.045 * k as f32));
                        b.letter(g, posed(word, g, at(t - 34.0 * k as f32)), |_| c);
                    }
                }
                let c = linear(color);
                b.letter(g, posed(word, g, at(t)), |_| c);
                // Dust where it lands.
                let after = t - falls;
                if (0.0..500.0).contains(&after) {
                    let q = after / 500.0;
                    for n in 0..14u64 {
                        let v = hash(a.seed, 3_000 + i as u64 * 32 + n) * 2.0 - 1.0;
                        let c = color.with_alpha(0.8 * (1.0 - q));
                        let up = (q - q * q) * size * 0.5 * (1.2 - v.abs());
                        let x = home[0] + drift + v * size * (0.3 + 0.5 * q);
                        b.disc([x, a.floor + up], size * 0.014, c, c);
                    }
                }
            }
        }
        Picture::Stars => {
            for i in 0..280 {
                let twinkle = 0.7 + 0.3 * (clock * 0.003 + rnd(i, 0) * TAU).sin();
                let c = a.color.with_alpha(lerp(0.1, 0.7, rnd(i, 1)) * twinkle);
                let at = [l + rnd(i, 2) * w, bottom + rnd(i, 3) * h];
                b.disc(at, size * lerp(0.0015, 0.005, rnd(i, 4)), c, c);
            }
            whole(b, linear(a.accent.with_alpha(lerp(0.05, 0.16, on))));
            let step = size * 0.042;
            let mut n = 0usize;
            for (x, g) in &word.letters {
                for c in &g.contours {
                    // Stars at even distances along the outline.
                    let at = |i: usize| place([c[i % c.len()][0] + x, c[i % c.len()][1]]);
                    let mut walked = 0.0;
                    let mut stars: Vec<P2> = vec![at(0)];
                    for i in 0..c.len() {
                        let (p, q) = (at(i), at(i + 1));
                        let len = (q[0] - p[0]).hypot(q[1] - p[1]);
                        let mut along = step - walked;
                        while along < len {
                            let k = along / len;
                            stars.push([lerp(p[0], q[0], k), lerp(p[1], q[1], k)]);
                            along += step;
                        }
                        walked = len - (along - step);
                    }
                    for i in 0..stars.len() {
                        n += 1;
                        // They come out one by one.
                        let lit = smooth((on * 1.4 - rnd(n, 5) * 0.9) * 3.0);
                        let (p, q) = (stars[i], stars[(i + 1) % stars.len()]);
                        let thread = a.accent.with_alpha(0.5 * lit);
                        b.line(p, q, size * 0.004, thread, thread);
                        let twinkle = 0.75 + 0.25 * (clock * 0.005 + rnd(n, 6) * TAU).sin();
                        let k = size * lerp(0.005, 0.012, rnd(n, 7)) * twinkle * lit;
                        let halo = a.accent.with_alpha(0.35 * lit);
                        b.disc(p, k * 3.2, halo, halo.with_alpha(0.0));
                        b.disc(p, k, a.color, a.color);
                    }
                }
            }
            // A shooting star now and then.
            let turn = (clock / 2_600.0) as u64;
            let p = (clock / 2_600.0).fract() / 0.22;
            if p < 1.0 && !a.still {
                let x = lerp(l, r, 0.15 + 0.6 * hash(a.seed, 9_000 + turn));
                let y = lerp(bottom, top, 0.8 + 0.15 * hash(a.seed, 9_500 + turn));
                let head = [x + p * size * 1.3, y - p * size * 0.6];
                let tail = [head[0] - size * 0.6, head[1] + size * 0.28];
                let c = a.color.with_alpha((1.0 - p) * 0.9);
                b.line(tail, head, size * 0.011, c.with_alpha(0.0), c);
            }
        }
    }
}

fn swap(b: &mut Build, from: &Word, to: &Word, s: &Swap) {
    let shared = shared_letters(&from.chars, &to.chars);
    let p = s.letters;
    let slide = smooth(p);
    let [l, bottom, r, top] = s.area;
    // The new colour comes in from the right behind a slanted edge.
    let slant = (top - bottom) * 0.16;
    let edge = lerp(r + slant, l - slant, s.wipe);
    let edge_at = |y: f32| edge + slant * ((y - bottom) / (top - bottom).max(1.0) * 2.0 - 1.0);
    let home = |w: &Word, i: usize, size: f32| {
        let (x, g) = &w.letters[i];
        s.x + (x + g.advance / 2.0 - w.width / 2.0) * size
    };
    let [size_a, size_b] = s.sizes;
    let mut letters: Vec<(&Word, &Arc<Glyph>, Pose, f32)> = Vec::new();
    for (i, (_, g)) in from.letters.iter().enumerate() {
        let x = home(from, i, size_a);
        let y = s.y;
        if let Some((_, j)) = shared.iter().find(|m| m.0 == i) {
            // Half way over it takes the shape of the new one.
            let (w, g) = if slide < 0.5 {
                (from, g)
            } else {
                (to, &to.letters[*j].1)
            };
            let pose = Pose {
                x: lerp(x, home(to, *j, size_b), slide),
                y,
                size: lerp(size_a, size_b, slide),
                turn: 0.0,
            };
            letters.push((w, g, pose, 1.0));
        } else {
            let q = clamp01(p / 0.55);
            let (down, turn) = if s.still {
                (0.0, 0.0)
            } else {
                (q * q * size_a * 1.1, -q * 0.8)
            };
            let pose = Pose {
                x,
                y: y - down,
                size: size_a,
                turn,
            };
            letters.push((from, g, pose, 1.0 - smooth(q)));
        }
    }
    for (j, (_, g)) in to.letters.iter().enumerate() {
        if shared.iter().any(|m| m.1 == j) {
            continue;
        }
        let q = clamp01((p - 0.35) / 0.65);
        let left = (1.0 - q).powi(3);
        let (up, turn) = if s.still {
            (0.0, 0.0)
        } else {
            (left * size_b * 1.1, left * 0.5)
        };
        let pose = Pose {
            x: home(to, j, size_b),
            y: s.y + up,
            size: size_b,
            turn,
        };
        letters.push((to, g, pose, smooth(q * 2.5)));
    }
    for (w, g, pose, a) in &letters {
        let c = linear(s.colors[0].with_alpha(*a));
        b.letter(g, posed(w, g, *pose), |_| c);
    }
    if s.wipe <= 0.0 {
        return;
    }
    let ground = linear(s.ground);
    let far = r + 2.0 * slant + 1.0;
    b.polygon(
        &[
            [edge_at(bottom), bottom],
            [far, bottom],
            [far, top],
            [edge_at(top), top],
        ],
        &[ground],
    );
    // The same letters in the new colour, only where the new ground is.
    for (w, g, pose, a) in &letters {
        let c = linear(s.colors[1].with_alpha(*a));
        let place = posed(w, g, *pose);
        for t in g.triangles.as_chunks::<3>().0 {
            let corners = [0, 1, 2].map(|k| place(g.points[t[k] as usize]));
            let over = |p: P2| p[0] - edge_at(p[1]);
            let mut cut: Vec<P2> = Vec::with_capacity(4);
            for k in 0..3 {
                let (p, q) = (corners[k], corners[(k + 1) % 3]);
                let (dp, dq) = (over(p), over(q));
                if dp >= 0.0 {
                    cut.push(p);
                }
                if (dp >= 0.0) != (dq >= 0.0) {
                    let k = dp / (dp - dq);
                    cut.push([lerp(p[0], q[0], k), lerp(p[1], q[1], k)]);
                }
            }
            if cut.len() > 2 {
                b.polygon(&cut, &[c]);
            }
        }
    }
}

fn build(
    shapes: &[Shape],
    outlines: &mut Outlines,
    cx: &mut FontCx,
    thumb: Option<&Thumb>,
) -> Build {
    let mut b = Build::default();
    for s in shapes {
        match s {
            Shape::Quad { at, colors } => {
                b.polygon(&at.map(|p| [p.0, p.1]), &colors.map(linear));
            }
            Shape::Disc { x, y, r, core, rim } => b.disc([*x, *y], *r, *core, *rim),
            Shape::Print(p) => {
                let caps = matches!(p.fill, Fill::Fit { .. });
                let word = outlines.word(cx, p.face, p.text, false, caps);
                print(&mut b, &word, p);
            }
            Shape::Tile(t) => {
                let word = outlines.word(cx, Face::Display, t.text, false, true);
                tile(&mut b, &word, t, thumb);
            }
            Shape::Act(a) => {
                let word = outlines.word(cx, a.face, a.text, true, true);
                act(&mut b, &word, a);
            }
            Shape::Swap(s) => {
                let from = outlines.word(cx, s.face, s.from, true, true);
                let to = outlines.word(cx, s.face, s.to, true, true);
                swap(&mut b, &from, &to, s);
            }
        }
    }
    b
}

/// Marks the two meshes of a pool: under the texts, and over them.
#[derive(Component)]
pub(crate) struct Sheet;

#[derive(Resource)]
pub(crate) struct Ink(Handle<ColorMaterial>);

pub(crate) fn setup(mut commands: Commands, mut materials: ResMut<Assets<ColorMaterial>>) {
    // Vertex colours are multiplied with this one.
    let ink = materials.add(ColorMaterial {
        alpha_mode: bevy::sprite_render::AlphaMode2d::Blend,
        ..ColorMaterial::from_color(Color::WHITE)
    });
    commands.insert_resource(Ink(ink));
}

/// Everything that is needed to draw the shapes of a frame.
#[derive(SystemParam)]
pub(crate) struct Painter<'w, 's> {
    outlines: ResMut<'w, Outlines>,
    cx: ResMut<'w, FontCx>,
    meshes: ResMut<'w, Assets<Mesh>>,
    ink: Res<'w, Ink>,
    #[allow(clippy::type_complexity)]
    sheets: Query<
        'w,
        's,
        (&'static mut Visibility, Option<&'static Mesh2d>),
        (With<Sheet>, Without<PoolText>, Without<PoolRect>),
    >,
    commands: Commands<'w, 's>,
}

impl Painter<'_, '_> {
    pub(crate) fn paint(&mut self, frame: &Frame, pool: &Pool, thumb: Option<&Thumb>) {
        for (sheet, shapes) in pool.sheets.iter().zip([&frame.shapes, &frame.front]) {
            let b = build(shapes, &mut self.outlines, &mut self.cx, thumb);
            let Ok((mut vis, mesh)) = self.sheets.get_mut(*sheet) else {
                continue;
            };
            if b.indices.is_empty() {
                vis.set_if_neq(Visibility::Hidden);
                continue;
            }
            vis.set_if_neq(Visibility::Inherited);
            if let Some(m) = mesh {
                let _ = self.meshes.insert(m.id(), b.mesh());
                continue;
            }
            self.commands.entity(*sheet).insert((
                Mesh2d(self.meshes.add(b.mesh())),
                MeshMaterial2d(self.ink.0.clone()),
            ));
        }
    }
}

pub(crate) fn spawn_sheets(commands: &mut Commands, layers: &RenderLayers) -> [Entity; 2] {
    [0.5, 60.0].map(|z| {
        commands
            .spawn((
                Sheet,
                Transform::from_xyz(0.0, 0.0, z),
                Visibility::Hidden,
                NoFrustumCulling,
                layers.clone(),
            ))
            .id()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::compose::{ComposeOptions, Viewport, compose};
    use spotvisual_core::planner::{PlannerConfig, Preset, ProceduralPlanner, TimelinePlanner};

    fn outlines() -> Outlines {
        let display = include_bytes!("../../../assets/fonts/InterDisplay-Black.otf");
        Outlines::new(crate::face_fonts(Some(display.to_vec())))
    }

    const VP: Viewport = Viewport {
        width: 1920.0,
        height: 1080.0,
    };

    #[test]
    fn every_face_has_letters() {
        let (mut o, mut cx) = (outlines(), FontCx::default());
        for face in Face::ALL {
            let w = o.word(&mut cx, face, "Ag&9", true, false);
            assert!(w.width > 0.9 && (0.4..=1.1).contains(&w.cap), "{face:?}");
            for (_, g) in &w.letters {
                let area: f32 = g
                    .triangles
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|t| {
                        let [a, b, c] = [0, 1, 2].map(|k| g.points[t[k] as usize]);
                        ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0
                    })
                    .sum();
                assert!((0.02..0.9).contains(&area), "{face:?} {area}");
            }
        }
    }

    #[test]
    fn shapes_of_every_style_become_sound_triangles() {
        let demo = spotvisual_engine::demo::demo_tracks(std::time::Duration::from_secs(20));
        let (mut o, mut cx) = (outlines(), FontCx::default());
        let mut most = 0;
        for preset in [
            Preset::Adaptive,
            Preset::WordTunnel,
            Preset::City,
            Preset::Comic,
            Preset::CutOut,
            Preset::Board,
            Preset::Arcade,
        ] {
            let cfg = PlannerConfig {
                preset,
                ..default()
            };
            let src = "[00:01.00]let the rain fall\n[00:04.00]we carry the fire\n[00:07.00]paint the night\n[00:10.00]watch me fall\n[00:13.00]\n";
            let lyrics = spotvisual_core::lyrics::parse_lrc(src, Some(20_000))
                .unwrap()
                .0;
            let mut track = demo[0].track.clone();
            track.duration_ms = Some(20_000);
            let tl = ProceduralPlanner.plan(&track, Some(&lyrics), &cfg).unwrap();
            for ms in (0..20_000).step_by(170) {
                let f = compose(&tl, ms, VP, ComposeOptions::default());
                for shapes in [&f.shapes, &f.front] {
                    let b = build(shapes, &mut o, &mut cx, None);
                    let n = b.positions.len();
                    assert_eq!(n, b.colors.len());
                    assert!(b.indices.iter().all(|i| (*i as usize) < n));
                    let sound = b
                        .positions
                        .iter()
                        .flatten()
                        .chain(b.colors.iter().flatten());
                    assert!(
                        sound.into_iter().all(|v| v.is_finite()),
                        "{preset:?} at {ms}"
                    );
                    most = most.max(b.indices.len() / 3);
                }
            }
        }
        assert!(most < 250_000, "{most} triangles in one frame");
    }

    #[test]
    fn letters_of_a_cover_take_its_colours() {
        // Left half red, right half blue.
        let rgba: Vec<u8> = (0..100 * 100)
            .flat_map(|i| {
                if i % 100 < 50 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            })
            .collect();
        let t = Thumb::new(100, 100, &rgba).unwrap();
        assert_eq!(t.at(0.1, 0.9), [1.0, 0.0, 0.0]);
        assert_eq!(t.at(0.9, 0.1), [0.0, 0.0, 1.0]);
        assert!(Thumb::new(0, 0, &[]).is_none());
        assert!(Thumb::new(10, 10, &[0; 8]).is_none(), "damaged");
    }

    #[test]
    fn word_changes_from_one_colour_to_the_other() {
        let (mut o, mut cx) = (outlines(), FontCx::default());
        let color = |r: f32| Rgba {
            r,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let mut at = |letters: f32, wipe: f32| {
            let s = Shape::Swap(Swap {
                from: "light",
                to: "Night",
                face: Face::Display,
                x: 0.0,
                y: 0.0,
                sizes: [300.0; 2],
                letters,
                wipe,
                colors: [color(1.0), color(0.0)],
                ground: color(0.5),
                area: [-960.0, -540.0, 960.0, 540.0],
                still: false,
            });
            let b = build(&[s], &mut o, &mut cx, None);
            b.colors.iter().map(|c| c[0]).collect::<Vec<_>>()
        };
        assert!(at(0.0, 0.0).iter().all(|r| *r == 1.0), "only the old word");
        let end = at(1.0, 1.0);
        assert!(end.contains(&0.0) && end.iter().any(|r| (0.1..0.9).contains(r)));
    }
}
