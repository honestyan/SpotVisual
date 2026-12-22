//! Display topology for the shared spatial canvas.
//!
//! Coordinate systems (all in LOGICAL pixels, i.e. after per-output scaling):
//! * **Global** (`GlobalRect`): desktop layout space, +x right, +y DOWN, as
//!   compositors report monitor positions. Origins may be negative; the
//!   topology is normalized so the bounding box starts at (0, 0).
//! * **World**: the renderer's 2D scene space, +x right, +y UP, origin at the
//!   centre of the bounding canvas. One world unit = one logical pixel.
//! * **Local** (per display): world minus the display's world centre; this is
//!   what each display's camera sees, clipped to its own rectangle.
//!
//! Each output's physical pixels are only derived at its own viewport
//! (logical × scale factor), so mixed-DPI layouts share one geometry.
//! Bounds are post-rotation (a portrait display has h > w).

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GlobalRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl GlobalRect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    fn overlaps(&self, o: &GlobalRect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    fn h_overlap(&self, o: &GlobalRect) -> f32 {
        (self.right().min(o.right()) - self.x.max(o.x)).max(0.0)
    }
    fn v_overlap(&self, o: &GlobalRect) -> f32 {
        (self.bottom().min(o.bottom()) - self.y.max(o.y)).max(0.0)
    }
}

/// Position for `r` near where it is: edges within `snap` line up with the
/// `others`, and overlaps are pushed out by the shortest way.
pub fn place(mut r: GlobalRect, others: &[GlobalRect], snap: f32) -> GlobalRect {
    let nearest = |at: f32, targets: Vec<f32>| {
        targets
            .into_iter()
            .filter(|t| (t - at).abs() <= snap)
            .min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()))
            .unwrap_or(at)
    };
    let columns = |o: &GlobalRect| {
        let centre = o.center().0 - r.w / 2.0;
        [o.right(), o.x - r.w, o.x, o.right() - r.w, centre]
    };
    let rows = |o: &GlobalRect| {
        let centre = o.center().1 - r.h / 2.0;
        [o.bottom(), o.y - r.h, o.y, o.bottom() - r.h, centre]
    };
    let (x, y) = (
        nearest(r.x, others.iter().flat_map(columns).collect()),
        nearest(r.y, others.iter().flat_map(rows).collect()),
    );
    (r.x, r.y) = (x, y);
    // Pushing out of one display can push into another: then try the spots
    // around every display and take the closest free one.
    let free = |c: &GlobalRect| others.iter().all(|o| !c.overlaps(o));
    if free(&r) {
        return r;
    }
    others
        .iter()
        .flat_map(|o| {
            [
                (o.right(), r.y),
                (o.x - r.w, r.y),
                (r.x, o.bottom()),
                (r.x, o.y - r.h),
                (o.right(), o.y),
                (o.x, o.bottom()),
            ]
        })
        .map(|(x, y)| GlobalRect { x, y, ..r })
        .filter(free)
        .min_by(|a, b| {
            let d = |c: &GlobalRect| (c.x - r.x).powi(2) + (c.y - r.y).powi(2);
            d(a).total_cmp(&d(b))
        })
        .unwrap_or_else(|| GlobalRect {
            x: others.iter().map(GlobalRect::right).fold(r.x, f32::max),
            ..r
        })
}

/// Move displays that overlap apart, first come first served. Compositors
/// that mix scale factors can report positions that do not fit together.
pub fn separate(rects: &[GlobalRect]) -> Vec<GlobalRect> {
    let mut out: Vec<GlobalRect> = Vec::with_capacity(rects.len());
    for r in rects {
        let r = place(*r, &out, 0.0);
        out.push(r);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rotation {
    #[default]
    Normal,
    Left,
    Right,
    Inverted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplaySpec {
    pub id: String,
    pub bounds: GlobalRect,
    /// Output scale factor (physical = logical × scale). Informational for
    /// geometry; used by the renderer for its viewport.
    #[serde(default = "one")]
    pub scale: f32,
    #[serde(default)]
    pub rotation: Rotation,
}

/// A monitor as the user arranged it. Position in canvas (logical) pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenSetup {
    /// Monitor name from the windowing system, e.g. "DP-1".
    pub name: String,
    pub on: bool,
    pub x: f32,
    pub y: f32,
    /// Physical pixels per canvas pixel: larger draws everything larger.
    pub scale: f32,
}

fn one() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum TopologyError {
    #[error("no displays")]
    Empty,
    #[error("duplicate display id {0}")]
    DuplicateId(String),
    #[error("display {0} has invalid dimensions")]
    Dimensions(String),
    #[error("displays {0} and {1} overlap")]
    Overlap(String, String),
    #[error("bezel gap must be finite and within 0..=2000")]
    Gap,
}

/// Validated, normalized display layout.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayTopology {
    displays: Vec<DisplaySpec>,
    canvas: GlobalRect,
}

/// Resolved cross-display travel, in the TARGET display's local frame
/// (world coordinates minus the target display's world centre, +y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Route {
    pub from: (f32, f32),
    pub to: (f32, f32),
    /// Midpoint of the shared edge (seam), same frame.
    pub seam: (f32, f32),
    /// Largest text size that fits both displays.
    pub max_size: f32,
    pub source: usize,
    pub target: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// Upper display to lower display.
    Down,
    /// Lower display to upper display.
    Up,
    /// Between horizontally adjacent displays.
    Sideways,
}

impl DisplayTopology {
    /// Validate and normalize. `bezel_gap` inserts virtual space between
    /// adjacent displays (0 = continuous motion across the seam).
    pub fn new(mut displays: Vec<DisplaySpec>, bezel_gap: f32) -> Result<Self, TopologyError> {
        if displays.is_empty() {
            return Err(TopologyError::Empty);
        }
        if !bezel_gap.is_finite() || !(0.0..=2000.0).contains(&bezel_gap) {
            return Err(TopologyError::Gap);
        }
        for (i, d) in displays.iter().enumerate() {
            let b = d.bounds;
            let finite = [b.x, b.y, b.w, b.h, d.scale].iter().all(|v| v.is_finite());
            if !finite
                || b.w < 64.0
                || b.h < 64.0
                || b.w > 32_768.0
                || b.h > 32_768.0
                || d.scale <= 0.0
            {
                return Err(TopologyError::Dimensions(d.id.clone()));
            }
            if displays[..i].iter().any(|o| o.id == d.id) {
                return Err(TopologyError::DuplicateId(d.id.clone()));
            }
            if let Some(o) = displays[..i].iter().find(|o| o.bounds.overlaps(&b)) {
                return Err(TopologyError::Overlap(o.id.clone(), d.id.clone()));
            }
        }
        // Bezel gap: push each display by `gap` per display entirely above/left of it.
        let original: Vec<GlobalRect> = displays.iter().map(|d| d.bounds).collect();
        for d in &mut displays {
            let b = d.bounds;
            let above = original
                .iter()
                .filter(|o| o.bottom() <= b.y && o.h_overlap(&b) > 0.0)
                .count() as f32;
            let left = original
                .iter()
                .filter(|o| o.right() <= b.x && o.v_overlap(&b) > 0.0)
                .count() as f32;
            d.bounds.y += above * bezel_gap;
            d.bounds.x += left * bezel_gap;
        }
        let min_x = displays
            .iter()
            .map(|d| d.bounds.x)
            .fold(f32::INFINITY, f32::min);
        let min_y = displays
            .iter()
            .map(|d| d.bounds.y)
            .fold(f32::INFINITY, f32::min);
        for d in &mut displays {
            d.bounds.x -= min_x;
            d.bounds.y -= min_y;
        }
        let w = displays
            .iter()
            .map(|d| d.bounds.right())
            .fold(0.0, f32::max);
        let h = displays
            .iter()
            .map(|d| d.bounds.bottom())
            .fold(0.0, f32::max);
        Ok(Self {
            displays,
            canvas: GlobalRect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            },
        })
    }

    /// Single display of the given logical size.
    pub fn single(w: f32, h: f32) -> Self {
        Self::new(
            vec![DisplaySpec {
                id: "0".into(),
                bounds: GlobalRect {
                    x: 0.0,
                    y: 0.0,
                    w,
                    h,
                },
                scale: 1.0,
                rotation: Rotation::Normal,
            }],
            0.0,
        )
        .expect("valid single display")
    }

    /// The plan's illustrative layout: 2560×1080 external centred above a
    /// 1920×1200 internal display (100% scale).
    pub fn stacked_example() -> Self {
        Self::new(
            vec![
                DisplaySpec {
                    id: "external".into(),
                    bounds: GlobalRect {
                        x: 0.0,
                        y: 0.0,
                        w: 2560.0,
                        h: 1080.0,
                    },
                    scale: 1.0,
                    rotation: Rotation::Normal,
                },
                DisplaySpec {
                    id: "internal".into(),
                    bounds: GlobalRect {
                        x: 320.0,
                        y: 1080.0,
                        w: 1920.0,
                        h: 1200.0,
                    },
                    scale: 1.0,
                    rotation: Rotation::Normal,
                },
            ],
            0.0,
        )
        .expect("valid example")
    }

    pub fn displays(&self) -> &[DisplaySpec] {
        &self.displays
    }
    pub fn canvas(&self) -> GlobalRect {
        self.canvas
    }

    /// Global (y-down, top-left origin) to world (y-up, canvas-centre origin).
    pub fn global_to_world(&self, x: f32, y: f32) -> (f32, f32) {
        (x - self.canvas.w / 2.0, self.canvas.h / 2.0 - y)
    }

    /// World-space centre of display `i` (its camera position).
    pub fn world_center(&self, i: usize) -> (f32, f32) {
        let (cx, cy) = self.displays[i].bounds.center();
        self.global_to_world(cx, cy)
    }

    /// World point to display `i` local coordinates, `None` if outside it.
    pub fn world_to_local(&self, i: usize, p: (f32, f32)) -> Option<(f32, f32)> {
        let c = self.world_center(i);
        let b = self.displays[i].bounds;
        let local = (p.0 - c.0, p.1 - c.1);
        (local.0.abs() <= b.w / 2.0 && local.1.abs() <= b.h / 2.0).then_some(local)
    }

    /// Index of the largest display (fallback/home).
    pub fn primary(&self) -> usize {
        (0..self.displays.len())
            .max_by(|a, b| {
                let area = |i: usize| self.displays[i].bounds.w * self.displays[i].bounds.h;
                area(*a).total_cmp(&area(*b)).then(b.cmp(a))
            })
            .unwrap_or(0)
    }

    /// Find a travel route between adjacent displays that never crosses
    /// unoccupied canvas regions: the path runs through the shared edge's
    /// overlap. `variant` picks among multiple candidates deterministically.
    pub fn route(&self, kind: RouteKind, variant: u32) -> Option<Route> {
        let mut pairs = Vec::new();
        for (a, da) in self.displays.iter().enumerate() {
            for (b, db) in self.displays.iter().enumerate() {
                if a == b {
                    continue;
                }
                let (ra, rb) = (da.bounds, db.bounds);
                let ok = match kind {
                    // a directly above b (allowing a bezel gap), with horizontal overlap.
                    RouteKind::Down => {
                        ra.bottom() <= rb.y + 0.5
                            && rb.y - ra.bottom() <= 2_000.0
                            && ra.h_overlap(&rb) >= 256.0
                    }
                    RouteKind::Up => {
                        rb.bottom() <= ra.y + 0.5
                            && ra.y - rb.bottom() <= 2_000.0
                            && ra.h_overlap(&rb) >= 256.0
                    }
                    RouteKind::Sideways => {
                        ra.right() <= rb.x + 0.5
                            && rb.x - ra.right() <= 2_000.0
                            && ra.v_overlap(&rb) >= 256.0
                    }
                };
                if ok {
                    pairs.push((a, b));
                }
            }
        }
        if pairs.is_empty() {
            return None;
        }
        let (a, b) = pairs[variant as usize % pairs.len()];
        let (ra, rb) = (self.displays[a].bounds, self.displays[b].bounds);
        // Travel along the centre of the overlapping band so the path stays on glass.
        let (from_g, to_g, seam_g) = match kind {
            RouteKind::Down | RouteKind::Up => {
                let x = (ra.x.max(rb.x) + ra.right().min(rb.right())) / 2.0;
                let seam_y = if kind == RouteKind::Down {
                    (ra.bottom() + rb.y) / 2.0
                } else {
                    (rb.bottom() + ra.y) / 2.0
                };
                ((x, ra.center().1), (x, rb.center().1), (x, seam_y))
            }
            RouteKind::Sideways => {
                let y = (ra.y.max(rb.y) + ra.bottom().min(rb.bottom())) / 2.0;
                (
                    (ra.center().0, y),
                    (rb.center().0, y),
                    ((ra.right() + rb.x) / 2.0, y),
                )
            }
        };
        let c = self.world_center(b);
        let to_local = |g: (f32, f32)| {
            let w = self.global_to_world(g.0, g.1);
            (w.0 - c.0, w.1 - c.1)
        };
        let overlap = match kind {
            RouteKind::Sideways => ra.v_overlap(&rb),
            _ => ra.h_overlap(&rb),
        };
        Some(Route {
            from: to_local(from_g),
            to: to_local(to_g),
            seam: to_local(seam_g),
            max_size: (ra.h.min(rb.h) * 0.45).min(overlap * 0.4),
            source: a,
            target: b,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: &str, x: f32, y: f32, w: f32, h: f32) -> DisplaySpec {
        DisplaySpec {
            id: id.into(),
            bounds: GlobalRect { x, y, w, h },
            scale: 1.0,
            rotation: Rotation::Normal,
        }
    }

    #[test]
    fn placing_snaps_and_never_overlaps() {
        let rect = |x, y, w, h| GlobalRect { x, y, w, h };
        let big = rect(0.0, 0.0, 2560.0, 1080.0);
        let small = |x, y| rect(x, y, 1920.0, 1200.0);
        let at = |x, y| {
            let r = place(small(x, y), &[big], 40.0);
            assert!(!r.overlaps(&big), "{r:?}");
            (r.x, r.y)
        };
        assert_eq!(at(300.0, 1_095.0), (320.0, 1_080.0), "centred below");
        assert_eq!(at(2_590.0, 10.0), (2_560.0, 0.0), "right, tops in line");
        assert_eq!(at(5_000.0, 700.0), (5_000.0, 700.0), "far away: as dropped");
        assert_eq!(at(300.0, 900.0).1, 1_080.0, "pushed out");
        let third = place(small(2_000.0, 600.0), &[big, small(320.0, 1_080.0)], 40.0);
        assert!(!third.overlaps(&big) && !third.overlaps(&small(320.0, 1_080.0)));
        // Mixed scale factors: 4K at 200% reported over its neighbour.
        let fixed = separate(&[big, small(1_280.0, 0.0), rect(100.0, 100.0, 800.0, 600.0)]);
        for (i, a) in fixed.iter().enumerate() {
            assert!(fixed[..i].iter().all(|b| !a.overlaps(b)), "{fixed:?}");
        }
        let fine = [big, small(320.0, 1_080.0)];
        assert_eq!(separate(&fine), fine);
    }

    #[test]
    fn stacked_example_geometry() {
        let t = DisplayTopology::stacked_example();
        assert_eq!(
            t.canvas(),
            GlobalRect {
                x: 0.0,
                y: 0.0,
                w: 2560.0,
                h: 2280.0
            }
        );
        // Global y-down -> world y-up, canvas centre origin.
        assert_eq!(t.global_to_world(0.0, 0.0), (-1280.0, 1140.0));
        assert_eq!(t.world_center(0), (0.0, 600.0));
        assert_eq!(t.world_center(1), (0.0, -540.0));
        // The seam point belongs to both displays' edges.
        assert_eq!(t.world_to_local(0, (0.0, 60.0)), Some((0.0, -540.0)));
        assert_eq!(t.world_to_local(1, (0.0, 60.0)), Some((0.0, 600.0)));
        // Unoccupied side area of the canvas belongs to no display.
        let corner = t.global_to_world(100.0, 2000.0);
        assert!(t.world_to_local(0, corner).is_none() && t.world_to_local(1, corner).is_none());
        assert_eq!(t.primary(), 0);
    }

    #[test]
    fn negative_origins_normalize() {
        let t = DisplayTopology::new(
            vec![
                d("a", -1920.0, -200.0, 1920.0, 1080.0),
                d("b", 0.0, 0.0, 2560.0, 1440.0),
            ],
            0.0,
        )
        .unwrap();
        assert_eq!(t.displays()[0].bounds.x, 0.0);
        assert_eq!(t.displays()[0].bounds.y, 0.0);
        assert_eq!(
            t.displays()[1].bounds,
            GlobalRect {
                x: 1920.0,
                y: 200.0,
                w: 2560.0,
                h: 1440.0
            }
        );
        let r = t.route(RouteKind::Sideways, 0).unwrap();
        assert_eq!((r.source, r.target), (0, 1));
        assert!(r.from.0 < r.seam.0 && r.seam.0 < r.to.0);
    }

    #[test]
    fn validation() {
        assert_eq!(DisplayTopology::new(vec![], 0.0), Err(TopologyError::Empty));
        assert!(matches!(
            DisplayTopology::new(
                vec![
                    d("a", 0.0, 0.0, 100.0, 100.0),
                    d("a", 100.0, 0.0, 100.0, 100.0)
                ],
                0.0
            ),
            Err(TopologyError::DuplicateId(_))
        ));
        assert!(matches!(
            DisplayTopology::new(
                vec![
                    d("a", 0.0, 0.0, 100.0, 100.0),
                    d("b", 50.0, 50.0, 100.0, 100.0)
                ],
                0.0
            ),
            Err(TopologyError::Overlap(..))
        ));
        assert!(matches!(
            DisplayTopology::new(vec![d("a", 0.0, 0.0, f32::NAN, 100.0)], 0.0),
            Err(TopologyError::Dimensions(_))
        ));
        assert!(matches!(
            DisplayTopology::new(vec![d("a", 0.0, 0.0, 10.0, 100.0)], 0.0),
            Err(TopologyError::Dimensions(_))
        ));
        assert_eq!(
            DisplayTopology::new(vec![d("a", 0.0, 0.0, 100.0, 100.0)], -1.0),
            Err(TopologyError::Gap)
        );
    }

    #[test]
    fn bezel_gap_separates_stacked_displays() {
        let base = DisplayTopology::stacked_example();
        let t = DisplayTopology::new(base.displays().to_vec(), 40.0).unwrap();
        assert_eq!(t.displays()[1].bounds.y, 1120.0);
        assert_eq!(t.canvas().h, 2320.0);
        let r = t.route(RouteKind::Down, 0).unwrap();
        // Seam is the middle of the virtual gap.
        let seam_world = (
            r.seam.0 + t.world_center(1).0,
            r.seam.1 + t.world_center(1).1,
        );
        assert_eq!(t.global_to_world(1280.0, 1100.0), seam_world);
    }

    #[test]
    fn routes_follow_layout_and_fall_back() {
        let t = DisplayTopology::stacked_example();
        let down = t.route(RouteKind::Down, 0).unwrap();
        assert_eq!((down.source, down.target), (0, 1));
        // In target (lower) local frame: start above, end at centre, seam at top edge.
        assert_eq!(down.to, (0.0, 0.0));
        assert_eq!(down.from, (0.0, 1140.0));
        assert_eq!(down.seam, (0.0, 600.0));
        let up = t.route(RouteKind::Up, 0).unwrap();
        assert_eq!((up.source, up.target), (1, 0));
        assert!(
            t.route(RouteKind::Sideways, 0).is_none(),
            "stacked layout has no sideways pair"
        );
        assert!(
            DisplayTopology::single(1920.0, 1080.0)
                .route(RouteKind::Down, 0)
                .is_none()
        );
        // Diagonal-only neighbours (no shared edge) never route through empty space.
        let diag = DisplayTopology::new(
            vec![
                d("a", 0.0, 0.0, 1000.0, 800.0),
                d("b", 1000.0, 800.0, 1000.0, 800.0),
            ],
            0.0,
        )
        .unwrap();
        assert!(
            diag.route(RouteKind::Down, 0).is_none()
                && diag.route(RouteKind::Sideways, 0).is_none()
        );
    }

    #[test]
    fn mixed_dpi_and_rotated_displays_use_logical_bounds() {
        // 4K at 200% = 1920×1080 logical, portrait 1080×1920 to its right.
        let mut hi = d("hidpi", 0.0, 0.0, 1920.0, 1080.0);
        hi.scale = 2.0;
        let mut portrait = d("portrait", 1920.0, 0.0, 1080.0, 1920.0);
        portrait.rotation = Rotation::Right;
        let t = DisplayTopology::new(vec![hi, portrait], 0.0).unwrap();
        assert_eq!(
            t.canvas(),
            GlobalRect {
                x: 0.0,
                y: 0.0,
                w: 3000.0,
                h: 1920.0
            }
        );
        let r = t.route(RouteKind::Sideways, 0).unwrap();
        assert_eq!((r.source, r.target), (0, 1));
        // Travel stays within the vertical overlap (0..1080 global).
        let y_world = r.to.1 + t.world_center(1).1;
        assert_eq!(y_world, t.global_to_world(0.0, 540.0).1);
        assert!(r.max_size <= 1080.0 * 0.45);
    }
}
