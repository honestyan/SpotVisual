//! Scenes that paint the whole canvas: word pictures, the 3D styles, comic,
//! cut-out letters, departure board, arcade, the ending and the way into the
//! next song.

use super::*;
use crate::hash::Rng;
use crate::picture::Picture;

const BLACK: Rgba = Rgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const WHITE: Rgba = Rgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

/// A steady random number (0..1) for the `i`-th thing of its kind.
fn hash(seed: u64, i: u64) -> f32 {
    Rng::new(seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15)).unit()
}

/// An ASCII letter as a capital; other text as it is.
fn capital(g: &str) -> &str {
    const CAPITALS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    match g.as_bytes() {
        [b @ b'a'..=b'z'] => {
            let i = usize::from(b - b'a');
            &CAPITALS[i..=i]
        }
        _ => g,
    }
}

fn digit(d: u32) -> &'static str {
    let i = (d % 10) as usize;
    &"0123456789"[i..=i]
}

/// The word without the punctuation around it.
fn bare(w: &str) -> &str {
    let t = w.trim_matches(|c: char| !c.is_alphanumeric());
    if t.is_empty() { w } else { t }
}

/// A colour with its hue turned by `turn` (0..1); grey stays grey.
fn turned(c: Rgba, turn: f32) -> Rgba {
    // Rotation around the grey axis of the colour cube.
    let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
    let (k, s) = ((1.0 - cos) / 3.0, sin / 3f32.sqrt());
    let ch = |a: f32, b: f32, d: f32| clamp01(a * (cos + k) + b * (k - s) + d * (k + s));
    Rgba {
        r: ch(c.r, c.g, c.b),
        g: ch(c.g, c.b, c.r),
        b: ch(c.b, c.r, c.g),
        a: c.a,
    }
}

impl<'a> Ctx<'a> {
    pub(super) fn shape(&mut self, s: Shape<'a>) {
        if self.out.shapes.len() < MAX_SHAPES {
            self.out.shapes.push(s);
        }
    }
    fn quad(&mut self, at: [(f32, f32); 4], color: Rgba) {
        self.shape(Shape::Quad {
            at,
            colors: [color; 4],
        });
    }
    fn block(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        self.quad([(x, y), (x + w, y), (x + w, y + h), (x, y + h)], color);
    }
    fn disc(&mut self, x: f32, y: f32, r: f32, core: Rgba, rim: Rgba) {
        self.shape(Shape::Disc { x, y, r, core, rim });
    }
    fn bg(&self) -> Rgba {
        Rgba::from_rgb(self.pal.background, 1.0)
    }
    /// The whole canvas around this display: left, bottom, right, top.
    fn area(&self) -> [f32; 4] {
        let (w, h) = (self.vp.width / 2.0, self.vp.height / 2.0);
        self.others.iter().fold([-w, -h, w, h], |a, p| {
            let (pw, ph) = (p.vp.width / 2.0, p.vp.height / 2.0);
            [
                a[0].min(p.x - pw),
                a[1].min(p.y - ph),
                a[2].max(p.x + pw),
                a[3].max(p.y + ph),
            ]
        })
    }
    /// Words of the scene around the active one, on one row.
    fn phrase(&mut self, words: std::ops::Range<usize>, y: f32, size: f32, face: Face) {
        let line = self.scene.line.unwrap_or(0) as usize;
        if words.is_empty() {
            return;
        }
        let (a, _) = word_byte_range(self.tl, line, words.start);
        let (_, b) = word_byte_range(self.tl, line, words.end - 1);
        let (from, to) = word_byte_range(self.tl, line, self.word);
        let (from, to) = (from.clamp(a, b), to.clamp(a, b));
        let text = &self.tl.lines[line].text;
        let part = |r: std::ops::Range<usize>, color| Span {
            text: &text[r],
            color,
        };
        let size = fit_face(&text[a..b], face, self.vp.width * 0.84, size);
        let spans = [
            part(a..from, self.fg(0.95)),
            part(from..to, self.fg(1.0)),
            part(to..b, self.fg(0.4)),
        ];
        self.text(TextItem {
            spans,
            face,
            ..TextItem::single("", self.fg(1.0), 0.0, y, size)
        });
    }
}

// ------------------------------------------------------------------- pictures

/// The word that acts, large, with the rest of the phrase above and below.
pub(super) fn picture(c: &mut Ctx) {
    let line = c.scene.line.unwrap_or(0) as usize;
    let words = c.scene.first_word as usize..c.scene.end_word as usize;
    let all = &c.tl.lines[line].words;
    // Without a word of its own (the effect was forced), the last one acts.
    let (at, picture) = words
        .clone()
        .find_map(|i| Some((i, Picture::of(&all[i].text)?)))
        .unwrap_or((words.end - 1, Picture::Stars));
    let vp = c.vp;
    let text = bare(&all[at].text);
    let size = fit_size(text, vp.width * 0.74, vp.height * 0.44);
    let y = vp.height
        * if picture == Picture::Fall {
            0.06
        } else {
            -0.02
        };
    let (color, accent) = (c.fg(1.0), c.accent(1.0));
    let act = Act {
        picture,
        text,
        face: Face::Display,
        x: 0.0,
        y,
        size,
        t: c.pos as f32 - all[at].start_ms as f32,
        clock: c.pos as f32,
        seed: c.tl.seed ^ ((line as u64) << 8) ^ at as u64,
        color,
        accent,
        area: c.area(),
        floor: -vp.height * 0.44,
        still: c.opts.reduced_motion,
    };
    c.shape(Shape::Act(act));
    let small = vp.height * 0.085;
    let above = (y + size * 0.62 + small * 0.6).min(vp.height * 0.42);
    c.phrase(words.start..at, above, small, Face::Display);
    // Below the word is where the letters land, and where the puddle is.
    let below = match picture {
        Picture::Fall => above,
        _ => (y - size * 0.62 - small).max(-vp.height * 0.42),
    };
    if picture != Picture::Fall || at == words.start {
        c.phrase(at + 1..words.end, below, small, Face::Display);
    }
}

// ------------------------------------------------------------------------- 3D

type Vec3 = [f32; 3];

/// Turn a vector around the line of sight.
fn rolled(v: Vec3, (sin, cos): (f32, f32)) -> Vec3 {
    [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos, v[2]]
}

/// A camera at the origin that looks along +z.
#[derive(Clone, Copy)]
struct Eye {
    focal: f32,
    centre: (f32, f32),
}

impl Eye {
    fn see(self, p: Vec3) -> (f32, f32) {
        let k = self.focal / p[2].max(1.0);
        (self.centre.0 + p[0] * k, self.centre.1 + p[1] * k)
    }
}

/// Fly through a tunnel. The lyrics run along its walls, the sung word stands
/// in front of the light at the end.
pub(super) fn word_tunnel(c: &mut Ctx) {
    const STRIPS: usize = 6;
    const SIDE_ROWS: usize = 6;
    let vp = c.vp;
    let (h, w) = (vp.height, vp.width);
    let still = c.opts.reduced_motion;
    let eye = Eye {
        focal: h * 0.8,
        centre: (0.0, 0.0),
    };
    // The walls start outside of every display of the canvas.
    let [l, b, r, t] = c.area();
    let reach = (r.max(-l) / w).max(t.max(-b) / h) * 2.0;
    let (near, far) = ((h * 0.65 / reach).min(h * 0.45), h * 5.0);
    let sway = if still {
        0.1
    } else {
        0.12 * (c.pos as f32 / 5_200.0).sin()
    };
    let roll = sway.sin_cos();
    let travel = if still {
        0.0
    } else {
        c.pos as f32 * h * 0.0004
    };
    let (bg, fg, accent) = (c.bg(), c.fg(1.0), c.accent(1.0));
    // The light is the text colour, so that the letters melt into it.
    let light = bg.lerp(fg, 0.8);
    let (hw, hh) = (w / 2.0, h / 2.0);
    // Corner, direction across the wall, its width, and the shade of it.
    // `inward` walls are read from the camera into the distance.
    let row = h / SIDE_ROWS as f32;
    let across = (w / row).round().max(3.0);
    let walls: [(Vec3, Vec3, f32, usize, f32, bool); 4] = [
        ([-hw, -hh, 0.0], [0.0, 1.0, 0.0], h, SIDE_ROWS, 0.0, true),
        ([hw, -hh, 0.0], [0.0, 1.0, 0.0], h, SIDE_ROWS, 0.12, false),
        (
            [hw, -hh, 0.0],
            [-1.0, 0.0, 0.0],
            w,
            across as usize,
            0.3,
            true,
        ),
        (
            [-hw, hh, 0.0],
            [1.0, 0.0, 0.0],
            w,
            across as usize,
            0.3,
            true,
        ),
    ];
    let lines = &c.tl.lines;
    let mut prints = Vec::new();
    for (n, (corner, up, width, rows, shade, inward)) in walls.into_iter().enumerate() {
        let dark = bg.lerp(BLACK, shade);
        let point = |k: f32, z: f32| {
            let p = [corner[0] + up[0] * k, corner[1] + up[1] * k, z];
            eye.see(rolled(p, roll))
        };
        for s in 0..STRIPS {
            // Finer near the camera, where the picture changes fastest.
            let depth = |s: usize| near * (far / near).powf(s as f32 / STRIPS as f32);
            let (z0, z1) = (depth(s), depth(s + 1));
            let col = |z: f32| dark.lerp(light, ((z - near) / (far - near)).powf(1.4));
            c.shape(Shape::Quad {
                at: [
                    point(0.0, z0),
                    point(width, z0),
                    point(width, z1),
                    point(0.0, z1),
                ],
                colors: [col(z0), col(z0), col(z1), col(z1)],
            });
        }
        let band = width / rows as f32;
        for r in 0..rows {
            // Neighbouring rows show different lines and never change them.
            let i = (n * 7 + r * 3 + c.scene.variant as usize) % lines.len();
            let base = r as f32 * band + band * 0.17;
            let at = [corner[0] + up[0] * base, corner[1] + up[1] * base];
            let marked = r == rows / 2;
            let side = n < 2;
            let color = match (marked, side) {
                (true, _) => accent,
                (_, true) => fg,
                _ => fg.with_alpha(0.75),
            };
            let shift = hash(c.tl.seed, (n * 32 + r) as u64) * h * 3.0;
            prints.push(Print {
                text: &lines[i].text,
                face: Face::Display,
                centre: eye.centre,
                focal: eye.focal,
                at: rolled([at[0], at[1], if inward { near } else { far }], roll),
                right: [0.0, 0.0, if inward { 1.0 } else { -1.0 }],
                up: rolled(up, roll),
                size: band * 0.9,
                fill: Fill::Repeat {
                    span: far - near,
                    phase: shift + if inward { travel } else { -travel },
                },
                color,
                fog: Rgba { a: 0.0, ..light },
                far: far * 0.92,
            });
        }
    }
    prints.into_iter().for_each(|p| c.shape(Shape::Print(p)));
    let glow = light.with_alpha(0.9);
    c.disc(0.0, 0.0, h * 0.5, glow, Rgba { a: 0.0, ..light });

    let word = c.active();
    let k = if c.opts.party { 1.3 } else { 1.0 };
    let size = fit_size(word, w * 0.46 * k, h * 0.27 * k);
    let (fg, bg, sign) = (c.pal.foreground, c.pal.background, c.pal.accent);
    let ink = if sign.contrast(fg) >= sign.contrast(bg) {
        fg
    } else {
        bg
    };
    let mut item = TextItem::single(word, Rgba::from_rgb(ink, c.linger), 0.0, 0.0, size);
    item.marked = Some(c.accent(1.0));
    item.rotation = if still { 0.0 } else { 0.07 };
    item.scale = c.punch(0.5);
    item.layer = 3;
    c.text(item);
}

/// Walk down a street at night. The houses are made of the lyrics.
pub(super) fn city(c: &mut Ctx) {
    const HOUSES: i32 = 8;
    let vp = c.vp;
    let (h, w) = (vp.height, vp.width);
    let area = c.area();
    let eye = Eye {
        focal: h * 0.95,
        centre: (0.0, h * 0.02),
    };
    let ground = -h * 0.3;
    // The street starts below the lowest display of the canvas.
    let (near, step) = ((ground * eye.focal * 0.95 / area[1]).min(h * 0.3), h * 0.85);
    let far = HOUSES as f32 * step;
    let travel = if c.opts.reduced_motion {
        0.0
    } else {
        c.pos as f32 * h * 0.000_16
    };
    let (bg, accent) = (c.bg(), c.accent(1.0));
    let horizon = eye.centre.1;
    let glow = bg.lerp(turned(accent, 0.75), 0.45);
    let (left, right) = (area[0], area[2]);
    let mut band = |y0: f32, y1: f32, low: Rgba, high: Rgba| {
        c.shape(Shape::Quad {
            at: [(left, y0), (right, y0), (right, y1), (left, y1)],
            colors: [low, low, high, high],
        });
    };
    band(horizon, h * 0.45, glow, bg);
    band(area[1], horizon, bg.lerp(BLACK, 0.4), bg.lerp(BLACK, 0.2));
    // Streets: lines into the distance, and lines that come closer.
    let line = turned(accent, 0.5).with_alpha(0.35);
    let thick = h * 0.004;
    for k in -9..=9 {
        let x = k as f32 * h * 0.25;
        let (a, b) = (eye.see([x, ground, near]), eye.see([x, ground, far]));
        c.quad(
            [(a.0, a.1), (a.0 + thick, a.1), (b.0 + 1.0, b.1), (b.0, b.1)],
            line,
        );
    }
    for k in 0..18 {
        let z = near + (k as f32 * h * 0.4 - travel).rem_euclid(18.0 * h * 0.4);
        let (_, y) = eye.see([0.0, ground, z]);
        let t = (thick * eye.focal / z).max(0.8);
        let fade = line.with_alpha(1.0 - z / (18.0 * h * 0.4));
        c.block(left, y - t / 2.0, right - left, t, fade);
    }

    let lines = &c.tl.lines;
    let seed = c.tl.seed;
    let first = (travel / step).floor() as i64;
    for k in (0..HOUSES as i64).rev() {
        let id = first + k;
        let z = id as f32 * step - travel + near * 0.6;
        for side in [-1.0f32, 1.0] {
            let n = (id * 2 + i64::from(side > 0.0)) as u64;
            let color = turned(accent, (n % 5) as f32 * 0.2);
            let arrive = smoothstep((far - z) / (step * 2.0));
            let (inner, width, depth) = (h * (0.56 + 0.06 * hash(seed, n)), h * 0.62, step * 0.72);
            let storey = h * 0.17;
            let storeys = 5 + (hash(seed, n ^ 77) * 6.0) as usize;
            let tall = storeys as f32 * storey;
            let words = &lines[(n as usize * 3) % lines.len()].words;
            let wall = bg.lerp(BLACK, 0.35).with_alpha(arrive);
            // The side toward the street, then the front.
            let (z0, z1) = (z.max(near), z + depth);
            let edge = color.with_alpha(0.8 * arrive);
            if z1 > near {
                let x = side * inner;
                let p = |z: f32, y: f32| eye.see([x, y, z]);
                let (a, b) = (p(z0, ground), p(z1, ground));
                let (d, e) = (p(z0, ground + tall), p(z1, ground + tall));
                c.quad([a, b, e, d], wall);
                rail(c, a, d, edge, thick);
                rail(c, b, e, edge, thick * 0.5);
                rail(c, d, e, edge, thick * 0.7);
            }
            let front = z > near;
            if front {
                let (a, b) = (
                    eye.see([side * inner, ground, z]),
                    eye.see([side * (inner + width), ground + tall, z]),
                );
                c.quad([(a.0, a.1), (b.0, a.1), (b.0, b.1), (a.0, b.1)], wall);
                rail(c, (b.0, a.1), b, edge, thick * 0.7);
                rail(c, (a.0, b.1), b, edge, thick * 0.7);
            }
            for s in 0..storeys {
                // From the top down, like the words of a line.
                let y = ground + tall - (s as f32 + 1.0) * storey;
                let text = bare(&words[s % words.len()].text);
                let lit = if hash(seed, n * 64 + s as u64) < 0.75 {
                    1.0
                } else {
                    0.3
                };
                let color = color.with_alpha(lit * arrive);
                let mut print = Print {
                    text,
                    face: Face::Display,
                    centre: eye.centre,
                    focal: eye.focal,
                    at: [0.0; 3],
                    right: [0.0, 0.0, 1.0],
                    up: [0.0, 1.0, 0.0],
                    size: storey,
                    fill: Fill::Fit {
                        w: depth * 0.9,
                        h: storey * 0.8,
                    },
                    color,
                    fog: color.lerp(glow, 0.7),
                    far,
                };
                if z1 > near {
                    let into = side < 0.0;
                    print.at = [
                        side * inner,
                        y + storey * 0.1,
                        if into {
                            z + depth * 0.05
                        } else {
                            z + depth * 0.95
                        },
                    ];
                    print.right[2] = if into { 1.0 } else { -1.0 };
                    c.shape(Shape::Print(print));
                }
                if front {
                    let x = if side < 0.0 { -inner - width } else { inner };
                    print.at = [x + width * 0.05, y + storey * 0.1, z];
                    print.right = [1.0, 0.0, 0.0];
                    print.fill = Fill::Fit {
                        w: width * 0.9,
                        h: storey * 0.8,
                    };
                    c.shape(Shape::Print(print));
                }
            }
        }
    }

    // The lyrics themselves over the street, on darkened air.
    let k = if c.opts.party { 1.35 } else { 1.0 };
    let rows = Rows::new(c, Face::Display, w * 0.56 * k, h * 0.42 * k, h * 0.17 * k);
    let widest = rows
        .rows
        .iter()
        .map(|(a, b)| width_em(&rows.line[*a..*b], Face::Display) * rows.size)
        .fold(0.0, f32::max);
    let y = h * 0.05;
    let tall = rows.rows.len() as f32 * rows.size * LINE_HEIGHT_EM;
    let air = BLACK.with_alpha(0.82);
    let none = Rgba::CLEAR;
    let (hw, hh, soft) = (widest / 2.0, tall / 2.0 + rows.size * 0.1, rows.size * 0.8);
    c.block(-hw, y - hh, 2.0 * hw, 2.0 * hh, air);
    for s in [-1.0f32, 1.0] {
        let (a, b) = (s * hw, s * (hw + soft));
        c.shape(Shape::Quad {
            at: [(a, y - hh), (b, y - hh), (b, y + hh), (a, y + hh)],
            colors: [air, none, none, air],
        });
    }
    let line = c.scene.line.unwrap_or(0) as usize;
    let (from, to) = word_byte_range(c.tl, line, c.word);
    let colors = [c.fg(1.0), c.accent(1.0), c.fg(0.5)];
    rows.draw(c, from, to, y, 1.0, colors);
}

/// A thin line between two points.
fn rail(c: &mut Ctx, a: (f32, f32), b: (f32, f32), color: Rgba, thick: f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy).max(1e-3);
    let (nx, ny) = (-dy / len * thick / 2.0, dx / len * thick / 2.0);
    c.quad(
        [
            (a.0 - nx, a.1 - ny),
            (b.0 - nx, b.1 - ny),
            (b.0 + nx, b.1 + ny),
            (a.0 + nx, a.1 + ny),
        ],
        color,
    );
}

// ----------------------------------------------------------------- comic page

pub(super) fn comic(c: &mut Ctx) {
    const RAYS: usize = 40;
    const SPIKES: usize = 18;
    let vp = c.vp;
    let (h, w) = (vp.height, vp.width);
    let [l, b, r, t] = c.area();
    let (bg, ink) = (c.bg(), BLACK.with_alpha(0.94));
    let still = c.opts.reduced_motion;
    // Printed dots that grow toward the bottom.
    let dark = bg.lerp(c.accent(1.0), 0.28);
    let step = (h / 22.0).max(((r - l) * (t - b) / 1_100.0).sqrt());
    let (cols, rows) = (((r - l) / step) as i32 + 2, ((t - b) / step) as i32 + 2);
    for j in 0..rows {
        for i in 0..cols {
            let x = l + (i as f32 + 0.5 * (j % 2) as f32) * step;
            let y = b + j as f32 * step;
            let k = 1.0 - (y - b) / (t - b);
            c.disc(x, y, step * (0.05 + 0.4 * k), dark, dark);
        }
    }
    // Speed lines around the burst.
    let reach = (r - l).max(t - b);
    let spin = if still { 0.0 } else { c.pos as f32 * 0.000_03 };
    let white = WHITE.with_alpha(0.55);
    for i in 0..RAYS {
        let a = (i as f32 + 0.6 * hash(7, i as u64)) / RAYS as f32 * std::f32::consts::TAU + spin;
        let thin = 0.012 + 0.02 * hash(8, i as u64);
        let at = |a: f32, k: f32| (a.cos() * k, a.sin() * k);
        let tip = (a.cos() * w * 0.3, a.sin() * h * 0.36);
        c.quad([tip, at(a - thin, reach), at(a + thin, reach), tip], white);
    }
    // A new burst for every word.
    let seed = c.tl.seed ^ (c.word as u64) ^ (u64::from(c.scene.line.unwrap_or(0)) << 12);
    let pop = c.punch(0.7);
    let y = -h * 0.03;
    let burst = |c: &mut Ctx, k: f32, color: Rgba| {
        let point = |i: usize| {
            let a = i as f32 / (2 * SPIKES) as f32 * std::f32::consts::TAU;
            let out = if i % 2 == 1 {
                0.74
            } else {
                0.96 + 0.16 * hash(seed, i as u64)
            };
            let k = k * out * pop;
            (a.cos() * w * 0.4 * k, y + a.sin() * h * 0.36 * k)
        };
        for i in 0..2 * SPIKES {
            let (p, q) = (point(i), point((i + 1) % (2 * SPIKES)));
            c.quad([(0.0, y), p, q, (0.0, y)], color);
        }
    };
    burst(c, 1.09, ink);
    let red = c.accent(1.0);
    burst(c, 1.05, red);
    burst(c, 0.88, ink);
    let paper = if bg.r + bg.g + bg.b < 1.0 {
        bg.lerp(BLACK, 0.3)
    } else {
        WHITE
    };
    burst(c, 0.85, paper);

    let word = c.active();
    let size = fit_face(word, Face::Comic, w * 0.56, h * 0.4);
    let turn = if c.word.is_multiple_of(2) {
        0.08
    } else {
        -0.05
    };
    let main = TextItem {
        scale: pop,
        rotation: turn,
        layer: 3,
        face: Face::Comic,
        ..TextItem::single(word, c.fg(1.0), 0.0, y, size)
    };
    // Ink around the letters: the same word in rings, and a drop shadow.
    let outline = if bg.r + bg.g + bg.b < 1.0 { WHITE } else { ink };
    for i in 0..12 {
        let (sin, cos) = (i as f32 / 12.0 * std::f32::consts::TAU).sin_cos();
        let d = size * 0.034;
        let drop = size * 0.02;
        let mut item = main;
        item.layer = 2;
        item.spans[0].color = outline.with_alpha(c.linger);
        item.x += cos * d + drop;
        item.y += sin * d - drop;
        c.text(item);
    }
    c.text(main);
    // Caption box with the words before this one.
    let first = c.scene.first_word as usize;
    if c.word > first {
        let line = c.scene.line.unwrap_or(0) as usize;
        let (a, _) = word_byte_range(c.tl, line, first);
        let (_, z) = word_byte_range(c.tl, line, c.word - 1);
        let text = &c.tl.lines[line].text[a..z];
        let small = fit_face(text, Face::Comic, w * 0.5, h * 0.065);
        let wide = width_em(text, Face::Comic) * small + small;
        let (x, y) = (-w * 0.45, h * 0.37);
        c.block(
            x - 5.0,
            y - small * 0.8 - 5.0,
            wide + 10.0,
            small * 1.6 + 10.0,
            ink,
        );
        c.block(x, y - small * 0.8, wide, small * 1.6, paper);
        let color = if paper == WHITE { ink } else { WHITE };
        c.text(TextItem {
            face: Face::Comic,
            ..TextItem::single(text, color, x + wide / 2.0, y, small)
        });
    }
}

// ------------------------------------------------------------ cut-out letters

pub(super) fn cut_out(c: &mut Ctx) {
    /// Ink and paper of the scraps.
    const SCRAPS: [(u32, u32); 7] = [
        (0x111111, 0xF6F3EA),
        (0xFFFFFF, 0xC8231B),
        (0x111111, 0xFFD23F),
        (0xFFFFFF, 0x1F4FD8),
        (0xFFFFFF, 0x161616),
        (0xC8231B, 0xFFFFFF),
        (0x111111, 0x9FD8C4),
    ];
    const GREYS: [(u32, u32); 4] = [
        (0x111111, 0xF6F6F6),
        (0xFFFFFF, 0x161616),
        (0x111111, 0xBDBDBD),
        (0xFFFFFF, 0x565656),
    ];
    const FACES: [Face; 8] = [
        Face::Display,
        Face::Abril,
        Face::Slab,
        Face::Typewriter,
        Face::Board,
        Face::Bowlby,
        Face::Serif,
        Face::Righteous,
    ];
    let a = c.pal.accent.0;
    let grey = a[0].abs_diff(a[1]) < 8 && a[1].abs_diff(a[2]) < 8;
    let scraps: &[(u32, u32)] = if grey { &GREYS } else { &SCRAPS };
    let vp = c.vp;
    let line = c.scene.line.unwrap_or(0) as usize;
    let rows = Rows::new(
        c,
        Face::Unbounded,
        vp.width * 0.86,
        vp.height * 0.74,
        vp.height * 0.3,
    );
    let size = rows.size * 0.86;
    let step = size * 0.92;
    let space = size * 0.36;
    let words = &c.tl.lines[line].words;
    let seed = c.tl.seed ^ ((line as u64) << 20);
    for i in 0..rows.rows.len() {
        let (from, to) = rows.rows[i];
        let text = &rows.line[from..to];
        let advance = |g: &str| if g.trim().is_empty() { space } else { step };
        let wide: f32 = text.graphemes(true).map(advance).sum();
        let mut x = -wide / 2.0;
        for (at, g) in text.grapheme_indices(true) {
            let here = x + advance(g) / 2.0;
            x += advance(g);
            if g.trim().is_empty() {
                continue;
            }
            // Which word it belongs to, and when it is glued on.
            let byte = from + at;
            let owner = (0..words.len())
                .rev()
                .find(|k| word_byte_range(c.tl, line, *k).0 <= byte)
                .unwrap_or(0);
            let (start, _) = word_byte_range(c.tl, line, owner);
            let nth = c.tl.lines[line].text[start..byte].graphemes(true).count();
            let t = c.pos as f32 - words[owner].start_ms as f32 - nth as f32 * 28.0;
            if t < 0.0 {
                continue;
            }
            let id = byte as u64 * 8;
            let rnd = |k: u64| hash(seed, id + k);
            let (ink, paper) = scraps[(byte * 3 + (rnd(0) * 2.0) as usize) % scraps.len()];
            let face = FACES[(byte * 5 + (rnd(1) * 2.0) as usize) % FACES.len()];
            let stick = if c.opts.reduced_motion {
                1.0
            } else {
                1.0 + 0.5 * (-t / 55.0).exp()
            };
            let lift = if owner == c.word { 1.08 } else { 1.0 } * stick;
            let k = size * lift;
            let y = rows.y(i) + (rnd(2) - 0.5) * size * 0.12;
            let turn = (rnd(3) - 0.5) * 0.26;
            let (sin, cos) = turn.sin_cos();
            // Four corners cut by hand.
            let corner = |sx: f32, sy: f32, n: u64| {
                let px = sx * k * (0.42 + 0.05 * rnd(n));
                let py = sy * k * (0.5 + 0.05 * rnd(n + 1));
                (here + px * cos - py * sin, y + px * sin + py * cos)
            };
            let at = [
                corner(-1.0, -1.0, 4),
                corner(1.0, -1.0, 5),
                corner(1.0, 1.0, 6),
                corner(-1.0, 1.0, 7),
            ];
            let below = k * 0.035 * stick;
            c.quad(
                at.map(|p| (p.0 + below, p.1 - below)),
                BLACK.with_alpha(0.3),
            );
            c.quad(at, Rgba::from_rgb(Rgb::hex(paper), 1.0));
            let glyph = if rnd(1) < 0.55 { capital(g) } else { g };
            let em = fit_face(glyph, face, k * 0.84, k * 0.82);
            c.text(TextItem {
                rotation: turn,
                face,
                ..TextItem::single(glyph, Rgba::from_rgb(Rgb::hex(ink), 1.0), here, y, em)
            });
        }
    }
}

// ------------------------------------------------------------ departure board

pub(super) fn board(c: &mut Ctx) {
    const LINES: usize = 5;
    let vp = c.vp;
    let columns: usize = if c.opts.party { 14 } else { 18 };
    let cell = (vp.width * 0.94 / columns as f32).min(vp.height * 0.92 / LINES as f32 / 1.85);
    let (tall, gap) = (cell * 1.72, cell * 0.13);
    let line = c.scene.line.unwrap_or(0) as usize;
    let words = &c.tl.lines[line].words;
    let (bg, still) = (c.bg(), c.opts.reduced_motion);

    // Break the phrase into rows of whole words where they fit.
    let mut rows: Vec<Vec<(usize, usize, &str)>> = vec![Vec::new()];
    for (i, word) in words
        .iter()
        .enumerate()
        .take(c.scene.end_word as usize)
        .skip(c.scene.first_word as usize)
    {
        let letters: Vec<&str> = word.text.graphemes(true).collect();
        let row = rows.last_mut().expect("one row");
        let space = usize::from(!row.is_empty() && !word.glued);
        if !row.is_empty() && row.len() + space + letters.len() > columns {
            rows.push(Vec::new());
        } else if space > 0 {
            row.push((i, usize::MAX, ""));
        }
        for (n, g) in letters.into_iter().enumerate() {
            if rows.last().is_some_and(|r| r.len() == columns) {
                rows.push(Vec::new());
            }
            rows.last_mut().expect("one row").push((i, n, g));
        }
    }
    rows.truncate(LINES);
    let top = (LINES - rows.len()) / 2;
    let (upper, lower) = (bg.lerp(WHITE, 0.1), bg.lerp(WHITE, 0.06));
    let left = -(columns as f32) * cell / 2.0;
    for j in 0..LINES {
        let y = ((LINES as f32 - 1.0) / 2.0 - j as f32) * (tall + gap);
        let row = j.checked_sub(top).and_then(|r| rows.get(r));
        let start = row.map_or(0, |r| (columns - r.len()) / 2);
        for i in 0..columns {
            let x = left + i as f32 * cell;
            let (inner, half) = (cell * 0.92, tall / 2.0);
            c.block(x + cell * 0.04, y, inner, half, upper);
            c.block(x + cell * 0.04, y - half, inner, half, lower);
            let Some((w, n, g)) = row.and_then(|r| r.get(i.checked_sub(start)?)).copied() else {
                continue;
            };
            if n == usize::MAX {
                continue;
            }
            // A few wrong letters go by before the right one falls into place.
            let t = c.pos as f32 - words[w].start_ms as f32;
            let settle = if still { 0.0 } else { 40.0 + n as f32 * 32.0 };
            let (text, color) = if t >= settle {
                let sung = if w == c.word {
                    c.accent(1.0)
                } else {
                    c.fg(0.95)
                };
                (capital(g), sung)
            } else if t > settle - 190.0 && !still {
                let turn = (c.pos / 45) + (i * 7 + j * 3) as u64;
                const LETTERS: &str = "BKXQWZNEHTRSAMDO";
                let k = (turn % LETTERS.len() as u64) as usize;
                (&LETTERS[k..=k], c.fg(0.45))
            } else {
                continue;
            };
            let size = if text.contains(is_wide) {
                cell * 0.82
            } else {
                tall * 0.9
            };
            c.text(TextItem {
                face: Face::Board,
                ..TextItem::single(text, color, x + cell / 2.0, y, size)
            });
        }
        // The hinge, over the letters.
        let hinge = bg.lerp(BLACK, 0.5);
        c.out.front.push(Shape::Quad {
            at: [
                (left, y - tall * 0.012),
                (-left, y - tall * 0.012),
                (-left, y + tall * 0.012),
                (left, y + tall * 0.012),
            ],
            colors: [hinge; 4],
        });
    }
}

// --------------------------------------------------------------------- arcade

pub(super) fn arcade(c: &mut Ctx) {
    let vp = c.vp;
    let (h, w) = (vp.height, vp.width);
    let [l, b, r, t] = c.area();
    // Everything sits on a grid of large pixels.
    let u = h / 90.0;
    let snap = |v: f32| (v / u).round() * u;
    let seed = c.tl.seed;
    let clock = if c.opts.reduced_motion {
        0.0
    } else {
        c.pos as f32
    };
    let (bg, fg, accent) = (c.bg(), c.fg(1.0), c.accent(1.0));
    for i in 0..110u64 {
        let (x, y) = (
            snap(l + hash(seed, i) * (r - l)),
            snap(t - hash(seed, i + 500) * (t + h * 0.15)),
        );
        let twinkle = ((clock / 700.0 + hash(seed, i + 900) * 9.0) as u64).is_multiple_of(5);
        let color = [WHITE, fg, accent][(i % 3) as usize];
        let size = if i % 5 == 0 { u * 1.4 } else { u * 0.7 };
        c.block(
            x,
            y,
            size,
            size,
            color.with_alpha(if twinkle { 0.25 } else { 0.8 }),
        );
    }
    // Two rows of towers at different speeds, then the ground.
    let ground = snap(-h * 0.29);
    let tower = u * 7.0;
    let count = ((r - l) / tower) as i64 + 2;
    for (layer, speed, shade, base) in [(0u64, 0.004, 0.16, 9.0), (1, 0.009, 0.3, 4.0)] {
        let shift = clock * speed * u;
        let first = (shift / tower).floor() as i64;
        for k in 0..count.min(130) {
            let id = (first + k) as u64 * 2 + layer;
            let x = l + k as f32 * tower - (shift - first as f32 * tower);
            let floors = (base + hash(seed, id + 40_000) * 11.0).floor();
            let color = bg.lerp(accent.lerp(fg, 0.3), shade);
            c.block(snap(x), ground, tower + u * 0.05, floors * u * 1.9, color);
            if layer == 1 {
                for f in 0..floors as u64 {
                    if hash(seed, id * 64 + f) < 0.3 {
                        let y = ground + (f as f32 * 1.9 + 0.5) * u;
                        let window = accent.lerp(WHITE, 0.4).with_alpha(0.75);
                        c.block(snap(x) + u * 2.0, y, u, u, window);
                    }
                }
            }
        }
    }
    let brick = u * 8.0;
    let shift = (clock * 0.02 * u).rem_euclid(brick);
    let clay = accent.lerp(BLACK, 0.35);
    c.block(l, b, r - l, ground - b, accent.lerp(BLACK, 0.68));
    for k in 0..((r - l) / brick) as i32 + 2 {
        let x = l + k as f32 * brick - shift;
        c.block(x, ground - brick, brick - u * 0.6, brick, clay);
        c.block(x, ground - u, brick - u * 0.6, u, accent.lerp(WHITE, 0.25));
    }
    // Coins on both sides, collected one per word.
    let gold = |k: f32| accent.lerp(WHITE, k);
    let spin = ((clock / 160.0) as u32 % 4) as f32;
    for side in [-1.0f32, 1.0] {
        let wide = [3.0, 2.0, 1.0, 2.0][spin as usize] * u;
        let x = side * w * 0.4;
        c.block(x - wide, ground + u * 3.0, wide * 2.0, u * 8.0, gold(0.35));
        c.block(
            x - wide * 0.5,
            ground + u * 4.0,
            wide * 0.5,
            u * 6.0,
            gold(0.8),
        );
    }

    // The word hops when it is sung.
    let word = c.active();
    let size = fit_face(word, Face::Pixel, w * 0.8, h * 0.27);
    let hop = if c.opts.reduced_motion {
        0.0
    } else {
        snap((clamp01(c.word_t / 260.0) * std::f32::consts::PI).sin() * h * 0.05)
    };
    let y = h * 0.02 + hop;
    let side = accent.lerp(BLACK, 0.5);
    let depth = (size * 0.03).max(1.0);
    for k in (1..=5).rev() {
        let d = k as f32 * depth;
        c.text(TextItem {
            layer: 1,
            face: Face::Pixel,
            ..TextItem::single(word, side, d, y - d, size)
        });
    }
    c.text(TextItem {
        layer: 3,
        face: Face::Pixel,
        ..TextItem::single(word, c.accent(1.0), 0.0, y, size)
    });
    let words = c.scene.first_word as usize..c.scene.end_word as usize;
    c.phrase(words, h * 0.29, h * 0.045, Face::Pixel);
    // Score line: the song, and how many words were sung.
    let small = h * 0.027;
    let title: &str = &c.tl.title;
    let size = fit_face(title, Face::Pixel, w * 0.6, small);
    let x = -w * 0.46 + width_em(title, Face::Pixel) * size / 2.0;
    c.text(TextItem {
        face: Face::Pixel,
        ..TextItem::single(title, c.fg(0.85), x, h * 0.44, size)
    });
    let line = c.scene.line.unwrap_or(0) as usize;
    let sung: usize = c.tl.lines[..line].iter().map(|l| l.words.len()).sum();
    let mut score = (sung + c.word + 1) as u32;
    let mut x = w * 0.46 - small / 2.0;
    for _ in 0..4 {
        c.text(TextItem {
            face: Face::Pixel,
            ..TextItem::single(digit(score), c.accent(1.0), x, h * 0.44, small)
        });
        score /= 10;
        x -= small;
    }
}

// --------------------------------------------------------------------- ending

/// Shortest closing scene with time for the words to come together.
const MOSAIC_MS: u64 = 3_000;

/// The song's own words fly in and form its cover. A Spotify cover must not
/// be altered: there the words only bring its place, and then the cover
/// itself appears. Returns false when there is no time for it.
pub(super) fn mosaic<'a>(c: &mut Ctx<'a>) -> bool {
    const ROWS: usize = 26;
    let length = c.scene.end_ms - c.scene.start_ms;
    if length < MOSAIC_MS || !c.tl.lyrics_available {
        return false;
    }
    let vp = c.vp;
    let t = c.pos.saturating_sub(c.scene.start_ms) as f32;
    let fly = (length as f32 * 0.45).min(3_200.0);
    // Dark, so that the colours of the picture count.
    let night = INK.lerp(c.bg(), 0.12);
    c.out.background = c.out.background.lerp(night, smoothstep(t / 700.0));

    let beside = vp.width > vp.height * 1.25;
    let side = if beside {
        (vp.height * 0.72).min(vp.width * 0.44)
    } else {
        (vp.height * 0.5).min(vp.width * 0.8)
    };
    let (cx, cy) = if beside {
        (-vp.width * 0.21, 0.0)
    } else {
        (0.0, vp.height * 0.14)
    };
    let art = c.opts.cover;
    let aspect = art.map_or(1.0, |a| a.aspect.clamp(0.2, 5.0));
    let (w, h) = (side * aspect.min(1.0), side / aspect.max(1.0));
    let whole = art.is_some_and(|a| a.untouched);
    let leave = if whole {
        1.0 - smoothstep((t - fly * 0.8) / 700.0)
    } else {
        1.0
    };

    let words: Vec<&'a str> =
        c.tl.lines
            .iter()
            .flat_map(|l| l.words.iter().map(|w| w.text.as_str()))
            .collect();
    // Letters of a row: as many as keep their shape.
    let row_h = h / ROWS as f32;
    let em = row_h * 1.2;
    let (warm, cool) = (c.accent(1.0), c.fg(1.0));
    let reach = vp.width.max(vp.height) * 0.75;
    let still = c.opts.reduced_motion;
    let mut next = 0usize;
    let mut id = 0u64;
    for r in 0..ROWS {
        let mut row = Vec::new();
        let mut used = 0.0;
        while used < w && row.len() < 40 {
            let text = words[next % words.len()];
            next += 1;
            let wide = (width_em(text, Face::Display) + 0.18) * em;
            row.push((text, wide));
            used += wide;
        }
        let k = w / used;
        let mut x = 0.0;
        for (text, wide) in row {
            let wide = wide * k;
            let (hx, hy) = (
                cx - w / 2.0 + x + wide / 2.0,
                cy + h / 2.0 - row_h * (r as f32 + 0.5),
            );
            let place = [
                x / w,
                1.0 - (r as f32 + 1.0) / ROWS as f32,
                (x + wide) / w,
                1.0 - r as f32 / ROWS as f32,
            ];
            x += wide;
            id += 1;
            let rnd = |n: u64| hash(c.tl.seed, id * 8 + n);
            let p = clamp01((t - rnd(0) * fly * 0.55) / (fly * 0.45));
            if p <= 0.0 || leave <= 0.0 {
                continue;
            }
            let e = ease_out_cubic(p);
            let a = smoothstep(p * 3.0) * leave;
            let (px, py, scale, rotation) = if still {
                (hx, hy, 1.0, 0.0)
            } else {
                // From a wide circle, turning in.
                let angle = rnd(1) * std::f32::consts::TAU + (1.0 - e) * 1.6;
                let far = reach * (0.45 + 0.55 * rnd(2)) * (1.0 - e);
                (
                    hx + angle.cos() * far,
                    hy + angle.sin() * far * 0.7,
                    1.0 + 3.2 * (1.0 - e) * rnd(3),
                    (1.0 - e) * (rnd(4) - 0.5) * 3.0,
                )
            };
            c.shape(Shape::Tile(Tile {
                text,
                x: px,
                y: py,
                w: wide,
                h: row_h,
                scale,
                rotation,
                place,
                colors: [cool.with_alpha(a), warm.with_alpha(a)],
                sampled: art.is_some() && !whole,
            }));
        }
    }
    if let Some(art) = art.filter(|_| whole) {
        c.out.cover = Some(RectItem {
            x: cx,
            y: cy,
            w,
            h,
            color: WHITE.with_alpha(art.alpha * smoothstep((t - fly * 0.7) / 800.0)),
        });
    }

    // Title and artists, once the picture is there.
    let a = smoothstep((t - fly * 0.75) / 700.0);
    let title: &'a str = &c.tl.title;
    let artists: &'a str = &c.tl.artists;
    let (x, y, room) = if beside {
        (vp.width * 0.245, vp.height * 0.03, vp.width * 0.42)
    } else {
        (0.0, -vp.height * 0.2, vp.width * 0.86)
    };
    let (rows, size) = balanced_rows(
        title,
        Face::Display,
        room,
        vp.height * 0.34,
        vp.height * 0.12,
    );
    let lead = size * LINE_HEIGHT_EM;
    let n = rows.len() as f32;
    let white = Rgba::from_rgb(Rgb::hex(0xF7F5F0), a);
    for (i, row) in rows.into_iter().enumerate() {
        let y = y + ((n - 1.0) / 2.0 - i as f32) * lead;
        c.text(TextItem::single(row, white, x, y, size));
    }
    if !artists.is_empty() {
        let small = fit_size(artists, room, vp.height * 0.045);
        let y = y - n / 2.0 * lead - small;
        c.text(TextItem::single(
            artists,
            white.with_alpha(0.7),
            x,
            y,
            small,
        ));
    }
    true
}

// ---------------------------------------------------------- into the next song

/// How long before the end of a song its last word turns into the first word
/// of the next one.
pub const HANDOFF_MS: u64 = 2_600;
/// How long that word stays after the next song has started.
pub const ARRIVAL_MS: u64 = 900;

/// Whether `a` can lead into `b`: both have lyrics, and `a` ends with a rest
/// that is long enough.
pub fn can_hand_off(a: &Timeline, b: &Timeline) -> bool {
    let rest = a
        .scenes
        .last()
        .is_some_and(|s| s.effect == Effect::Outro && s.end_ms - s.start_ms >= HANDOFF_MS);
    rest && a.lyrics_available && b.lyrics_available && a.track_key != b.track_key
}

fn last_word(tl: &Timeline) -> &str {
    let w = tl.lines.last().and_then(|l| l.words.last());
    w.map_or("", |w| bare(&w.text))
}

fn first_word(tl: &Timeline) -> &str {
    let w = tl.lines.first().and_then(|l| l.words.first());
    w.map_or("", |w| bare(&w.text))
}

/// `live`, the closing scene of `a`, giving way to the word that turns into
/// the first word of `b`. `centre` is the middle of the display it is on and
/// `area` the whole canvas.
#[allow(clippy::too_many_arguments)]
pub fn hand_off<'a>(
    mut live: Frame<'a>,
    a: &'a Timeline,
    b: &'a Timeline,
    lyric_pos_ms: u64,
    vp: Viewport,
    centre: (f32, f32),
    area: [f32; 4],
    opts: ComposeOptions,
) -> Frame<'a> {
    let start = a.duration_ms.saturating_sub(HANDOFF_MS);
    if lyric_pos_ms < start {
        return live;
    }
    let p = clamp01((lyric_pos_ms - start) as f32 / HANDOFF_MS as f32);
    let ground =
        |tl: &Timeline, s: usize| tl.scenes.get(s).map_or(a.scenes[0].palette, |s| s.palette);
    let (old, new) = (ground(a, a.scenes.len() - 1), ground(b, 0));
    let enter = smoothstep(p / 0.16);
    live.fade(1.0 - smoothstep(p / 0.1));
    let from = Rgba::from_rgb(old.background, 1.0);
    live.background = live.background.lerp(from, enter);
    live.paper *= 1.0 - enter;
    let (from_word, to_word) = (last_word(a), first_word(b));
    let fit = |w: &str| fit_size(w, vp.width * 0.72, vp.height * 0.38);
    live.front.push(Shape::Swap(Swap {
        from: from_word,
        to: to_word,
        face: opts.lettering.face(),
        x: centre.0,
        y: centre.1,
        sizes: [fit(from_word), fit(to_word)].map(|s| s * opts.lettering.face().relative()),
        letters: clamp01((p - 0.36) / 0.4),
        wipe: smoothstep((p - 0.38) / 0.36),
        colors: [
            Rgba::from_rgb(old.foreground, enter),
            Rgba::from_rgb(new.foreground, 1.0),
        ],
        ground: Rgba::from_rgb(new.background, 1.0),
        area,
        still: opts.reduced_motion,
    }));
    live
}

/// The start of `b` right after [`hand_off`]: its first word is still there
/// and leaves as the title comes.
pub fn arrive<'a>(
    mut live: Frame<'a>,
    b: &'a Timeline,
    lyric_pos_ms: u64,
    vp: Viewport,
    centre: (f32, f32),
    area: [f32; 4],
    opts: ComposeOptions,
) -> Frame<'a> {
    if lyric_pos_ms >= ARRIVAL_MS || b.scenes[0].effect != Effect::Title {
        return live;
    }
    let pal = b.scenes[0].palette;
    let ground = Rgba::from_rgb(pal.background, 1.0);
    live.background = ground;
    let word = first_word(b);
    let a = 1.0 - smoothstep(lyric_pos_ms as f32 / 450.0);
    let size = fit_size(word, vp.width * 0.72, vp.height * 0.38) * opts.lettering.face().relative();
    let color = Rgba::from_rgb(pal.foreground, a);
    live.front.push(Shape::Swap(Swap {
        from: word,
        to: word,
        face: opts.lettering.face(),
        x: centre.0,
        y: centre.1,
        sizes: [size; 2],
        letters: 1.0,
        wipe: 0.0,
        colors: [color; 2],
        ground,
        area,
        still: true,
    }));
    live
}
