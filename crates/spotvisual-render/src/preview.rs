//! Live preview on the home screen: the real renderer with sample lyrics, in
//! the chosen style, drawn into one picture per monitor.

use crate::home::{Home, VisualChoice};
use crate::screens::{self, Screen};
use crate::{
    CamQ, FontHandle, LayoutMode, Pool, RectQ, Shell, SpanQ, TextQ, apply, color, spawn_pool,
};
use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use spotvisual_core::compose::{self, ComposeOptions, Viewport};
use spotvisual_core::lyrics::parse_lrc;
use spotvisual_core::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};
use spotvisual_core::timeline::Timeline;
use spotvisual_core::topology::DisplayTopology;
use spotvisual_core::{Track, TrackKey};

/// Away from the content layers of a session (0…) and its overlays (32…).
const LAYER: usize = 60;
/// Longest side of a preview picture in pixels.
const SIDE: f32 = 900.0;
const FIRST_LINE_MS: u64 = 1_000;
const LENGTH_MS: u64 = 25_000;
const LINES: &str = "[00:01.00]feel the flow
[00:03.00]colours wake up slowly
[00:06.00]every word is moving
[00:09.00]FLOW!
[00:10.50]from this screen to that one
[00:13.50]louder than the silence
[00:16.50]feel the flow
[00:18.50]colours wake up slowly
[00:21.50]stay a little longer
";

#[derive(Resource)]
pub(crate) struct Preview {
    pool: Pool,
    /// One camera and picture for each attached monitor.
    pub views: Vec<(Entity, Handle<Image>)>,
    sizes: Vec<(f32, f32)>,
    timeline: Option<(PlannerConfig, Timeline)>,
}

pub(crate) fn setup(mut commands: Commands, font: Res<FontHandle>) {
    let pool = spawn_pool(&mut commands, LAYER, &font.0);
    commands.insert_resource(Preview {
        pool,
        views: Vec::new(),
        sizes: Vec::new(),
        timeline: None,
    });
}

fn plan(style: &PlannerConfig) -> Option<Timeline> {
    let track = Track {
        key: TrackKey::new("preview", "flow"),
        title: "Flow".into(),
        artists: Vec::new(),
        album: None,
        duration_ms: Some(LENGTH_MS),
        art: None,
        link: None,
    };
    let lyrics = parse_lrc(LINES, track.duration_ms).ok()?.0;
    ProceduralPlanner.plan(&track, Some(&lyrics), style).ok()
}

/// Which monitors show something, first one first.
fn lit(screens: &[Screen], layout: LayoutMode) -> Vec<usize> {
    let on = (0..screens.len()).filter(|i| screens[*i].setup.on);
    match layout {
        LayoutMode::Single => on.take(1).collect(),
        _ => on.collect(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    home: Res<Home>,
    shell: Res<Shell>,
    preview: Option<ResMut<Preview>>,
    faces: Res<crate::Faces>,
    time: Res<Time>,
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut cams: CamQ,
    mut texts: TextQ,
    mut spans: SpanQ,
    mut rects: RectQ,
    mut painter: crate::shapes::Painter,
) {
    let Some(mut preview) = preview else { return };
    let preview = &mut *preview;
    let choices = home.choices();
    let seen = !shell.running && home.shows_preview() && choices.visual != VisualChoice::Milkdrop;
    let screens = home.screens();
    let sizes: Vec<(f32, f32)> = screens.iter().map(|s| s.size).collect();
    if seen && preview.sizes != sizes {
        for (camera, _) in preview.views.drain(..) {
            commands.entity(camera).despawn();
        }
        for (i, (w, h)) in sizes.iter().enumerate() {
            let k = SIDE / w.max(*h).max(1.0);
            let image = images.add(Image::new_target_texture(
                (w * k).max(1.0) as u32,
                (h * k).max(1.0) as u32,
                TextureFormat::Rgba8UnormSrgb,
                None,
            ));
            let camera = commands
                .spawn((
                    Camera2d,
                    Camera {
                        order: -20 + i as isize,
                        ..default()
                    },
                    RenderTarget::from(image.clone()),
                    RenderLayers::layer(LAYER),
                ))
                .id();
            preview.views.push((camera, image));
        }
        preview.sizes = sizes;
        return; // the cameras exist from the next frame on
    }
    let lit = if seen {
        lit(screens, choices.layout)
    } else {
        Vec::new()
    };
    for (i, (camera, _)) in preview.views.iter().enumerate() {
        if let Ok((mut cam, ..)) = cams.get_mut(*camera) {
            let on = lit.contains(&i);
            if cam.is_active != on {
                cam.is_active = on;
            }
        }
    }
    let Some(first) = lit.first().map(|i| screens[*i].bounds()) else {
        return;
    };
    let style = PlannerConfig {
        preset: choices.preset,
        theme: choices.theme,
        mix: choices.mix,
    };
    if preview.timeline.as_ref().is_none_or(|(s, _)| *s != style) {
        preview.timeline = plan(&style).map(|t| (style, t));
    }
    let Some((_, tl)) = &preview.timeline else {
        return;
    };
    // From the first line to the closing card, over and over.
    let span = LENGTH_MS - FIRST_LINE_MS - 1_500;
    let at = FIRST_LINE_MS + time.elapsed().as_millis() as u64 % span;
    let opts = ComposeOptions {
        reduced_motion: choices.reduced_motion,
        party: choices.party,
        lettering: choices.lettering,
        ..default()
    };
    let across = (choices.layout == LayoutMode::SharedCanvas && lit.len() > 1)
        .then(|| {
            let specs = lit.iter().enumerate();
            let specs = specs.map(|(k, i)| screens::spec(k, &screens[*i]));
            DisplayTopology::new(specs.collect(), 0.0).ok()
        })
        .flatten();
    let frame = match &across {
        Some(topo) => compose::compose_canvas(tl, at, topo, opts),
        None => {
            let vp = Viewport {
                width: first.w,
                height: first.h,
            };
            compose::compose(tl, at, vp, opts)
        }
    };
    apply(
        &frame,
        None,
        &preview.pool,
        &faces,
        &mut texts,
        &mut spans,
        &mut rects,
        &mut painter,
    );
    // MilkDrop shows through behind the words.
    let background = match choices.visual {
        VisualChoice::Hybrid => Color::NONE,
        _ => color(frame.background),
    };
    for (k, i) in lit.iter().enumerate() {
        let (camera, image) = &preview.views[*i];
        let (Ok((mut cam, mut tf, mut proj)), Some(image)) =
            (cams.get_mut(*camera), images.get(image))
        else {
            continue;
        };
        cam.clear_color = ClearColorConfig::Custom(background);
        let (centre, size) = match &across {
            Some(topo) => {
                let b = topo.displays()[k].bounds;
                (topo.world_center(k), (b.w, b.h))
            }
            None => ((0.0, 0.0), (first.w, first.h)),
        };
        tf.translation = Vec3::new(centre.0, centre.1, tf.translation.z);
        if let Projection::Orthographic(o) = proj.as_mut() {
            let (w, h) = (image.width() as f32, image.height() as f32);
            o.scale = (size.0 / w).max(size.1 / h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::{arrange, monitor};
    use spotvisual_core::planner::Preset;

    #[test]
    fn every_style_has_a_preview() {
        for preset in Preset::ALL {
            let tl = plan(&PlannerConfig {
                preset,
                ..Default::default()
            })
            .unwrap();
            assert!(tl.lyrics_available);
            assert!(tl.lines[0].start_ms == FIRST_LINE_MS);
        }
    }

    #[test]
    fn preview_lights_the_monitors_the_layout_uses() {
        let mut s = arrange(
            &[
                monitor("A", (1920, 1080), (0, 0), 1.0),
                monitor("B", (1920, 1080), (1920, 0), 1.0),
            ],
            &[],
        );
        assert_eq!(lit(&s, LayoutMode::Single), [0]);
        assert_eq!(lit(&s, LayoutMode::SharedCanvas), [0, 1]);
        s[0].setup.on = false;
        assert_eq!(lit(&s, LayoutMode::Single), [1]);
        assert_eq!(lit(&s, LayoutMode::Independent), [1]);
    }
}
