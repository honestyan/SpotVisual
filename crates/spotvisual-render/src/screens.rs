//! Which monitors to use, where they stand and how large they draw: the
//! user's arrangement, with the detected one as the starting point.

use bevy::prelude::*;
use bevy::window::Monitor;
use spotvisual_core::topology::{DisplaySpec, GlobalRect, Rotation, ScreenSetup, place, separate};

pub(crate) const MIN_SCALE: f32 = 0.5;
pub(crate) const MAX_SCALE: f32 = 4.0;
/// Edges this close (canvas px) line up when a screen is dropped.
const SNAP: f32 = 60.0;

/// An attached monitor with its arrangement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Screen {
    /// Physical size in pixels.
    pub size: (f32, f32),
    pub setup: ScreenSetup,
}

impl Screen {
    pub fn bounds(&self) -> GlobalRect {
        GlobalRect {
            x: self.setup.x,
            y: self.setup.y,
            w: self.size.0 / self.setup.scale,
            h: self.size.1 / self.setup.scale,
        }
    }
}

/// Monitors in a stable order, arranged as saved in `setups` or as detected.
pub(crate) fn arrange(monitors: &[Monitor], setups: &[ScreenSetup]) -> Vec<Screen> {
    let mut screens: Vec<Screen> = monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            // The connector name (DP-1) survives restarts, the order does not.
            let name = m
                .name
                .clone()
                .unwrap_or_else(|| format!("Screen {}", i + 1));
            let detected = m.scale_factor.max(0.1) as f32;
            let setup = setups.iter().find(|s| s.name == name).cloned();
            Screen {
                size: (m.physical_width as f32, m.physical_height as f32),
                setup: setup.unwrap_or(ScreenSetup {
                    name,
                    on: true,
                    x: m.physical_position.x as f32 / detected,
                    y: m.physical_position.y as f32 / detected,
                    scale: detected,
                }),
            }
        })
        .collect();
    for s in &mut screens {
        s.setup.scale = s.setup.scale.clamp(MIN_SCALE, MAX_SCALE);
    }
    let bounds: Vec<GlobalRect> = screens.iter().map(Screen::bounds).collect();
    for (s, b) in screens.iter_mut().zip(separate(&bounds)) {
        (s.setup.x, s.setup.y) = (b.x, b.y);
    }
    if screens.iter().all(|s| !s.setup.on) {
        screens.iter_mut().for_each(|s| s.setup.on = true);
    }
    screens
}

/// Move screen `i` to a free spot at or near where it is now.
pub(crate) fn settle(screens: &mut [Screen], i: usize, snap: bool) {
    let others: Vec<GlobalRect> = screens
        .iter()
        .enumerate()
        .filter(|(k, _)| *k != i)
        .map(|(_, s)| s.bounds())
        .collect();
    let b = place(screens[i].bounds(), &others, if snap { SNAP } else { 0.0 });
    (screens[i].setup.x, screens[i].setup.y) = (b.x, b.y);
}

/// Shared-canvas display of a stage.
pub(crate) fn spec(stage: usize, s: &Screen) -> DisplaySpec {
    DisplaySpec {
        id: format!("{stage}:{}", s.setup.name),
        bounds: s.bounds(),
        scale: s.setup.scale,
        rotation: Rotation::Normal,
    }
}

/// How the arrangement is drawn in a box: canvas origin and px per canvas px.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct MapView {
    pub origin: Vec2,
    pub k: f32,
}

impl MapView {
    /// Everything fits centred in `size`, with a margin to drag into.
    pub fn fit(screens: &[Screen], size: Vec2) -> Self {
        let (mut min, mut max) = (Vec2::INFINITY, Vec2::NEG_INFINITY);
        for b in screens.iter().map(Screen::bounds) {
            min = min.min(Vec2::new(b.x, b.y));
            max = max.max(Vec2::new(b.right(), b.bottom()));
        }
        // No size yet, or the map is hidden.
        if screens.is_empty() || size.min_element() <= 0.0 {
            return Self::default();
        }
        let span = (max - min).max(Vec2::ONE);
        let k = (size * 0.86 / span).min_element();
        Self {
            origin: (min + max) / 2.0 - size / k / 2.0,
            k,
        }
    }

    pub fn rect(&self, b: GlobalRect) -> (Vec2, Vec2) {
        (
            (Vec2::new(b.x, b.y) - self.origin) * self.k,
            Vec2::new(b.w, b.h) * self.k,
        )
    }
}

#[cfg(test)]
pub(crate) fn monitor(name: &str, size: (u32, u32), at: (i32, i32), scale: f64) -> Monitor {
    Monitor {
        name: Some(name.into()),
        physical_width: size.0,
        physical_height: size.1,
        physical_position: IVec2::new(at.0, at.1),
        refresh_rate_millihertz: None,
        scale_factor: scale,
        video_modes: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_arrangement_wins_and_detected_fills_in() {
        let mons = [
            monitor("DP-1", (2560, 1080), (0, 0), 1.0),
            monitor("eDP-1", (3840, 2400), (0, 1080), 2.0),
        ];
        let detected = arrange(&mons, &[]);
        assert_eq!(detected[1].bounds().w, 1920.0);
        assert!(detected.iter().all(|s| s.setup.on));
        // The laptop at 150 % left of the monitor, which is off.
        let saved = [
            ScreenSetup {
                name: "eDP-1".into(),
                on: true,
                x: -2_560.0,
                y: 0.0,
                scale: 1.5,
            },
            ScreenSetup {
                on: false,
                ..detected[0].setup.clone()
            },
            ScreenSetup {
                name: "HDMI-9".into(), // unplugged
                ..detected[0].setup.clone()
            },
        ];
        let s = arrange(&mons, &saved);
        assert_eq!(s.len(), 2);
        assert!(!s[0].setup.on && s[1].setup.on);
        assert_eq!((s[1].bounds().x, s[1].bounds().w), (-2_560.0, 2_560.0));
        // Never a dark room: all off counts as all on.
        let off = s.iter().map(|s| ScreenSetup {
            on: false,
            ..s.setup.clone()
        });
        assert!(
            arrange(&mons, &off.collect::<Vec<_>>())
                .iter()
                .all(|s| s.setup.on)
        );
    }

    #[test]
    fn dropped_screens_line_up_and_fit_the_map() {
        let mons = [
            monitor("a", (2560, 1080), (0, 0), 1.0),
            monitor("b", (1920, 1200), (320, 1080), 1.0),
        ];
        let mut s = arrange(&mons, &[]);
        (s[1].setup.x, s[1].setup.y) = (2_530.0, 25.0);
        settle(&mut s, 1, true);
        assert_eq!((s[1].setup.x, s[1].setup.y), (2_560.0, 0.0));
        let (at, dim) = MapView::fit(&s, Vec2::ZERO).rect(s[0].bounds());
        assert!(at.is_finite() && dim.is_finite(), "hidden map");
        let size = Vec2::new(900.0, 200.0);
        let view = MapView::fit(&s, size);
        for s in &s {
            let (at, dim) = view.rect(s.bounds());
            assert!(at.min_element() >= 0.0 && (at + dim).cmple(size).all());
        }
    }
}
