//! Palettes from an album cover: its main colours, adjusted to be readable.

use crate::timeline::{Effect, Palette, Rgb};

const WHITE: Rgb = Rgb::hex(0xF7F5F0);
const INK: Rgb = Rgb::hex(0x101010);
/// WCAG AA for text.
const TEXT_CONTRAST: f32 = 4.5;
const ACCENT_CONTRAST: f32 = 3.0;

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    Rgb(std::array::from_fn(|i| {
        (f32::from(a.0[i]) * (1.0 - t) + f32::from(b.0[i]) * t).round() as u8
    }))
}

fn distance(a: Rgb, b: Rgb) -> u32 {
    (0..3)
        .map(|i| u32::from(a.0[i].abs_diff(b.0[i])).pow(2))
        .sum()
}

fn saturation(c: Rgb) -> f32 {
    let (max, min) = (c.0.iter().max().unwrap(), c.0.iter().min().unwrap());
    f32::from(max - min) / f32::from(*max).max(1.0)
}

/// `c` moved toward white or ink until it reads on `background`.
fn readable(c: Rgb, background: Rgb, contrast: f32) -> Rgb {
    let end = if WHITE.contrast(background) >= INK.contrast(background) {
        WHITE
    } else {
        INK
    };
    (0..=10)
        .map(|i| mix(c, end, i as f32 / 10.0))
        .find(|c| c.contrast(background) >= contrast)
        .unwrap_or(end)
}

/// `p` for the second singer of a duet, or a later one: the same background
/// with text in a colour of their own.
pub(crate) fn singer(p: Palette, voice: u8, effect: Effect, mono: bool) -> Palette {
    const HUES: [Rgb; 5] = [
        Rgb::hex(0xFF7AB8), // pink
        Rgb::hex(0x4FD8FF), // blue
        Rgb::hex(0xFFB03A), // orange
        Rgb::hex(0x8CF07A), // green
        Rgb::hex(0xB99BFF), // violet
    ];
    let nth = usize::from(voice.saturating_sub(2));
    // A highlighter needs contrast with the ink on it, not with the paper.
    let marker = effect == Effect::MatchCut;
    let wanted = |c: Rgb| {
        if marker {
            c
        } else {
            readable(c, p.background, TEXT_CONTRAST)
        }
    };
    let hue = if mono {
        readable(
            mix(p.foreground, p.background, 0.45),
            p.background,
            TEXT_CONTRAST,
        )
    } else {
        // Clear of the colours the first singer has here.
        let free: Vec<Rgb> = HUES
            .into_iter()
            .map(wanted)
            .filter(|c| {
                [p.foreground, p.accent]
                    .iter()
                    .all(|o| distance(*o, *c) > 90 * 90)
            })
            .collect();
        match free.len() {
            0 => wanted(HUES[nth % HUES.len()]),
            n => free[nth % n],
        }
    };
    let tint = readable(mix(hue, WHITE, 0.75), p.background, TEXT_CONTRAST);
    let (foreground, accent) = match effect {
        Effect::MatchCut => (p.foreground, hue),
        Effect::Neon => (tint, hue), // the tube has the colour, its core is pale
        _ => (hue, tint),
    };
    Palette {
        foreground,
        accent,
        ..p
    }
}

/// The most common clearly different colours, strongest first.
fn main_colours(pixels: &[[u8; 3]]) -> Vec<Rgb> {
    // Average the pixels of each cell of a 16×16×16 colour cube.
    let mut cells = std::collections::BTreeMap::<[u8; 3], (u32, [u32; 3])>::new();
    for p in pixels {
        let (n, sum) = cells.entry(p.map(|c| c >> 4)).or_default();
        *n += 1;
        (0..3).for_each(|i| sum[i] += u32::from(p[i]));
    }
    let mut found: Vec<(f32, Rgb)> = cells
        .into_values()
        .map(|(n, sum)| {
            let c = Rgb(sum.map(|s| (s / n) as u8));
            // A small area of strong colour defines a cover more than its size says.
            (n as f32 * (0.35 + saturation(c)), c)
        })
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.0.cmp(&b.1.0)));
    let mut out: Vec<Rgb> = Vec::new();
    for (_, c) in found {
        if out.iter().all(|o| distance(*o, c) > 60 * 60) {
            out.push(c);
        }
        if out.len() == 5 {
            break;
        }
    }
    out
}

/// Three or more palettes in the colours of a cover, or `None` for no image.
pub fn palettes(pixels: &[[u8; 3]]) -> Option<Vec<Palette>> {
    let colours = main_colours(pixels);
    let first = *colours.first()?;
    // One-colour covers still give a dark, a full and a light version.
    let grounds = [first, mix(first, INK, 0.8), mix(first, WHITE, 0.82)]
        .into_iter()
        .chain(colours[1..].iter().copied());
    let mut out: Vec<Palette> = Vec::new();
    for background in grounds {
        if out
            .iter()
            .any(|p| distance(p.background, background) < 40 * 40)
        {
            continue;
        }
        let far = |min: f32| {
            colours
                .iter()
                .filter(|c| distance(**c, background) > 60 * 60)
                .max_by(|a, b| {
                    let score = |c: Rgb| saturation(c) + (c.contrast(background) / min).min(1.0);
                    score(**a).total_cmp(&score(**b))
                })
                .copied()
        };
        let foreground = readable(
            mix(first, WHITE, 0.75),
            background,
            TEXT_CONTRAST.max(WHITE.contrast(background).min(7.0)),
        );
        let accent = readable(
            far(ACCENT_CONTRAST).unwrap_or(first),
            background,
            ACCENT_CONTRAST,
        );
        out.push(Palette {
            foreground,
            background,
            accent,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_give_readable_palettes_in_their_colours() {
        assert!(palettes(&[]).is_none());
        let solid = |c: u32, n: usize| vec![Rgb::hex(c).0; n];
        let covers = [
            solid(0x808080, 64),
            solid(0x000000, 64),
            solid(0xFFFFFF, 64),
            [
                solid(0x1030C0, 700),
                solid(0xF08020, 200),
                solid(0xFFFFFF, 100),
            ]
            .concat(),
            (0..4096u32)
                .map(|i| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8])
                .collect(),
        ];
        for pixels in &covers {
            let p = palettes(pixels).unwrap();
            assert!(p.len() >= 2, "{p:?}");
            for p in &p {
                assert!(
                    p.foreground.contrast(p.background) >= TEXT_CONTRAST,
                    "{p:?}"
                );
                assert!(p.accent.contrast(p.background) >= ACCENT_CONTRAST, "{p:?}");
            }
        }
        let blue = palettes(&covers[3]).unwrap()[0];
        assert_eq!(blue.background, Rgb::hex(0x1030C0));
        assert!(
            blue.accent.0[0] > blue.accent.0[2],
            "orange accent: {blue:?}"
        );
    }
}
