//! Bevy renderer. Maps pure `spotvisual_core::compose` frames onto pooled
//! entities, one window + camera per display.
//!
//! Render-thread rules: no file IO, network, SQLite or blocking locks in
//! schedules. Engine events arrive through a channel drained with `try_recv`;
//! timelines are immutable `Arc`s swapped at frame boundaries.

use bevy::asset::RenderAssetUsages;
use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::sprite::Anchor;
use bevy::text::{FontSource, LineHeight, TextBackgroundColor, TextLayoutInfo};
use bevy::window::{
    Monitor, MonitorSelection, PresentMode, PrimaryWindow, WindowMode, WindowRef, WindowResolution,
};
use bevy::winit::{UpdateMode, WinitSettings};
use spotvisual_core::clock::{ClockConfig, PlaybackClock};
use spotvisual_core::compose::{self, ComposeOptions, Frame, MAX_RECTS, MAX_TEXTS, Rgba, Viewport};
use spotvisual_core::planner::{PlannerConfig, Preset, Theme, restyle};
use spotvisual_core::timeline::Timeline;
use spotvisual_core::topology::{DisplaySpec, DisplayTopology, GlobalRect, Rotation};
use spotvisual_core::{DisplayProfile, PreparationState, QueueSnapshot, TrackKey};
use spotvisual_engine::audio::{Analyzer, AudioFeatures};
use spotvisual_engine::local::PlayerCommand;
use spotvisual_engine::scheduler::SchedulerEvent;
use spotvisual_engine::watcher::EngineEvent;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod home;

pub use home::{
    Backend, Choices, HomeStatus, Session, Source, SpotifyStatus, StartRequest, VisualChoice,
    open_url,
};

const MAX_TIMELINES: usize = 12;
/// Largest font size rasterized directly (logical px).
const MAX_RASTER_PX: f32 = 384.0;
/// Must stay below 64: `RenderLayers::layer` is const-limited to one inline block.
const OVERLAY_LAYER_BASE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Single,
    Independent,
    SharedCanvas,
}

#[derive(Debug, Clone)]
pub struct RenderConfig {
    pub fullscreen: bool,
    pub layout: LayoutMode,
    /// One profile per window (≥ 1).
    pub displays: Vec<DisplayProfile>,
    /// Manual arrangement for the shared canvas (logical px, y down).
    pub topology_override: Option<Vec<DisplaySpec>>,
    pub bezel_gap: f32,
    pub global_offset_ms: i64,
    pub reduced_motion: bool,
    /// Font file bytes (bundled Inter Display Black); `None` = Bevy fallback font.
    pub font: Option<Vec<u8>>,
    pub background_fps: u32,
    pub provider_label: String,
    /// Shown in the overlay (e.g. Spotify sync gate).
    pub notice: Option<String>,
    /// Diagnostics: save a PNG of every window into this directory...
    pub screenshot_dir: Option<std::path::PathBuf>,
    /// ...this often (default 2 s; short intervals record animation frames).
    pub screenshot_every: Option<Duration>,
    /// Diagnostics: exit after this long and log frame-time statistics.
    pub exit_after: Option<Duration>,
    /// The lyrics source can switch to another match (L key).
    pub lyrics_matches: bool,
    /// Style and colours the engine plans with; V and C change them live.
    pub style: PlannerConfig,
}

pub struct EngineLink {
    pub events: Receiver<EngineEvent>,
    pub commands: Option<Sender<PlayerCommand>>,
    pub analyzer: Option<Analyzer>,
    /// projectM layer for milkdrop/hybrid modes.
    pub visual: Option<VisualLayer>,
    /// Remembered lyric offset per playback device (Spotify).
    pub devices: Option<DeviceOffsets>,
}

/// Lyric offsets by playback source ID. The renderer updates `saved` and
/// sends each change to `save`; the receiver persists it off the render thread.
pub struct DeviceOffsets {
    pub saved: HashMap<String, i64>,
    pub save: Sender<(String, i64)>,
}

/// Bridge to the projectM visualizer thread.
pub struct VisualLayer {
    pub feed: spotvisual_projectm::Feed,
    /// Visualizer alpha over the lyric background (1.0 = opaque).
    pub opacity: f32,
    /// `false` = milkdrop mode: visualizer only, no lyrics.
    pub lyrics: bool,
    /// Requested internal size as a fraction of the largest window.
    pub render_scale: f32,
}

#[derive(Resource)]
struct Visual {
    layer: VisualLayer,
    image: Handle<Image>,
    /// One sprite per stage, child of the stage camera.
    sprites: Vec<Entity>,
    requested: Option<(u32, u32)>,
}

#[derive(Component)]
struct VisualSprite;

// ----------------------------------------------------------------------------- resources

#[derive(Resource)]
struct Link(Mutex<EngineLink>);

impl Link {
    fn replace(&self, link: EngineLink) {
        if let Ok(mut l) = self.0.lock() {
            *l = link;
        }
    }
}

/// A link with no engine behind it (home screen).
fn idle_link() -> EngineLink {
    let (_, events) = std::sync::mpsc::channel();
    EngineLink {
        events,
        commands: None,
        analyzer: None,
        visual: None,
        devices: None,
    }
}

/// Whether a visualizer session is running (false = home screen).
#[derive(Resource)]
struct Shell {
    running: bool,
    has_home: bool,
}

#[derive(Resource)]
struct Cfg(RenderConfig);

#[derive(Resource)]
struct FontHandle(Handle<Font>);

/// Print face for the match cut (Playfair Display, OFL).
#[derive(Resource)]
struct SerifHandle(Handle<Font>);

#[derive(Resource)]
struct PaperTexture(Handle<Image>);

const SERIF_FONT: &[u8] = include_bytes!("../../../assets/fonts/PlayfairDisplay.ttf");

#[derive(Resource)]
struct Playback {
    clock: PlaybackClock,
    timelines: HashMap<TrackKey, Arc<Timeline>>,
    inserted: VecDeque<TrackKey>,
    states: HashMap<TrackKey, (PreparationState, Option<String>)>,
    queue: QueueSnapshot,
    status: Option<String>,
    last_generation: u64,
    audio: AudioFeatures,
    handoffs: u64,
    /// Track whose lyrics timing was last announced on screen.
    announced: Option<TrackKey>,
}

#[derive(Resource)]
struct Settings {
    offset_ms: i64,
    reduced_motion: bool,
    overlay: bool,
    /// Short message and when it disappears.
    flash: Option<(String, Instant)>,
    fullscreen: bool,
    /// Current playback device, when per-device offsets are on.
    device: Option<String>,
    style: PlannerConfig,
}

const FLASH: Duration = Duration::from_secs(2);

fn flash(settings: &mut Settings, msg: String, for_: Duration) {
    settings.flash = Some((msg, Instant::now() + for_));
}

/// One-line summary of the current track's lyric timing, shown at track start.
fn lyrics_badge(tl: &Timeline, matches: bool) -> String {
    let hint = if matches {
        " · L: try another match"
    } else {
        ""
    };
    if tl.instrumental {
        "Instrumental".into()
    } else if !tl.lyrics_available {
        format!("No synced lyrics for this track{hint}")
    } else if tl.estimated_words {
        format!("Lyrics: line-synced, word timing estimated{hint}")
    } else {
        "Lyrics: word-synced".into()
    }
}

#[derive(Resource, Default)]
struct Stats {
    frame_ms: VecDeque<f32>,
    started: Option<Instant>,
    last_shot: Option<Instant>,
    shots: u32,
    frames: u64,
    over_20ms: u64,
}

impl Stats {
    fn percentile(&self, p: f32) -> f32 {
        let mut v: Vec<f32> = self.frame_ms.iter().copied().collect();
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(f32::total_cmp);
        v[((v.len() - 1) as f32 * p) as usize]
    }
}

struct Stage {
    window: Entity,
    camera: Entity,
    profile: DisplayProfile,
    pool: usize,
    overlay: Entity,
    paper: Entity,
    monitor: Option<Entity>,
}

struct Pool {
    texts: Vec<(Entity, [Entity; 2])>,
    rects: Vec<Entity>,
    /// Highlighter behind the frame's marked text.
    marker: Entity,
}

#[derive(Resource, Default)]
struct Stages {
    built: bool,
    wait_frames: u32,
    stages: Vec<Stage>,
    pools: Vec<Pool>,
    topology: Option<DisplayTopology>,
}

#[derive(Component)]
struct PoolText;
/// Corrections that need this frame's measured text layout.
#[derive(Component)]
struct Measured {
    /// Centre span 1, not the whole block, on the item's position.
    pivot: bool,
    /// Highlighter sprite of this pool, when it belongs to this text.
    marker: Option<Entity>,
}
#[derive(Component)]
struct PaperSprite;
#[derive(Component)]
struct PoolSpan;
#[derive(Component)]
struct PoolRect;
#[derive(Component)]
struct OverlayText;

fn color(c: Rgba) -> Color {
    Color::srgba(c.r, c.g, c.b, c.a)
}

// ----------------------------------------------------------------------------- app

/// Run a visualizer session on the calling (main) thread until the user exits.
pub fn run(cfg: RenderConfig, link: EngineLink) -> AppExit {
    run_app(cfg, link, None)
}

/// Start on the home screen; sessions are started through `backend`.
/// `cfg` supplies the font and diagnostics settings.
pub fn run_home(cfg: RenderConfig, backend: Arc<dyn Backend>) -> AppExit {
    run_app(cfg, idle_link(), Some(backend))
}

const HOME_SIZE: (u32, u32) = (1040, 900);

fn settings_from(cfg: &RenderConfig) -> Settings {
    Settings {
        offset_ms: cfg.global_offset_ms,
        reduced_motion: cfg.reduced_motion,
        overlay: false,
        flash: None,
        fullscreen: cfg.fullscreen,
        device: None,
        style: cfg.style.clone(),
    }
}

/// The timeline in the wanted style. The engine keeps planning in the style
/// it started with; planning again takes well under a millisecond.
fn in_style(tl: Arc<Timeline>, style: &PlannerConfig) -> Arc<Timeline> {
    if tl.config_hash == style.hash() {
        return tl;
    }
    match restyle(&tl, style) {
        Ok(t) => Arc::new(t),
        Err(e) => {
            tracing::warn!("could not change the style: {e}");
            tl
        }
    }
}

fn next_of<T: Copy + PartialEq>(all: &[T], current: T) -> T {
    let i = all.iter().position(|t| *t == current).unwrap_or(0);
    all[(i + 1) % all.len()]
}

fn new_playback() -> Playback {
    Playback {
        clock: PlaybackClock::new(ClockConfig::default()),
        timelines: HashMap::new(),
        inserted: VecDeque::new(),
        states: HashMap::new(),
        queue: QueueSnapshot::default(),
        status: None,
        last_generation: 0,
        audio: AudioFeatures::default(),
        handoffs: 0,
        announced: None,
    }
}

fn reset_playback(world: &mut World) {
    let settings = settings_from(&world.resource::<Cfg>().0);
    world.insert_resource(settings);
    world.insert_resource(new_playback());
}

fn insert_visual(world: &mut World, layer: VisualLayer) {
    let image = world
        .resource_mut::<Assets<Image>>()
        .add(visual_image(2, 2, vec![0; 16]));
    world.insert_resource(Visual {
        layer,
        image,
        sprites: Vec::new(),
        requested: None,
    });
}

/// Despawn every session entity (extra windows, cameras with their visual
/// sprites, overlays, pools) and return the primary window to the home size.
fn teardown_stages(world: &mut World) {
    let st = std::mem::take(&mut *world.resource_mut::<Stages>());
    let primary = world
        .query_filtered::<Entity, With<PrimaryWindow>>()
        .iter(world)
        .next();
    let mut doomed: Vec<Entity> = Vec::new();
    for s in &st.stages {
        doomed.extend([s.camera, s.overlay]);
        if Some(s.window) != primary {
            doomed.push(s.window);
        }
    }
    for p in &st.pools {
        doomed.extend(p.texts.iter().map(|(root, _)| *root));
        doomed.extend(&p.rects);
        doomed.push(p.marker);
    }
    for e in doomed {
        if let Ok(em) = world.get_entity_mut(e) {
            em.despawn();
        }
    }
    world.remove_resource::<Visual>(); // drops the Feed: projectM thread stops
    if let Some(p) = primary
        && let Some(mut w) = world.get_mut::<Window>(p)
    {
        w.mode = WindowMode::Windowed;
        w.resolution = WindowResolution::new(HOME_SIZE.0, HOME_SIZE.1);
    }
}

fn run_app(cfg: RenderConfig, link: EngineLink, home: Option<Arc<dyn Backend>>) -> AppExit {
    let font_bytes = cfg.font.clone();
    let first = cfg.displays.first().cloned().unwrap_or_default();
    let primary = Window {
        title: "SpotVisual — See the sound".into(),
        mode: if cfg.fullscreen && home.is_none() {
            WindowMode::BorderlessFullscreen(monitor_sel(first.monitor))
        } else {
            WindowMode::Windowed
        },
        resolution: if home.is_some() {
            WindowResolution::new(HOME_SIZE.0, HOME_SIZE.1)
        } else {
            WindowResolution::new(1280, 720)
        },
        present_mode: PresentMode::AutoVsync,
        ..default()
    };
    let bg_wait = Duration::from_millis(1000 / u64::from(cfg.background_fps.clamp(1, 60)));
    let settings = settings_from(&cfg);
    let mut link = link;
    let mut visual = link.visual.take();
    let mut app = App::new();
    // The CLI installs its own tracing subscriber.
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: Some(primary),
                ..default()
            })
            .disable::<bevy::log::LogPlugin>(),
    )
    .insert_resource(WinitSettings {
        focused_mode: UpdateMode::Continuous,
        unfocused_mode: UpdateMode::reactive_low_power(bg_wait),
    })
    .insert_resource(Link(Mutex::new(link)))
    .insert_resource(settings)
    .insert_resource(Cfg(cfg))
    .insert_resource(new_playback())
    .insert_resource(Shell {
        running: home.is_none(),
        has_home: home.is_some(),
    })
    .init_resource::<Stages>()
    .init_resource::<Stats>()
    .init_resource::<Paper>()
    .add_systems(
        Startup,
        move |mut fonts: ResMut<Assets<Font>>,
              mut images: ResMut<Assets<Image>>,
              mut commands: Commands| {
            let handle = font_bytes
                .clone()
                .map(|b| fonts.add(Font::from_bytes(b)))
                .unwrap_or_default();
            commands.insert_resource(FontHandle(handle));
            commands.insert_resource(PaperTexture(images.add(paper_image())));
            commands.insert_resource(SerifHandle(
                fonts.add(Font::from_bytes(SERIF_FONT.to_vec())),
            ));
            if let Some(layer) = visual.take() {
                let image = images.add(visual_image(2, 2, vec![0; 16]));
                commands.insert_resource(Visual {
                    layer,
                    image,
                    sprites: Vec::new(),
                    requested: None,
                });
            }
        },
    )
    .add_systems(
        Update,
        (
            build_stages,
            handle_monitor_changes,
            ingest,
            input,
            draw,
            update_visual,
            update_paper,
            overlay,
            diagnostics,
        )
            .chain(),
    );
    // After layout and transform propagation, so the shift uses this frame's
    // measured text and lands before rendering.
    app.add_systems(
        PostUpdate,
        apply_measured
            .after(bevy::sprite::update_text2d_layout)
            .after(bevy::transform::TransformSystems::Propagate),
    );
    if let Some(backend) = home {
        app.insert_resource(home::Home::new(backend));
        home::plugin(&mut app);
    }
    app.run()
}

fn monitor_sel(index: Option<usize>) -> MonitorSelection {
    index.map_or(MonitorSelection::Primary, MonitorSelection::Index)
}

fn spawn_pool(commands: &mut Commands, layer: usize, font: &Handle<Font>) -> Pool {
    let layers = RenderLayers::layer(layer);
    let font = TextFont::from(font.clone()).with_font_size(FontSize::Px(64.0));
    let texts = (0..MAX_TEXTS)
        .map(|_| {
            let mut spans = [Entity::PLACEHOLDER; 2];
            let root = commands
                .spawn((
                    PoolText,
                    Measured {
                        pivot: false,
                        marker: None,
                    },
                    Text2d::new(""),
                    font.clone(),
                    TextLayout::justify(Justify::Left),
                    LineHeight::RelativeToFont(compose::LINE_HEIGHT_EM),
                    layers.clone(),
                    Visibility::Hidden,
                ))
                .with_children(|p| {
                    for s in &mut spans {
                        *s = p
                            .spawn((
                                PoolSpan,
                                TextSpan::new(""),
                                font.clone(),
                                LineHeight::RelativeToFont(compose::LINE_HEIGHT_EM),
                            ))
                            .id();
                    }
                })
                .id();
            (root, spans)
        })
        .collect();
    let mut rects: Vec<Entity> = (0..=MAX_RECTS)
        .map(|_| {
            commands
                .spawn((
                    PoolRect,
                    Sprite::from_color(Color::NONE, Vec2::ONE),
                    layers.clone(),
                    Visibility::Hidden,
                ))
                .id()
        })
        .collect();
    let marker = rects.pop().expect("MAX_RECTS + 1 rects");
    Pool {
        texts,
        rects,
        marker,
    }
}

fn spawn_camera(commands: &mut Commands, window: Entity, layers: &[usize], order: isize) -> Entity {
    commands
        .spawn((
            Camera2d,
            Camera { order, ..default() },
            RenderTarget::Window(WindowRef::Entity(window)),
            RenderLayers::from_layers(layers),
        ))
        .id()
}

fn spawn_overlay(commands: &mut Commands, layer: usize, font: &Handle<Font>) -> Entity {
    commands
        .spawn((
            OverlayText,
            Text2d::new(""),
            TextFont::from(font.clone()).with_font_size(FontSize::Px(18.0)),
            TextColor(Color::WHITE),
            // Readable on light backgrounds too (paper, vivid palettes).
            TextBackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.7)),
            Anchor::TOP_LEFT,
            RenderLayers::layer(layer),
            Transform::from_xyz(0.0, 0.0, 900.0),
            Visibility::Hidden,
        ))
        .id()
}

/// Topology from real monitors (logical = physical / scale) for the stages.
fn topology_from_monitors(
    monitors: &[(Entity, Monitor)],
    stages: &[Stage],
    gap: f32,
) -> Option<DisplayTopology> {
    let specs: Vec<DisplaySpec> = stages
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let m = s
                .monitor
                .and_then(|e| monitors.iter().find(|(me, _)| *me == e))
                .map(|(_, m)| m);
            match m {
                Some(m) => {
                    let sf = m.scale_factor.max(0.1) as f32;
                    DisplaySpec {
                        id: format!("{i}:{}", m.name.clone().unwrap_or_default()),
                        bounds: GlobalRect {
                            x: m.physical_position.x as f32 / sf,
                            y: m.physical_position.y as f32 / sf,
                            w: m.physical_width as f32 / sf,
                            h: m.physical_height as f32 / sf,
                        },
                        scale: sf,
                        rotation: Rotation::Normal,
                    }
                }
                // Unknown monitor: stack vertically as a documented fallback.
                None => DisplaySpec {
                    id: format!("{i}"),
                    bounds: GlobalRect {
                        x: 0.0,
                        y: i as f32 * 1080.0,
                        w: 1920.0,
                        h: 1080.0,
                    },
                    scale: 1.0,
                    rotation: Rotation::Normal,
                },
            }
        })
        .collect();
    match DisplayTopology::new(specs, gap) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("invalid monitor topology ({e}); falling back to one display");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_stages(
    mut commands: Commands,
    mut st: ResMut<Stages>,
    cfg: Res<Cfg>,
    font: Res<FontHandle>,
    texture: Res<PaperTexture>,
    mut primary: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor)>,
    mut visual: Option<ResMut<Visual>>,
    shell: Res<Shell>,
) {
    if st.built || !shell.running {
        return;
    }
    let Ok((primary, mut primary_window)) = primary.single_mut() else {
        return;
    };
    let mut mons: Vec<(Entity, Monitor)> = monitors.iter().map(|(e, m)| (e, m.clone())).collect();
    // Monitors appear after the event loop resumes; wait a few frames for them.
    if mons.is_empty() && st.wait_frames < 30 {
        st.wait_frames += 1;
        return;
    }
    mons.sort_by_key(|(e, _)| *e);
    let cfg = &cfg.0;
    let wanted = if cfg.layout == LayoutMode::Single {
        1
    } else {
        cfg.displays.len().max(1)
    };
    let available = if mons.is_empty() { 1 } else { mons.len() };
    let n = if cfg.fullscreen && wanted > available {
        tracing::warn!(
            "{wanted} displays requested but {available} monitor(s) found; using {available}"
        );
        available
    } else {
        wanted
    };
    let shared = cfg.layout == LayoutMode::SharedCanvas && n > 1;
    if shared {
        st.pools.push(spawn_pool(&mut commands, 0, &font.0));
    }
    for i in 0..n {
        let profile = cfg.displays.get(i).cloned().unwrap_or_default();
        let mon_idx = profile.monitor.unwrap_or(i);
        let monitor = mons.get(mon_idx).map(|(e, _)| *e);
        let window = if i == 0 {
            // Wayland reports no primary monitor, so `MonitorSelection::Primary`
            // can put this window on the same output as another stage. That
            // hides one window, and FIFO presentation then blocks the whole app.
            if cfg.fullscreen
                && let Some(m) = monitor
            {
                primary_window.mode = WindowMode::BorderlessFullscreen(MonitorSelection::Entity(m));
            }
            primary
        } else {
            commands
                .spawn(Window {
                    title: format!("SpotVisual — display {}", i + 1),
                    mode: if cfg.fullscreen {
                        WindowMode::BorderlessFullscreen(
                            monitor
                                .map_or(MonitorSelection::Index(mon_idx), MonitorSelection::Entity),
                        )
                    } else {
                        WindowMode::Windowed
                    },
                    resolution: WindowResolution::new(1280, 720),
                    present_mode: PresentMode::AutoVsync,
                    ..default()
                })
                .id()
        };
        let content_layer = if shared { 0 } else { i + 1 };
        let pool = if shared {
            0
        } else {
            st.pools
                .push(spawn_pool(&mut commands, content_layer, &font.0));
            st.pools.len() - 1
        };
        let overlay_layer = OVERLAY_LAYER_BASE + i;
        let camera = spawn_camera(
            &mut commands,
            window,
            &[content_layer, overlay_layer],
            i as isize,
        );
        let overlay = spawn_overlay(&mut commands, overlay_layer, &font.0);
        let paper = commands
            .spawn((
                PaperSprite,
                Sprite::from_image(texture.0.clone()),
                RenderLayers::layer(overlay_layer),
                Transform::from_xyz(0.0, 0.0, -890.0),
                Visibility::Hidden,
                ChildOf(camera),
            ))
            .id();
        if let Some(v) = visual.as_mut() {
            // Behind all lyric content; only this stage's camera sees the layer.
            let sprite = commands
                .spawn((
                    VisualSprite,
                    Sprite {
                        image: v.image.clone(),
                        flip_y: true, // GL readback is bottom row first
                        color: Color::WHITE.with_alpha(v.layer.opacity.clamp(0.0, 1.0)),
                        ..default()
                    },
                    RenderLayers::layer(overlay_layer),
                    Transform::from_xyz(0.0, 0.0, -900.0),
                    ChildOf(camera),
                ))
                .id();
            v.sprites.push(sprite);
        }
        st.stages.push(Stage {
            window,
            camera,
            profile,
            pool,
            overlay,
            paper,
            monitor,
        });
    }
    if shared {
        st.topology = match &cfg.topology_override {
            Some(specs) => DisplayTopology::new(specs.clone(), cfg.bezel_gap)
                .map_err(|e| tracing::warn!("invalid topology override: {e}"))
                .ok(),
            None => topology_from_monitors(&mons, &st.stages, cfg.bezel_gap),
        };
        if let Some(t) = &st.topology {
            for (i, d) in t.displays().iter().enumerate() {
                tracing::info!(display = i, id = %d.id, x = d.bounds.x, y = d.bounds.y, w = d.bounds.w, h = d.bounds.h, "shared canvas display");
            }
        }
    }
    st.built = true;
}

fn handle_monitor_changes(
    mut removed: RemovedComponents<Monitor>,
    mut st: ResMut<Stages>,
    cfg: Res<Cfg>,
    monitors: Query<(Entity, &Monitor)>,
    mut windows: Query<&mut Window>,
) {
    let gone: Vec<Entity> = removed.read().collect();
    if gone.is_empty() || !st.built {
        return;
    }
    tracing::warn!("monitor disconnected; rebinding displays");
    for s in &mut st.stages {
        if s.monitor.is_some_and(|m| gone.contains(&m)) {
            s.monitor = None;
            if let Ok(mut w) = windows.get_mut(s.window) {
                w.mode = WindowMode::Windowed;
            }
        }
    }
    if st.topology.is_some() && cfg.0.topology_override.is_none() {
        let mons: Vec<(Entity, Monitor)> = monitors.iter().map(|(e, m)| (e, m.clone())).collect();
        let topo = topology_from_monitors(&mons, &st.stages, cfg.0.bezel_gap);
        st.topology = topo;
    }
}

fn ingest(
    link: Res<Link>,
    mut pb: ResMut<Playback>,
    mut settings: ResMut<Settings>,
    time: Res<Time>,
    visual: Option<Res<Visual>>,
    cfg: Res<Cfg>,
) {
    let Ok(mut link) = link.0.try_lock() else {
        return;
    };
    let lyrics_matches = cfg.0.lyrics_matches;
    let now = Instant::now();
    while let Ok(ev) = link.events.try_recv() {
        match ev {
            EngineEvent::Playback(snap) => {
                tracing::trace!(
                    seq = snap.sequence,
                    pos = snap.position_ms,
                    generation = snap.generation,
                    "observation"
                );
                if let Some(d) = link.devices.as_ref()
                    && !snap.source_id.ends_with(":none")
                    && settings.device.as_deref() != Some(snap.source_id.as_str())
                {
                    settings.device = Some(snap.source_id.clone());
                    if let Some(o) = d.saved.get(&snap.source_id) {
                        settings.offset_ms = *o;
                        flash(
                            &mut settings,
                            format!("Lyrics offset {o:+} ms (saved for this device)"),
                            FLASH,
                        );
                    }
                }
                let before = pb.clock.track_key().cloned();
                pb.clock.observe(&snap, now);
                let after = pb.clock.track_key().cloned();
                if before != after && after.as_ref().is_some_and(|k| pb.timelines.contains_key(k)) {
                    pb.handoffs += 1; // cached handoff: timeline already present
                }
                pb.status = None;
            }
            EngineEvent::Queue(q) => pb.queue = q,
            EngineEvent::Prepared(SchedulerEvent::Ready { key, timeline, .. }) => {
                if pb.clock.track_key() == Some(&key) {
                    pb.announced = None; // new lyrics for the current track
                }
                let timeline = in_style(timeline, &settings.style);
                if pb.timelines.insert(key.clone(), timeline).is_none() {
                    pb.inserted.push_back(key);
                }
                // Bounded: evict oldest that is neither current nor queued next.
                while pb.timelines.len() > MAX_TIMELINES {
                    let protected: Vec<TrackKey> = pb
                        .clock
                        .track_key()
                        .cloned()
                        .into_iter()
                        .chain(pb.queue.tracks.iter().take(2).map(|t| t.key.clone()))
                        .collect();
                    let Some(i) = pb.inserted.iter().position(|k| !protected.contains(k)) else {
                        break;
                    };
                    if let Some(k) = pb.inserted.remove(i) {
                        pb.timelines.remove(&k);
                    }
                }
            }
            EngineEvent::Prepared(SchedulerEvent::State { key, state, detail }) => {
                pb.states.insert(key, (state, detail));
                if pb.states.len() > 64 {
                    let current = pb.clock.track_key().cloned();
                    pb.states.retain(|k, _| Some(k) == current.as_ref());
                }
            }
            EngineEvent::Status(s) => pb.status = Some(s),
            EngineEvent::Notice(s) => flash(&mut settings, s, Duration::from_secs(3)),
            EngineEvent::Disconnected => {
                pb.clock.disconnect();
                pb.status = Some("playback provider disconnected".into());
            }
        }
    }
    let current = pb.clock.track_key().cloned();
    if current.is_some()
        && current != pb.announced
        && let Some(tl) = current.as_ref().and_then(|k| pb.timelines.get(k))
    {
        let msg = lyrics_badge(tl, lyrics_matches);
        flash(&mut settings, msg, Duration::from_secs(4));
        pb.announced = current;
    }
    let generation = pb.clock.generation();
    let playing = pb.clock.is_playing();
    if let Some(an) = link.analyzer.as_mut() {
        if generation != pb.last_generation || !playing {
            an.flush(); // stale audio after seek/skip/pause
        }
        pb.audio = an.update(time.delta_secs());
        if let Some(v) = &visual {
            v.layer.feed.push_pcm(an.fresh_samples().collect());
        }
    }
    pb.last_generation = generation;
}

#[allow(clippy::too_many_arguments)]
fn input(
    keys: Res<ButtonInput<KeyCode>>,
    link: Res<Link>,
    mut settings: ResMut<Settings>,
    mut windows: Query<&mut Window>,
    st: Res<Stages>,
    mut exit: MessageWriter<AppExit>,
    shell: Res<Shell>,
    mut commands: Commands,
    mut pb: ResMut<Playback>,
    home: Option<ResMut<home::Home>>,
) {
    if !shell.running {
        return; // home screen: keys belong to the UI
    }
    if shell.has_home && keys.just_pressed(KeyCode::Escape) {
        commands.queue(home::end_session);
        return;
    }
    let send = |c: PlayerCommand| {
        if let Ok(l) = link.0.try_lock()
            && let Some(tx) = &l.commands
        {
            let _ = tx.send(c);
        }
    };
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let step = if shift { 100 } else { 20 };
    let mut set_fullscreen = |on: bool, settings: &mut Settings| {
        settings.fullscreen = on;
        for s in &st.stages {
            if let Ok(mut w) = windows.get_mut(s.window) {
                w.mode = if on {
                    WindowMode::BorderlessFullscreen(
                        s.monitor
                            .map_or(monitor_sel(s.profile.monitor), MonitorSelection::Entity),
                    )
                } else {
                    WindowMode::Windowed
                };
            }
        }
    };
    if keys.just_pressed(KeyCode::Escape) && settings.fullscreen {
        set_fullscreen(false, &mut settings);
    }
    if keys.just_pressed(KeyCode::F11) {
        let on = !settings.fullscreen;
        set_fullscreen(on, &mut settings);
    }
    if keys.just_pressed(KeyCode::KeyQ) {
        exit.write(AppExit::Success);
    }
    if keys.just_pressed(KeyCode::Tab) {
        settings.overlay = !settings.overlay;
    }
    let mut offset_changed = false;
    if keys.just_pressed(KeyCode::ArrowRight) {
        settings.offset_ms = (settings.offset_ms + step).min(10_000);
        offset_changed = true;
    }
    if keys.just_pressed(KeyCode::ArrowLeft) {
        settings.offset_ms = (settings.offset_ms - step).max(-10_000);
        offset_changed = true;
    }
    if offset_changed {
        let o = settings.offset_ms;
        let label = if o > 0 {
            "earlier"
        } else if o < 0 {
            "later"
        } else {
            "neutral"
        };
        let mut saved = "";
        if let Some(dev) = settings.device.clone()
            && let Ok(mut l) = link.0.try_lock()
            && let Some(d) = l.devices.as_mut()
        {
            d.saved.insert(dev.clone(), o);
            let _ = d.save.send((dev, o));
            saved = " · saved for this device";
        }
        flash(
            &mut settings,
            format!("Lyrics offset {o:+} ms ({label}){saved}"),
            FLASH,
        );
    }
    if keys.just_pressed(KeyCode::KeyR) {
        settings.reduced_motion = !settings.reduced_motion;
        let m = if settings.reduced_motion { "on" } else { "off" };
        flash(&mut settings, format!("Reduced motion {m}"), FLASH);
    }
    let (v, c) = (
        keys.just_pressed(KeyCode::KeyV),
        keys.just_pressed(KeyCode::KeyC),
    );
    if v || c {
        if v {
            settings.style.preset = next_of(&Preset::ALL, settings.style.preset);
        }
        if c {
            settings.style.theme = next_of(&Theme::ALL, settings.style.theme);
        }
        for tl in pb.timelines.values_mut() {
            *tl = in_style(tl.clone(), &settings.style);
        }
        if let Some(mut h) = home {
            h.save_style(&settings.style);
        }
        let msg = format!(
            "Style: {} · Colours: {}",
            settings.style.preset.label(),
            settings.style.theme.label()
        );
        flash(&mut settings, msg, FLASH);
    }
    if keys.just_pressed(KeyCode::KeyL) {
        send(PlayerCommand::NextLyricsMatch);
    }
    if keys.any_just_pressed([KeyCode::Space, KeyCode::MediaPlayPause]) {
        send(PlayerCommand::TogglePause);
    }
    if keys.any_just_pressed([KeyCode::KeyN, KeyCode::MediaTrackNext]) {
        send(PlayerCommand::Next);
    }
    if keys.any_just_pressed([KeyCode::KeyP, KeyCode::MediaTrackPrevious]) {
        send(PlayerCommand::Previous);
    }
    if keys.just_pressed(KeyCode::BracketLeft) {
        send(PlayerCommand::SeekBy(-5_000));
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        send(PlayerCommand::SeekBy(5_000));
    }
    if keys.just_pressed(KeyCode::KeyO) {
        send(PlayerCommand::RotateUpcoming);
    }
    if keys.just_pressed(KeyCode::KeyS) {
        send(PlayerCommand::SwapNext);
    }
}

type TextQ<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Text2d,
        &'static mut TextFont,
        &'static mut TextColor,
        &'static mut Transform,
        &'static mut Visibility,
        &'static mut Measured,
    ),
    (
        With<PoolText>,
        Without<PoolRect>,
        Without<Camera>,
        Without<OverlayText>,
    ),
>;
type SpanQ<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut TextSpan,
        &'static mut TextFont,
        &'static mut TextColor,
    ),
    (With<PoolSpan>, Without<PoolText>),
>;
type RectQ<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Sprite,
        &'static mut Transform,
        &'static mut Visibility,
    ),
    (
        With<PoolRect>,
        Without<PoolText>,
        Without<Camera>,
        Without<OverlayText>,
    ),
>;
type CamQ<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Camera,
        &'static mut Transform,
        &'static mut Projection,
    ),
    (Without<PoolText>, Without<PoolRect>, Without<OverlayText>),
>;

fn apply(
    frame: &Frame,
    pool: &Pool,
    (display, serif): (&FontSource, &FontSource),
    texts: &mut TextQ,
    spans: &mut SpanQ,
    rects: &mut RectQ,
) {
    for (i, (root, kids)) in pool.texts.iter().enumerate() {
        let Ok((mut text, mut font, mut tcolor, mut tf, mut vis, mut measured)) =
            texts.get_mut(*root)
        else {
            continue;
        };
        let Some(item) = frame.texts.get(i) else {
            if *vis != Visibility::Hidden {
                *vis = Visibility::Hidden;
                measured.marker = None; // or it would keep resizing the marker
            }
            continue;
        };
        // Integer font sizes limit glyph-atlas churn; motion uses transform scale.
        // Bound glyph-atlas memory: very large text is rasterized at
        // MAX_RASTER_PX and scaled up by the transform.
        let raster = item.size_px.round().clamp(8.0, MAX_RASTER_PX);
        let size = FontSize::Px(raster);
        let extra_scale = item.size_px.max(8.0) / raster;
        if text.0 != item.spans[0].text {
            text.0.clear();
            text.0.push_str(item.spans[0].text);
        }
        if font.font_size != size {
            font.font_size = size;
        }
        let face = if item.serif { serif } else { display };
        if font.font != *face {
            font.font = face.clone();
        }
        tcolor.0 = color(item.spans[0].color);
        *tf = Transform::from_xyz(
            item.x,
            item.y,
            10.0 + f32::from(item.layer) * 10.0 + i as f32 * 0.01,
        )
        .with_scale(Vec3::splat(item.scale.clamp(0.05, 8.0) * extra_scale))
        .with_rotation(Quat::from_rotation_z(item.rotation));
        *vis = Visibility::Inherited;
        measured.pivot = item.pivot;
        measured.marker = item.marked.map(|c| {
            if let Ok((mut sprite, mut mtf, mut mvis)) = rects.get_mut(pool.marker) {
                sprite.color = color(c);
                *mtf = *tf;
                mtf.translation.z = 15.0; // under all print, like ink on paper
                *mvis = Visibility::Inherited;
            }
            pool.marker
        });
        for (k, span_e) in kids.iter().enumerate() {
            if let Ok((mut span, mut sfont, mut scolor)) = spans.get_mut(*span_e) {
                let src = item.spans[k + 1];
                if span.0 != src.text {
                    span.0.clear();
                    span.0.push_str(src.text);
                }
                if sfont.font_size != size {
                    sfont.font_size = size;
                }
                if sfont.font != *face {
                    sfont.font = face.clone();
                }
                scolor.0 = color(src.color);
            }
        }
    }
    if frame.texts.iter().all(|t| t.marked.is_none())
        && let Ok((_, _, mut vis)) = rects.get_mut(pool.marker)
        && *vis != Visibility::Hidden
    {
        *vis = Visibility::Hidden;
    }
    for (i, e) in pool.rects.iter().enumerate() {
        let Ok((mut sprite, mut tf, mut vis)) = rects.get_mut(*e) else {
            continue;
        };
        match frame.rects.get(i) {
            Some(r) => {
                sprite.color = color(r.color);
                sprite.custom_size = Some(Vec2::new(r.w, r.h));
                *tf = Transform::from_xyz(r.x, r.y, 1.0 + i as f32 * 0.01);
                *vis = Visibility::Inherited;
            }
            None => {
                if *vis != Visibility::Hidden {
                    *vis = Visibility::Hidden;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    pb: Res<Playback>,
    settings: Res<Settings>,
    st: Res<Stages>,
    windows: Query<&Window>,
    mut cams: CamQ,
    mut texts: TextQ,
    mut spans: SpanQ,
    mut rects: RectQ,
    time: Res<Time>,
    mut stats: ResMut<Stats>,
    visual: Option<Res<Visual>>,
    (display, serif): (Res<FontHandle>, Res<SerifHandle>),
    mut paper: ResMut<Paper>,
) {
    paper.0 = 0.0;
    let (display, serif) = (
        FontSource::from(display.0.clone()),
        FontSource::from(serif.0.clone()),
    );
    let faces = (&display, &serif);
    let dt_ms = time.delta_secs() * 1000.0;
    stats.frames += 1;
    if dt_ms > 20.0 {
        stats.over_20ms += 1; // stutter: missed a 60 Hz deadline
    }
    stats.frame_ms.push_back(dt_ms);
    if stats.frame_ms.len() > 600 {
        stats.frame_ms.pop_front();
    }
    if !st.built || visual.is_some_and(|v| !v.layer.lyrics) {
        return; // milkdrop mode: the visualizer is the whole picture
    }
    // One clock sample per frame, shared by every display.
    let now = Instant::now();
    let timeline = pb
        .clock
        .track_key()
        .and_then(|k| pb.timelines.get(k))
        .cloned();
    let title = pb.clock.track().map(|t| t.title.clone());
    let waiting = match pb.clock.track_key().and_then(|k| pb.states.get(k)) {
        _ if pb.clock.track().is_none() => pb
            .status
            .clone()
            .unwrap_or_else(|| "Waiting for playback…".into()),
        Some((PreparationState::Failed | PreparationState::Unsupported, _)) => {
            "Lyrics unavailable".into()
        }
        _ => "Preparing visuals…".into(),
    };
    let audio = pb.audio.levels();
    let base_opts = |p: &DisplayProfile| ComposeOptions {
        reduced_motion: settings.reduced_motion || p.reduced_motion,
        palette_shift: p.palette_shift,
        audio,
    };
    let stale = pb.clock.is_stale(now);

    // Shared canvas: compose once in world space.
    if let Some(topo) = &st.topology {
        let pos = pb.clock.lyric_position_ms(now, settings.offset_ms);
        let frame = match (&timeline, pos) {
            (Some(tl), Some(p)) if !stale => {
                compose::compose_canvas(tl, p, topo, base_opts(&DisplayProfile::default()))
            }
            _ => {
                let b = topo.displays()[topo.primary()].bounds;
                let mut f = compose::idle_frame(
                    title.as_deref(),
                    &waiting,
                    Viewport {
                        width: b.w,
                        height: b.h,
                    },
                );
                let (cx, cy) = topo.world_center(topo.primary());
                f.texts.iter_mut().for_each(|t| {
                    t.x += cx;
                    t.y += cy;
                });
                f
            }
        };
        paper.0 = frame.paper;
        apply(
            &frame,
            &st.pools[0],
            faces,
            &mut texts,
            &mut spans,
            &mut rects,
        );
        for (i, s) in st.stages.iter().enumerate() {
            let Some(d) = topo.displays().get(i) else {
                continue;
            };
            let Ok(w) = windows.get(s.window) else {
                continue;
            };
            if let Ok((mut cam, mut tf, mut proj)) = cams.get_mut(s.camera) {
                cam.clear_color = ClearColorConfig::Custom(color(frame.background));
                let (cx, cy) = topo.world_center(i);
                tf.translation = Vec3::new(cx, cy, tf.translation.z);
                if let Projection::Orthographic(o) = proj.as_mut() {
                    // Fit the display's logical rect into the window (1.0 when fullscreen on that output).
                    o.scale =
                        (d.bounds.w / w.width().max(1.0)).max(d.bounds.h / w.height().max(1.0));
                }
            }
        }
        return;
    }

    for s in &st.stages {
        let Ok(w) = windows.get(s.window) else {
            continue;
        };
        let vp = Viewport {
            width: w.width().max(1.0),
            height: w.height().max(1.0),
        };
        let pos = pb
            .clock
            .lyric_position_ms(now, settings.offset_ms + s.profile.offset_ms);
        let frame = match (&timeline, pos) {
            (Some(tl), Some(p)) if !stale => compose::compose(tl, p, vp, base_opts(&s.profile)),
            _ => compose::idle_frame(title.as_deref(), &waiting, vp),
        };
        tracing::trace!(pos = ?pos, effect = ?frame.effect, texts = frame.texts.len(), "draw");
        paper.0 = paper.0.max(frame.paper);
        apply(
            &frame,
            &st.pools[s.pool],
            faces,
            &mut texts,
            &mut spans,
            &mut rects,
        );
        if let Ok((mut cam, mut tf, mut proj)) = cams.get_mut(s.camera) {
            cam.clear_color = ClearColorConfig::Custom(color(frame.background));
            tf.translation = Vec3::new(0.0, 0.0, tf.translation.z);
            if let Projection::Orthographic(o) = proj.as_mut() {
                o.scale = 1.0;
            }
        }
    }
}

/// Apply [`Measured`]: uses the text layout Bevy measured this frame.
fn apply_measured(
    mut texts: Query<
        (&Measured, &TextLayoutInfo, &Transform, &mut GlobalTransform),
        With<PoolText>,
    >,
    mut markers: Query<&mut Sprite, With<PoolRect>>,
) {
    for (m, info, tf, mut gt) in &mut texts {
        let size = info.size / info.scale_factor.max(1e-3);
        if let Some(mut sprite) = m.marker.and_then(|e| markers.get_mut(e).ok()) {
            // Side padding like a marker stroke that overshoots the word.
            sprite.custom_size = Some(size + Vec2::new(size.y * 0.4, size.y * 0.06));
        }
        // Section 0 is the root text, section 1 the first child span.
        if m.pivot
            && let Some(run) = info.run_geometry.iter().find(|r| r.section_index == 1)
        {
            let off = size / 2.0 - run.bounds.center(); // layout y points down
            let mut t = *tf; // pool texts have no parent: global = local
            t.translation += tf.rotation * (Vec3::new(off.x, -off.y, 0.0) * tf.scale);
            *gt = GlobalTransform::from(t);
        }
    }
}

/// Paper grain and vignette: black with varying alpha, laid over the
/// background colour and under the text.
fn paper_image() -> Image {
    let (w, h) = (960u32, 540u32);
    let noise = |x: u32, y: u32, salt: u32| {
        let n = (x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ salt)
            .wrapping_mul(0xC2B2_AE3D);
        ((n ^ (n >> 15)) & 0xFFFF) as f32 / 65_535.0
    };
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (
                x as f32 / w as f32 * 2.0 - 1.0,
                y as f32 / h as f32 * 2.0 - 1.0,
            );
            let edge = (((u * u + v * v).sqrt() - 0.5) / 0.9).clamp(0.0, 1.0);
            // Short horizontal fibres plus fine grain.
            let grain = 0.6 * noise((x + y * 7) / 4, y / 2, 1) + 0.4 * noise(x, y, 2);
            let a = 0.32 * edge * edge + 0.045 * grain;
            rgba.extend([0, 0, 0, (a * 255.0) as u8]);
        }
    }
    visual_image(w, h, rgba)
}

/// How much of the current frame is printed on paper (0..1).
#[derive(Resource, Default)]
struct Paper(f32);

fn update_paper(
    paper: Res<Paper>,
    st: Res<Stages>,
    windows: Query<&Window>,
    cams: Query<&Projection>,
    mut sprites: Query<(&mut Sprite, &mut Visibility), With<PaperSprite>>,
) {
    for s in &st.stages {
        let (Ok(w), Ok((mut sprite, mut vis))) = (windows.get(s.window), sprites.get_mut(s.paper))
        else {
            continue;
        };
        sprite.color = Color::WHITE.with_alpha(paper.0);
        *vis = if paper.0 > 0.0 {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        let scale = match cams.get(s.camera) {
            Ok(Projection::Orthographic(o)) => o.scale,
            _ => 1.0,
        };
        sprite.custom_size = Some(Vec2::new(w.width(), w.height()) * scale);
    }
}

fn visual_image(width: u32, height: u32, rgba: Vec<u8>) -> Image {
    Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        // MilkDrop output is display-referred (gamma-encoded) colour.
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// Texture sub-rectangle that covers a `view`-shaped area without stretching.
fn cover_rect(tex: Vec2, view: Vec2) -> Rect {
    let (ta, va) = (tex.x / tex.y.max(1.0), view.x / view.y.max(1.0));
    if va > ta {
        let h = tex.x / va;
        Rect::new(0.0, (tex.y - h) / 2.0, tex.x, (tex.y + h) / 2.0)
    } else {
        let w = tex.y * va;
        Rect::new((tex.x - w) / 2.0, 0.0, (tex.x + w) / 2.0, tex.y)
    }
}

/// Upload the newest visualizer frame and fit each stage's sprite to its view.
fn update_visual(
    visual: Option<ResMut<Visual>>,
    mut images: ResMut<Assets<Image>>,
    st: Res<Stages>,
    windows: Query<&Window>,
    cams: Query<&Projection>,
    mut sprites: Query<&mut Sprite, With<VisualSprite>>,
) {
    let Some(mut v) = visual else {
        return;
    };
    if let Some(f) = v.layer.feed.take_frame()
        && f.rgba.len() == (f.width * f.height * 4) as usize
        && let Some(mut img) = images.get_mut(&v.image)
    {
        if img.width() == f.width && img.height() == f.height {
            img.data = Some(f.rgba);
        } else {
            *img = visual_image(f.width, f.height, f.rgba);
        }
    }
    let tex = images.get(&v.image).map_or(Vec2::ONE, |i| {
        Vec2::new(i.width() as f32, i.height() as f32)
    });
    let mut largest = Vec2::ZERO;
    for (s, e) in st.stages.iter().zip(&v.sprites) {
        let (Ok(w), Ok(mut sprite)) = (windows.get(s.window), sprites.get_mut(*e)) else {
            continue;
        };
        let scale = match cams.get(s.camera) {
            Ok(Projection::Orthographic(o)) => o.scale,
            _ => 1.0,
        };
        let view = Vec2::new(w.width(), w.height()) * scale;
        sprite.custom_size = Some(view);
        sprite.rect = Some(cover_rect(tex, view));
        largest = largest.max(Vec2::new(w.width(), w.height()));
    }
    // The visualizer thread clamps this to the configured maximum.
    let want = (largest * v.layer.render_scale.clamp(0.1, 1.0)).round();
    let want = (want.x as u32, want.y as u32);
    if want.0 > 0 && v.requested != Some(want) {
        v.layer.feed.request_size(want.0, want.1);
        v.requested = Some(want);
    }
}

// Bevy system signatures are inherently long and nested.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn overlay(
    pb: Res<Playback>,
    mut settings: ResMut<Settings>,
    st: Res<Stages>,
    cfg: Res<Cfg>,
    stats: Res<Stats>,
    link: Res<Link>,
    windows: Query<&Window>,
    cams: Query<(&Transform, &Projection), With<Camera>>,
    mut overlays: Query<
        (&mut Text2d, &mut Transform, &mut Visibility),
        (With<OverlayText>, Without<Camera>),
    >,
) {
    if settings
        .flash
        .as_ref()
        .is_some_and(|(_, until)| Instant::now() >= *until)
    {
        settings.flash = None;
    }
    let now = Instant::now();
    let text = if settings.overlay {
        let p50 = stats.percentile(0.5);
        let p95 = stats.percentile(0.95);
        let fps = if p50 > 0.0 { 1000.0 / p50 } else { 0.0 };
        let track = pb.clock.track().map_or("—".into(), |t| {
            format!("{} — {}", t.title, t.artist_line())
        });
        let pos = pb.clock.position_ms(now).unwrap_or(0);
        let tl = pb.clock.track_key().and_then(|k| pb.timelines.get(k));
        let mark = |k: &TrackKey| {
            if pb.timelines.contains_key(k) {
                "ready".to_string()
            } else {
                pb.states
                    .get(k)
                    .map_or("queued".into(), |(s, _)| format!("{s:?}").to_lowercase())
            }
        };
        let queue: Vec<String> = pb
            .queue
            .tracks
            .iter()
            .take(5)
            .map(|t| format!("  {} [{}]", t.title, mark(&t.key)))
            .collect();
        let dropped = link
            .0
            .try_lock()
            .ok()
            .and_then(|l| l.analyzer.as_ref().map(|a| a.tap().dropped_samples()))
            .unwrap_or(0);
        let mut lines = vec![
            format!(
                "SpotVisual · {} · {:?} layout",
                cfg.0.provider_label, cfg.0.layout
            ),
            format!("{fps:.0} fps · frame p50 {p50:.1} ms · p95 {p95:.1} ms"),
            track,
            format!(
                "{}:{:02} · {} · gen {} · cached handoffs {}",
                pos / 60_000,
                pos / 1000 % 60,
                if pb.clock.is_playing() {
                    "playing"
                } else {
                    "paused"
                },
                pb.clock.generation(),
                pb.handoffs
            ),
            format!(
                "offset {:+} ms · reduced motion {}",
                settings.offset_ms,
                if settings.reduced_motion { "on" } else { "off" }
            ),
            format!(
                "audio rms {:.2} · onset {:.2} · dropped {}",
                pb.audio.rms, pb.audio.onset, dropped
            ),
        ];
        if let Some(tl) = tl {
            lines.push(format!(
                "timeline {} · {} scenes{}",
                tl.planner_version,
                tl.scenes.len(),
                if !tl.lyrics_available {
                    " · no synced lyrics"
                } else if tl.estimated_words {
                    " · word timing estimated"
                } else {
                    " · word timing exact"
                }
            ));
        }
        if let Some(topo) = &st.topology {
            for (i, d) in topo.displays().iter().enumerate() {
                lines.push(format!(
                    "display {} [{}] at {:.0},{:.0} size {:.0}×{:.0}",
                    i + 1,
                    d.id,
                    d.bounds.x,
                    d.bounds.y,
                    d.bounds.w,
                    d.bounds.h
                ));
            }
        }
        lines.push("next:".into());
        lines.extend(queue);
        if let Some(n) = &cfg.0.notice {
            lines.push(n.clone());
        }
        if let Some(s) = &pb.status {
            lines.push(format!("status: {s}"));
        }
        lines.push("Tab overlay · ←/→ offset · R reduced motion · V style · C colours · F11 fullscreen · Space pause · N/P skip · [ ] seek · O/S reorder · L lyrics match · Q quit".into());
        Some(lines.join("\n"))
    } else {
        settings.flash.as_ref().map(|(m, _)| m.clone())
    };
    for (i, s) in st.stages.iter().enumerate() {
        let Ok((mut t, mut tf, mut vis)) = overlays.get_mut(s.overlay) else {
            continue;
        };
        let Some(body) = &text else {
            *vis = Visibility::Hidden;
            continue;
        };
        let Ok(w) = windows.get(s.window) else {
            continue;
        };
        let Ok((cam_tf, proj)) = cams.get(s.camera) else {
            continue;
        };
        let scale = match proj {
            Projection::Orthographic(o) => o.scale,
            _ => 1.0,
        };
        let label = if settings.overlay {
            format!("[display {}]\n{body}", i + 1)
        } else {
            body.clone()
        };
        if t.0 != label {
            t.0 = label;
        }
        tf.translation = Vec3::new(
            cam_tf.translation.x - w.width() * scale / 2.0 + 24.0 * scale,
            cam_tf.translation.y + w.height() * scale / 2.0 - 24.0 * scale,
            900.0,
        );
        tf.scale = Vec3::splat(scale);
        *vis = Visibility::Inherited;
    }
}

fn diagnostics(
    mut commands: Commands,
    cfg: Res<Cfg>,
    mut stats: ResMut<Stats>,
    st: Res<Stages>,
    mut exit: MessageWriter<AppExit>,
    primary: Query<Entity, With<PrimaryWindow>>,
) {
    let now = Instant::now();
    let started = *stats.started.get_or_insert(now);
    // Session windows, or the home window before any session is built.
    let windows: Vec<Entity> = if st.built {
        st.stages.iter().map(|s| s.window).collect()
    } else {
        primary.iter().collect()
    };
    if let Some(dir) = &cfg.0.screenshot_dir
        && !windows.is_empty()
        && stats
            .last_shot
            .is_none_or(|t| now - t >= cfg.0.screenshot_every.unwrap_or(Duration::from_secs(2)))
        && now - started >= Duration::from_secs(2)
    {
        stats.last_shot = Some(now);
        stats.shots += 1;
        for (i, w) in windows.into_iter().enumerate() {
            let path = dir.join(format!("shot-{:03}-display{}.png", stats.shots, i + 1));
            commands
                .spawn(bevy::render::view::screenshot::Screenshot::window(w))
                .observe(bevy::render::view::screenshot::save_to_disk(path));
        }
    }
    if cfg.0.exit_after.is_some_and(|d| now - started >= d) {
        tracing::info!(
            frames = stats.frames,
            p50_ms = stats.percentile(0.5),
            p95_ms = stats.percentile(0.95),
            p99_ms = stats.percentile(0.99),
            over_20ms = stats.over_20ms,
            "frame timing (last 600 frames)"
        );
        exit.write(AppExit::Success);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_keys_cycle_and_replan() {
        assert_eq!(next_of(&Theme::ALL, Theme::Mono), Theme::Vivid);
        assert_eq!(next_of(&Preset::ALL, Preset::Adaptive), Preset::Calm);
        let demo = &spotvisual_engine::demo::demo_tracks(Duration::from_secs(20))[0];
        let from = PlannerConfig::default();
        let planner = spotvisual_core::planner::ProceduralPlanner;
        let tl =
            spotvisual_core::planner::TimelinePlanner::plan(&planner, &demo.track, None, &from);
        let tl = Arc::new(tl.unwrap());
        assert!(Arc::ptr_eq(&in_style(tl.clone(), &from), &tl), "unchanged");
        let dark = PlannerConfig {
            theme: Theme::Dark,
            ..from
        };
        assert_eq!(in_style(tl, &dark).config_hash, dark.hash());
    }

    #[test]
    fn v_and_c_keys_restyle_the_loaded_timelines() {
        let demo = &spotvisual_engine::demo::demo_tracks(Duration::from_secs(20))[0];
        let style = PlannerConfig::default();
        let planner = spotvisual_core::planner::ProceduralPlanner;
        let tl =
            spotvisual_core::planner::TimelinePlanner::plan(&planner, &demo.track, None, &style);
        let mut pb = new_playback();
        pb.timelines
            .insert(demo.track.key.clone(), Arc::new(tl.unwrap()));
        let mut app = App::new();
        app.add_message::<AppExit>()
            .insert_resource(pb)
            .insert_resource(Link(Mutex::new(idle_link())))
            .insert_resource(Stages::default())
            .insert_resource(Shell {
                running: true,
                has_home: false,
            })
            .insert_resource(Settings {
                offset_ms: 0,
                reduced_motion: false,
                overlay: false,
                flash: None,
                fullscreen: false,
                device: None,
                style,
            })
            .add_systems(Update, input);
        let mut keys = ButtonInput::<KeyCode>::default();
        keys.press(KeyCode::KeyV);
        keys.press(KeyCode::KeyC);
        app.insert_resource(keys);
        app.update();
        let want = PlannerConfig {
            preset: Preset::Calm,
            theme: Theme::Dark,
            ..Default::default()
        };
        let world = app.world();
        let flash = &world.resource::<Settings>().flash;
        assert_eq!(flash.as_ref().unwrap().0, "Style: Calm · Colours: Dark");
        let tl = &world.resource::<Playback>().timelines[&demo.track.key];
        assert_eq!(tl.config_hash, want.hash());
    }

    #[test]
    fn cover_rect_crops_without_stretching() {
        let tex = Vec2::new(1280.0, 720.0);
        // Ultrawide view: full width, cropped height, centred.
        let r = cover_rect(tex, Vec2::new(2560.0, 1080.0));
        assert_eq!((r.min.x, r.max.x), (0.0, 1280.0));
        assert!((r.width() / r.height() - 2560.0 / 1080.0).abs() < 1e-3);
        assert!((r.min.y - (720.0 - r.max.y)).abs() < 1e-3);
        // 16:10 view: full height, cropped width.
        let r = cover_rect(tex, Vec2::new(1920.0, 1200.0));
        assert_eq!((r.min.y, r.max.y), (0.0, 720.0));
        assert!((r.width() / r.height() - 1.6).abs() < 1e-3);
    }
}
