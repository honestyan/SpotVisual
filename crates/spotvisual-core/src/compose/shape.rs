//! Filled shapes and letters as outlines, for what sprites and ordinary text
//! cannot do: walls in space, bursts, flames, letters that move on their own.
//! The renderer turns them into triangles; it knows the exact letter forms.

use super::{Face, Rgba};
use crate::picture::Picture;

/// A shape in logical pixels like [`super::TextItem`]. Later ones cover
/// earlier ones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape<'a> {
    /// Corners in order around it, a colour for each.
    Quad {
        at: [(f32, f32); 4],
        colors: [Rgba; 4],
    },
    /// Soft from the centre to the rim, or plain when both are the same.
    Disc {
        x: f32,
        y: f32,
        r: f32,
        core: Rgba,
        rim: Rgba,
    },
    Print(Print<'a>),
    Tile(Tile<'a>),
    Act(Act<'a>),
    Swap(Swap<'a>),
}

/// How text fills its strip of a wall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    /// Again and again over this length, moved back by `phase`.
    Repeat { span: f32, phase: f32 },
    /// Once, as large as fits, in the middle of this box.
    Fit { w: f32, h: f32 },
}

/// Text on a flat wall in space, seen by a camera at the origin that looks
/// along +z. The renderer leaves out what is behind the camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Print<'a> {
    pub text: &'a str,
    pub face: Face,
    /// Where the line of sight meets the screen.
    pub centre: (f32, f32),
    pub focal: f32,
    /// Lower left corner of the strip, and unit vectors along and up it.
    pub at: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    /// Font size, for repeated text.
    pub size: f32,
    pub fill: Fill,
    pub color: Rgba,
    /// Colour of the distance, reached at `far`.
    pub fog: Rgba,
    pub far: f32,
}

/// A word of the picture that the ending puts together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile<'a> {
    pub text: &'a str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub scale: f32,
    pub rotation: f32,
    /// Its place in the picture, 0..1 from the lower left corner.
    pub place: [f32; 4],
    /// Colours for songs without a cover to take them from: top and bottom.
    pub colors: [Rgba; 2],
    /// Take the colours from the cover.
    pub sampled: bool,
}

/// A word that acts out its meaning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Act<'a> {
    pub picture: Picture,
    pub text: &'a str,
    pub face: Face,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// ms since the word was sung; negative before.
    pub t: f32,
    /// Playback position in ms, for what goes on all the time.
    pub clock: f32,
    pub seed: u64,
    pub color: Rgba,
    pub accent: Rgba,
    /// The whole canvas: left, bottom, right, top.
    pub area: [f32; 4],
    /// Bottom of the display with the word, for letters to land on.
    pub floor: f32,
    /// No motion.
    pub still: bool,
}

/// The last word of a song that turns into the first word of the next one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swap<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub face: Face,
    pub x: f32,
    pub y: f32,
    pub sizes: [f32; 2],
    /// 0..1 for the letters and for the colour that comes from the right.
    pub letters: f32,
    pub wipe: f32,
    pub colors: [Rgba; 2],
    /// Background of the new song, over `area`.
    pub ground: Rgba,
    pub area: [f32; 4],
    pub still: bool,
}

impl Shape<'_> {
    pub(super) fn fade(&mut self, k: f32) {
        let each = |c: &mut Rgba| c.a *= k;
        match self {
            Shape::Quad { colors, .. } => colors.iter_mut().for_each(each),
            Shape::Disc { core, rim, .. } => [core, rim].into_iter().for_each(each),
            Shape::Print(p) => [&mut p.color, &mut p.fog].into_iter().for_each(each),
            Shape::Tile(t) => t.colors.iter_mut().for_each(each),
            Shape::Act(a) => [&mut a.color, &mut a.accent].into_iter().for_each(each),
            Shape::Swap(s) => s.colors.iter_mut().chain([&mut s.ground]).for_each(each),
        }
    }

    pub(super) fn shift(&mut self, dx: f32, dy: f32) {
        let area = |a: &mut [f32; 4]| {
            *a = [a[0] + dx, a[1] + dy, a[2] + dx, a[3] + dy];
        };
        match self {
            Shape::Quad { at, .. } => at.iter_mut().for_each(|p| {
                p.0 += dx;
                p.1 += dy;
            }),
            Shape::Disc { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Shape::Print(p) => {
                p.centre.0 += dx;
                p.centre.1 += dy;
            }
            Shape::Tile(t) => {
                t.x += dx;
                t.y += dy;
            }
            Shape::Act(a) => {
                a.x += dx;
                a.y += dy;
                a.floor += dy;
                area(&mut a.area);
            }
            Shape::Swap(s) => {
                s.x += dx;
                s.y += dy;
                area(&mut s.area);
            }
        }
    }
}

/// Letters two words have in common, in order: (index in `a`, index in `b`).
/// They stay on screen while the others change.
pub fn shared_letters(a: &[char], b: &[char]) -> Vec<(usize, usize)> {
    let same = |x: char, y: char| x.to_lowercase().eq(y.to_lowercase());
    let (n, m) = (a.len(), b.len());
    // Longest common subsequence, from the end.
    let mut best = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            best[i][j] = if same(a[i], b[j]) {
                best[i + 1][j + 1] + 1
            } else {
                best[i + 1][j].max(best[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n && j < m {
        if same(a[i], b[j]) && best[i][j] == best[i + 1][j + 1] + 1 {
            out.push((i, j));
            (i, j) = (i + 1, j + 1);
        } else if best[i + 1][j] >= best[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_letters_stay_in_order() {
        let of = |a: &str, b: &str| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            shared_letters(&a, &b)
        };
        assert_eq!(of("LIGHT", "Night"), [(1, 1), (2, 2), (3, 3), (4, 4)]);
        assert_eq!(of("home", "me"), [(2, 0), (3, 1)]);
        assert!(of("sky", "").is_empty());
        assert!(of("abc", "xyz").is_empty());
        for (a, b) in [("tomorrow", "moonlight"), ("aaaa", "aa")] {
            let s = of(a, b);
            assert!(s.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        }
    }
}
