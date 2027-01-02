//! Fixed-step Bevy rendering into an RGBA image, without a window or event loop.

use super::*;
use bevy::app::PluginsState;
use bevy::render::gpu_readback::{Readback, ReadbackComplete};
use bevy::render::render_resource::{PipelineCache, PollType, TextureUsages};
use bevy::render::renderer::RenderDevice;
use bevy::render::{RenderApp, RenderPlugin};
use bevy::time::TimeUpdateStrategy;
use bevy::window::ExitCondition;
use bevy::winit::WinitPlugin;
use spotvisual_engine::cover::Cover;
use std::io;

pub struct Scene {
    pub config: RenderConfig,
    pub timeline: Timeline,
    pub cover: Option<Cover>,
    pub look: Option<SongLook>,
    pub taps: Option<Taps>,
    pub song_offset_ms: i64,
}

#[derive(Resource)]
struct Picture {
    timeline: Arc<Timeline>,
    viewport: Viewport,
    options: ComposeOptions,
    offset: i64,
    sample: (u64, AudioFeatures),
}

#[derive(Resource)]
struct Stage {
    camera: Entity,
    pool: Pool,
    paper: Entity,
    cover: Option<ShownCover>,
}

#[derive(Resource, Default)]
struct Pixels(Option<Vec<u8>>);

/// Write ordered, top-down, tightly packed RGBA frames. `sample` supplies each
/// frame's song position (ms) and its audio features, independent of wall time.
pub fn frames(
    scene: Scene,
    size: (u32, u32),
    fps: u32,
    count: u64,
    mut sample: impl FnMut(u64) -> io::Result<(u64, AudioFeatures)>,
    mut write: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let Scene {
        config,
        timeline,
        cover,
        look,
        taps,
        song_offset_ms,
    } = scene;
    let (width, height) = size;
    if count == 0 || fps == 0 || width == 0 || height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "export needs a nonempty image and frame range",
        ));
    }
    let first = sample(0)?;
    let style = with_look(&config.style, look.as_ref());
    let profile = config.displays.first().cloned().unwrap_or_default();
    let options = ComposeOptions {
        cover: cover.as_ref().map(|c| CoverArt {
            aspect: c.width as f32 / c.height.max(1) as f32,
            alpha: 1.0,
            untouched: false,
        }),
        party: config.party,
        reduced_motion: config.reduced_motion || profile.reduced_motion,
        palette_shift: profile.palette_shift,
        audio: first.1.levels(),
        lettering: look.as_ref().map_or(config.lettering, |l| l.lettering),
    };
    let custom_display = config.font.is_some();
    let fonts_of_faces = face_fonts(config.font);
    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: None,
                exit_condition: ExitCondition::DontExit,
                ..default()
            })
            .set(RenderPlugin {
                synchronous_pipeline_compilation: true,
                ..default()
            })
            .disable::<bevy::log::LogPlugin>()
            .disable::<WinitPlugin>()
            .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>(),
    )
    .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
    .init_resource::<Pixels>()
    .insert_resource(Picture {
        timeline: styled(
            &Arc::new(timeline),
            &style,
            taps.as_ref(),
            cover.as_ref().and_then(|c| c.palettes.as_deref()),
        ),
        viewport: Viewport {
            width: width as f32,
            height: height as f32,
        },
        options,
        offset: config.global_offset_ms + song_offset_ms + profile.offset_ms,
        sample: first,
    })
    .add_systems(Startup, shapes::setup)
    .add_systems(Update, draw_frame)
    .add_systems(
        PostUpdate,
        apply_measured
            .after(bevy::sprite::update_text2d_layout)
            .after(bevy::transform::TransformSystems::Propagate),
    );

    while app.plugins_state() == PluginsState::Adding {
        bevy::tasks::tick_global_task_pools_on_main_thread();
        std::thread::yield_now();
    }
    app.finish();
    app.cleanup();
    let device = app
        .world()
        .get_resource::<RenderDevice>()
        .ok_or_else(|| io::Error::other("no Bevy render device"))?;
    let limits = device.limits();
    let stride = RenderDevice::align_copy_bytes_per_row(width as usize * 4);
    // Bevy's readback also stores its aligned buffer length in a u32.
    let bytes = stride as u64 * u64::from(height);
    if width.max(height) > limits.max_texture_dimension_2d
        || bytes > limits.max_buffer_size.min(u64::from(u32::MAX))
    {
        return Err(io::Error::other(
            "export dimensions exceed this GPU's texture or buffer limits",
        ));
    }

    let world = app.world_mut();
    let mut target = Image::new_uninit(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    target.texture_descriptor.usage |= TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
    let target = world.resource_mut::<Assets<Image>>().add(target);
    let (font, faces) = install_faces(
        &mut world.resource_mut::<Assets<Font>>(),
        &fonts_of_faces,
        custom_display,
    );
    let mut images = world.resource_mut::<Assets<Image>>();
    let paper = images.add(paper_image());
    let shown = cover.map(|c| ShownCover::new(c, &mut images, Instant::now()));
    world.insert_resource(faces);
    world.insert_resource(shapes::Outlines::new(fonts_of_faces));
    let mut commands = world.commands();
    let camera = commands
        .spawn((Camera2d, RenderTarget::from(target.clone())))
        .id();
    let paper = commands
        .spawn((
            PaperSprite,
            Sprite::from_image(paper),
            Transform::from_xyz(0.0, 0.0, -890.0),
            ChildOf(camera),
        ))
        .id();
    let pool = spawn_pool(&mut commands, 0, &font);
    world.flush();
    world.insert_resource(Stage {
        camera,
        pool,
        paper,
        cover: shown,
    });

    // Fonts, paper and cover are in-memory assets. Let startup, text layout,
    // asset upload and shader compilation settle on the first pose, not black frames.
    let start = Instant::now();
    step(&mut app)?;
    loop {
        step(&mut app)?;
        let cache = app.sub_app(RenderApp).world().resource::<PipelineCache>();
        if cache.waiting_pipelines().next().is_none() {
            break;
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(io::Error::other("export shaders did not become ready"));
        }
    }
    let readback = app
        .world_mut()
        .spawn(Readback::texture(target))
        .observe(|mut ev: On<ReadbackComplete>, mut pixels: ResMut<Pixels>| {
            pixels.0 = Some(std::mem::take(&mut ev.event_mut().data));
        })
        .id();
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(
        1.0 / f64::from(fps),
    )));
    let consume = |app: &mut App, i, write: &mut dyn FnMut(u64, &[u8]) -> io::Result<()>| {
        let mut pixels = app
            .world_mut()
            .resource_mut::<Pixels>()
            .0
            .take()
            .ok_or_else(|| io::Error::other("export frame missing from GPU readback"))?;
        trim_padding(&mut pixels, width as usize * 4, stride, height as usize)?;
        write(i, &pixels)
    };
    for i in 0..count {
        if i != 0 {
            app.world_mut().resource_mut::<Picture>().sample = sample(i)?;
        }
        step(&mut app)?;
        // A completed map is delivered at the next render extraction.
        if i != 0 {
            consume(&mut app, i - 1, &mut write)?;
        }
    }
    app.world_mut().entity_mut(readback).remove::<Readback>();
    app.update();
    consume(&mut app, count - 1, &mut write)
}

fn step(app: &mut App) -> io::Result<()> {
    app.update();
    app.world()
        .resource::<RenderDevice>()
        .poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(30)),
        })
        .map_err(io::Error::other)?;
    Ok(())
}

fn trim_padding(data: &mut Vec<u8>, row: usize, stride: usize, height: usize) -> io::Result<()> {
    if data.len() != stride * height {
        return Err(io::Error::other("unexpected GPU readback size"));
    }
    if row != stride {
        for y in 1..height {
            data.copy_within(y * stride..y * stride + row, y * row);
        }
        data.truncate(row * height);
    }
    Ok(())
}

type PaperQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Sprite, &'static mut Visibility),
    (
        With<PaperSprite>,
        Without<PoolRect>,
        Without<PoolText>,
        Without<shapes::Sheet>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn draw_frame(
    picture: Res<Picture>,
    stage: Res<Stage>,
    faces: Res<Faces>,
    mut cams: CamQ,
    mut texts: TextQ,
    mut spans: SpanQ,
    mut rects: RectQ,
    mut painter: shapes::Painter,
    mut paper: PaperQuery,
) {
    let (position, audio) = picture.sample;
    let opts = ComposeOptions {
        audio: audio.levels(),
        ..picture.options
    };
    let position = position.saturating_add_signed(picture.offset);
    let frame = compose::compose(&picture.timeline, position, picture.viewport, opts);
    apply(
        &frame,
        stage.cover.as_ref(),
        &stage.pool,
        &faces,
        &mut texts,
        &mut spans,
        &mut rects,
        &mut painter,
    );
    let zoom = beat_zoom(&frame, audio.beat, opts.reduced_motion);
    let (mut camera, _, mut projection) = cams.get_mut(stage.camera).expect("export camera");
    camera.clear_color = ClearColorConfig::Custom(color(frame.background));
    if let Projection::Orthographic(o) = projection.as_mut() {
        o.scale = zoom;
    }
    let (mut sprite, mut vis) = paper.get_mut(stage.paper).expect("export paper");
    sprite.color = Color::WHITE.with_alpha(frame.paper);
    sprite.custom_size = Some(Vec2::new(picture.viewport.width, picture.viewport.height) * zoom);
    *vis = if frame.paper > 0.0 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_keeps_rgba_rows_in_order_without_padding() {
        let mut pixels = vec![255; 768];
        for (y, row) in pixels.as_chunks_mut::<256>().0.iter_mut().enumerate() {
            row[..8].fill(y as u8);
        }
        trim_padding(&mut pixels, 8, 256, 3).unwrap();
        assert_eq!(
            pixels,
            [0; 8]
                .into_iter()
                .chain([1; 8])
                .chain([2; 8])
                .collect::<Vec<_>>()
        );
    }
}
