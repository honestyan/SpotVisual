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
use bevy::text::{FontSource, FontWeight, LineHeight, TextLayoutInfo};
use bevy::window::{
    Monitor, MonitorSelection, PresentMode, PrimaryWindow, WindowMode, WindowRef, WindowResolution,
};
use bevy::winit::{UpdateMode, WinitSettings};
use serde::{Deserialize, Serialize};
use spotvisual_core::clock::{ClockConfig, PlaybackClock};
use spotvisual_core::compose::{
    self, ComposeOptions, CoverArt, Face, Frame, Lettering, MAX_RECTS, MAX_TEXTS, Rgba, Viewport,
};
use spotvisual_core::planner::{PlannerConfig, Preset, Theme, restyle};
use spotvisual_core::taps::{Tapper, Taps};
use spotvisual_core::timeline::{Effect, Palette, Timeline};
use spotvisual_core::topology::{DisplaySpec, DisplayTopology, GlobalRect, Rotation, ScreenSetup};
use spotvisual_core::{DisplayProfile, PreparationState, QueueSnapshot, Track, TrackKey};
use spotvisual_engine::audio::{Analyzer, AudioFeatures, MAX_DELAY_MS};
use spotvisual_engine::awake::KeepAwake;
use spotvisual_engine::local::PlayerCommand;
use spotvisual_engine::remote::Remote;
use spotvisual_engine::scheduler::SchedulerEvent;
use spotvisual_engine::watcher::EngineEvent;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod dashboard;
pub mod export;
mod extras;
mod home;
mod preview;
mod screens;
mod search;
mod shapes;

pub use home::{
    Backend, Choices, ExtractAction, ExtractLine, ExtractStatus, HomeStatus, LyricsApi, Session,
    Source, SpotifyStatus, StartRequest, Transcriber, VisualChoice, open_url,
};

const MAX_TIMELINES: usize = 12;
/// Largest font size rasterized directly (logical px).
const MAX_RASTER_PX: f32 = 384.0;
const WIDE_RASTER_PX: f32 = 192.0;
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
    /// Monitors as arranged on the home screen; missing ones as detected.
    pub screens: Vec<ScreenSetup>,
    /// Multi-monitor layouts use every monitor that is on.
    pub all_monitors: bool,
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
    /// Font of ordinary lyrics; F changes it live.
    pub lettering: Lettering,
    /// Keep the screen on while music plays.
    pub keep_awake: bool,
    /// Pause the music after this many minutes (0 = never).
    pub sleep_timer_min: u32,
    /// Bigger text, the next song and a QR code of this one.
    pub party: bool,
}

pub struct EngineLink {
    pub events: Receiver<EngineEvent>,
    pub commands: Option<Sender<PlayerCommand>>,
    pub analyzer: Option<Analyzer>,
    /// projectM layer for milkdrop/hybrid modes.
    pub visual: Option<VisualLayer>,
    /// Remembered lyric offset per playback device (Spotify).
    pub devices: Option<Saved<i64>>,
    /// Remembered lyric offset per track, added to the other offsets.
    pub songs: Option<Saved<i64>>,
    /// Songs with a look of their own; `None` once forgotten.
    pub looks: Option<Saved<Option<SongLook>>>,
    /// Word times tapped by the user, per track.
    pub taps: Option<Saved<Taps>>,
    /// Requests for album covers; answered by `EngineEvent::Cover`.
    pub covers: Option<Sender<Track>>,
    /// The phone remote, when it is turned on.
    pub remote: Option<Remote>,
}

/// Style, colours and font of one song.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongLook {
    pub preset: Preset,
    pub theme: Theme,
    pub lettering: Lettering,
    /// For the list on the home screen.
    pub title: String,
    pub artists: String,
}

/// Remembered values by device or track. The renderer updates `saved` and
/// sends each change to `save`; the receiver persists it off the render thread.
pub struct Saved<T> {
    pub saved: HashMap<String, T>,
    pub save: Sender<(String, T)>,
}

impl<T: Clone> Saved<T> {
    fn set(&mut self, key: String, value: T) {
        self.saved.insert(key.clone(), value.clone());
        let _ = self.save.send((key, value));
    }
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
        songs: None,
        looks: None,
        taps: None,
        covers: None,
        remote: None,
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

/// One font per [`Face`], in the order of `Face::ALL` (all OFL).
#[derive(Resource)]
struct Faces([FontSource; Face::ALL.len()]);

#[derive(Resource)]
struct PaperTexture(Handle<Image>);

const SERIF_FONT: &[u8] = include_bytes!("../../../assets/fonts/PlayfairDisplay.ttf");
const TYPEWRITER_FONT: &[u8] = include_bytes!("../../../assets/fonts/CourierPrime-Bold.ttf");
const HAND_FONT: &[u8] = include_bytes!("../../../assets/fonts/Caveat.ttf");
const NEON_FONT: &[u8] = include_bytes!("../../../assets/fonts/TiltNeon.ttf");
const ANTON_FONT: &[u8] = include_bytes!("../../../assets/fonts/Anton.ttf");
const UNBOUNDED_FONT: &[u8] = include_bytes!("../../../assets/fonts/Unbounded.ttf");
const BOWLBY_FONT: &[u8] = include_bytes!("../../../assets/fonts/BowlbyOne.ttf");
const ABRIL_FONT: &[u8] = include_bytes!("../../../assets/fonts/AbrilFatface.ttf");
const SLAB_FONT: &[u8] = include_bytes!("../../../assets/fonts/AlfaSlabOne.ttf");
const RIGHTEOUS_FONT: &[u8] = include_bytes!("../../../assets/fonts/Righteous.ttf");
const FREDOKA_FONT: &[u8] = include_bytes!("../../../assets/fonts/Fredoka.ttf");
const PACIFICO_FONT: &[u8] = include_bytes!("../../../assets/fonts/Pacifico.ttf");
const COMIC_FONT: &[u8] = include_bytes!("../../../assets/fonts/Bangers.ttf");
const BOARD_FONT: &[u8] = include_bytes!("../../../assets/fonts/BebasNeue.ttf");
const PIXEL_FONT: &[u8] = include_bytes!("../../../assets/fonts/PressStart2P.ttf");

/// The font file of every [`Face`], in the order of `Face::ALL`.
fn face_fonts(mut display: Option<Vec<u8>>) -> [Cow<'static, [u8]>; Face::ALL.len()] {
    Face::ALL.map(|f| match f {
        Face::Display => match display.take() {
            Some(d) => Cow::Owned(d),
            None => Cow::Borrowed(ANTON_FONT),
        },
        Face::Serif => SERIF_FONT.into(),
        Face::Typewriter => TYPEWRITER_FONT.into(),
        Face::Hand => HAND_FONT.into(),
        Face::Neon => NEON_FONT.into(),
        Face::Anton => ANTON_FONT.into(),
        Face::Unbounded => UNBOUNDED_FONT.into(),
        Face::Bowlby => BOWLBY_FONT.into(),
        Face::Abril => ABRIL_FONT.into(),
        Face::Slab => SLAB_FONT.into(),
        Face::Righteous => RIGHTEOUS_FONT.into(),
        Face::Fredoka => FREDOKA_FONT.into(),
        Face::Pacifico => PACIFICO_FONT.into(),
        Face::Comic => COMIC_FONT.into(),
        Face::Board => BOARD_FONT.into(),
        Face::Pixel => PIXEL_FONT.into(),
    })
}

fn install_faces(
    fonts: &mut Assets<Font>,
    fonts_of_faces: &[Cow<'static, [u8]>; Face::ALL.len()],
    custom_display: bool,
) -> (Handle<Font>, Faces) {
    let handle = if custom_display {
        fonts.add(Font::from_bytes(
            fonts_of_faces[Face::Display as usize].to_vec(),
        ))
    } else {
        Handle::default()
    };
    let faces = Faces(Face::ALL.map(|f| {
        FontSource::from(match f {
            Face::Display => handle.clone(),
            _ => fonts.add(Font::from_bytes(fonts_of_faces[f as usize].to_vec())),
        })
    }));
    (handle, faces)
}

/// Weight to draw a face with; only fonts with several have a choice.
fn weight(face: Face) -> FontWeight {
    match face {
        Face::Hand | Face::Unbounded | Face::Fredoka => FontWeight::BOLD,
        _ => FontWeight::NORMAL,
    }
}

/// An album cover on the graphics card.
struct ShownCover {
    image: Handle<Image>,
    aspect: f32,
    /// For the ending, which draws the cover with words.
    thumb: Option<shapes::Thumb>,
    palettes: Option<Vec<Palette>>,
    since: Instant,
}

impl ShownCover {
    fn new(c: spotvisual_engine::cover::Cover, images: &mut Assets<Image>, since: Instant) -> Self {
        Self {
            aspect: c.width as f32 / c.height.max(1) as f32,
            thumb: shapes::Thumb::new(c.width, c.height, &c.rgba),
            image: images.add(visual_image(c.width, c.height, c.rgba)),
            palettes: c.palettes,
            since,
        }
    }
}

#[derive(Resource)]
struct Playback {
    clock: PlaybackClock,
    /// As planned by the engine.
    raw: HashMap<TrackKey, Arc<Timeline>>,
    /// In the current style, with tapped words and cover colours.
    timelines: HashMap<TrackKey, Arc<Timeline>>,
    /// `None` when a track's cover could not be read.
    covers: HashMap<TrackKey, Option<ShownCover>>,
    covers_asked: HashSet<TrackKey>,
    /// Track whose successor was announced.
    next_shown: Option<TrackKey>,
    inserted: VecDeque<TrackKey>,
    states: HashMap<TrackKey, (PreparationState, Option<String>)>,
    queue: QueueSnapshot,
    status: Option<String>,
    last_generation: u64,
    audio: AudioFeatures,
    handoffs: u64,
    /// Track whose lyrics timing was last announced on screen.
    announced: Option<TrackKey>,
    /// Since when nothing plays.
    paused: Option<Instant>,
}

#[derive(Resource)]
struct Settings {
    /// Offset for everything, or for this device when those are saved.
    offset_ms: i64,
    /// Added for the current track only.
    song_offset_ms: i64,
    reduced_motion: bool,
    overlay: bool,
    /// Short message and when it disappears.
    flash: Option<(String, Instant)>,
    fullscreen: bool,
    /// Current playback device, when per-device offsets are on.
    device: Option<String>,
    style: PlannerConfig,
    lettering: Lettering,
    /// The current song has a look of its own.
    look: Option<SongLook>,
    help: bool,
    timer: SleepTimer,
    tap: Option<Tapping>,
    party: bool,
    /// The QR code of the phone remote is on screen.
    remote_code: bool,
    /// Lyrics search on screen.
    search: Option<search::Search>,
    publish: Option<(TrackKey, spotvisual_engine::lrclib::Submission, usize)>,
    /// Set once the user changes how long visuals wait for the speakers.
    beat_delay_ms: Option<u32>,
}

impl Settings {
    fn total_offset(&self) -> i64 {
        self.offset_ms + self.song_offset_ms
    }

    /// Style and font of the current song.
    fn effective(&self) -> (PlannerConfig, Lettering) {
        let look = self.look.as_ref();
        let lettering = look.map_or(self.lettering, |l| l.lettering);
        (with_look(&self.style, look), lettering)
    }

    fn effective_label(&self) -> String {
        let (style, lettering) = self.effective();
        look_label(style.preset, style.theme, lettering)
    }
}

fn with_look(style: &PlannerConfig, look: Option<&SongLook>) -> PlannerConfig {
    let (preset, theme) = look.map_or((style.preset, style.theme), |l| (l.preset, l.theme));
    PlannerConfig {
        preset,
        theme,
        mix: style.mix,
    }
}

fn look_label(preset: Preset, theme: Theme, lettering: Lettering) -> String {
    format!(
        "{} · {} · {}",
        preset.label(),
        theme.label(),
        lettering.label()
    )
}

/// Pauses the music and lets the screen go off after a while.
#[derive(Default)]
struct SleepTimer {
    minutes: u32,
    ends: Option<Instant>,
    warned: bool,
    /// Ran out: the screen may sleep even if the pause request fails.
    done: bool,
}

impl SleepTimer {
    const STEPS: [u32; 7] = [0, 15, 30, 45, 60, 90, 120];
    const WARNING: Duration = Duration::from_secs(60);

    fn new(minutes: u32, now: Instant) -> Self {
        Self {
            minutes,
            ends: (minutes > 0).then(|| now + Duration::from_secs(u64::from(minutes) * 60)),
            ..default()
        }
    }

    /// The next longer time, or off after the longest.
    fn next(&self, now: Instant) -> Self {
        let minutes = Self::STEPS.into_iter().find(|m| *m > self.minutes);
        Self::new(minutes.unwrap_or(0), now)
    }

    fn label(&self) -> String {
        match self.minutes {
            0 => "Sleep timer off".into(),
            m => format!("Sleep timer: pause in {m} minutes"),
        }
    }
}

/// Tap to sync in progress.
struct Tapping {
    track: TrackKey,
    tapper: Tapper,
    /// Playback generation, to notice jumps.
    generation: u64,
}

/// Largest lyrics offset of a single song.
const MAX_SONG_OFFSET_MS: i64 = 300_000;

/// Every key of a session, for the on-screen help and the home screen.
const KEYS: [(&str, &str); 24] = [
    ("Space", "play / pause"),
    ("N / P", "next / previous song"),
    ("[ / ]", "back / forward 5 seconds"),
    ("V", "next style"),
    ("C", "next colours"),
    ("F", "next font"),
    (
        "D",
        "own look for this song on / off (or Shift with V, C, F)",
    ),
    ("B", "party mode: big text, next song, QR code"),
    ("M", "phone remote: show its QR code"),
    ("T", "sleep timer: pause the song later"),
    ("W", "tap to sync: time every word yourself"),
    ("U", "preview saved taps for public upload to LRCLIB"),
    (
        "\u{2190} / \u{2192}",
        "lyrics later / earlier (Shift: bigger step)",
    ),
    ("Ctrl + \u{2190} / \u{2192}", "the same, for this song only"),
    ("A", "the first line starts now (Shift: undo)"),
    ("L", "try another lyrics match"),
    ("Shift + L", "find lyrics by title and artist"),
    (
        "Alt + \u{2190} / \u{2192}",
        "beat later / earlier, for late speakers",
    ),
    ("R", "reduced motion"),
    ("O / S", "reorder the queue"),
    ("Tab", "technical details"),
    ("F11", "fullscreen"),
    ("H", "these keys"),
    ("Esc / Q", "back / quit"),
];

fn help() -> String {
    let rows: Vec<String> = KEYS.iter().map(|(k, d)| format!("{k}   {d}")).collect();
    format!("KEYS\n\n{}", rows.join("\n"))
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
        let hint = if matches {
            " · Shift + L: find some"
        } else {
            ""
        };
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
    /// Next song and QR code (party mode).
    note: Entity,
    code: Entity,
    paper: Entity,
    monitor: Option<Entity>,
}

struct Pool {
    texts: Vec<(Entity, [Entity; 2])>,
    rects: Vec<Entity>,
    /// Highlighter behind the frame's marked text.
    marker: Entity,
    cover: Entity,
    /// Shapes under and over the texts.
    sheets: [Entity; 2],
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

#[derive(Component)]
struct OverlayBack;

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

const HOME_SIZE: (u32, u32) = (1360, 850);

fn settings_from(cfg: &RenderConfig) -> Settings {
    Settings {
        offset_ms: cfg.global_offset_ms,
        reduced_motion: cfg.reduced_motion,
        overlay: false,
        flash: None,
        fullscreen: cfg.fullscreen,
        device: None,
        style: cfg.style.clone(),
        lettering: cfg.lettering,
        look: None,
        song_offset_ms: 0,
        help: false,
        timer: SleepTimer::new(cfg.sleep_timer_min, Instant::now()),
        tap: None,
        party: cfg.party,
        remote_code: false,
        search: None,
        publish: None,
        beat_delay_ms: None,
    }
}

/// The engine's timeline in the wanted style, with the user's own word times
/// and the colours of the cover. The engine keeps planning in the style it
/// started with; planning again takes well under a millisecond.
fn styled(
    raw: &Arc<Timeline>,
    style: &PlannerConfig,
    taps: Option<&Taps>,
    cover: Option<&[Palette]>,
) -> Arc<Timeline> {
    let taps = taps.filter(|t| t.source == raw.source_fingerprint && !t.lines.is_empty());
    let cover = cover.filter(|_| style.theme == Theme::Album);
    if taps.is_none() && cover.is_none() && raw.config_hash == style.hash() {
        return raw.clone();
    }
    let mut tl = Timeline::clone(raw);
    if let Some(t) = taps {
        tl.lines = t.apply(&raw.lines);
    }
    match restyle(&tl, style, cover) {
        Ok(t) => Arc::new(t),
        Err(e) => {
            tracing::warn!("could not change the style: {e}");
            raw.clone()
        }
    }
}

fn saved_look<'a>(link: &'a EngineLink, key: &TrackKey) -> Option<&'a SongLook> {
    let looks = link.looks.as_ref()?;
    looks.saved.get(&key.to_string())?.as_ref()
}

impl Playback {
    /// Plan the loaded timelines (or only `only`) again.
    fn restyle(&mut self, only: Option<&TrackKey>, style: &PlannerConfig, link: &EngineLink) {
        for (key, raw) in &self.raw {
            if only.is_some_and(|o| o != key) {
                continue;
            }
            let look = saved_look(link, key);
            let taps = link.taps.as_ref();
            let taps = taps.and_then(|t| t.saved.get(&key.to_string()));
            let cover = self.covers.get(key).and_then(Option::as_ref);
            let cover = cover.and_then(|c| c.palettes.as_deref());
            let tl = styled(raw, &with_look(style, look), taps, cover);
            self.timelines.insert(key.clone(), tl);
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
        raw: HashMap::new(),
        covers: HashMap::new(),
        covers_asked: HashSet::new(),
        next_shown: None,
        timelines: HashMap::new(),
        inserted: VecDeque::new(),
        states: HashMap::new(),
        queue: QueueSnapshot::default(),
        status: None,
        last_generation: 0,
        audio: AudioFeatures::default(),
        handoffs: 0,
        announced: None,
        paused: None,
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
        doomed.extend([s.camera, s.overlay, s.note, s.code]);
        if Some(s.window) != primary {
            doomed.push(s.window);
        }
    }
    for p in &st.pools {
        doomed.extend(p.texts.iter().map(|(root, _)| *root));
        doomed.extend(&p.rects);
        doomed.extend([p.marker, p.cover]);
        doomed.extend(p.sheets);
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
    let first = cfg.displays.first().cloned().unwrap_or_default();
    let primary = Window {
        title: "SpotVisual — See the sound".into(),
        // The desktop finds the icon of the app by this name.
        name: Some("spotvisual".into()),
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
    let custom_display = cfg.font.is_some();
    let fonts_of_faces = face_fonts(cfg.font.clone());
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
    .insert_resource(Awake {
        screen: KeepAwake::start(),
        held: false,
    })
    .insert_resource(shapes::Outlines::new(fonts_of_faces.clone()))
    .add_systems(Startup, shapes::setup)
    .add_systems(
        Startup,
        move |mut fonts: ResMut<Assets<Font>>,
              mut images: ResMut<Assets<Image>>,
              mut commands: Commands| {
            let (handle, faces) = install_faces(&mut fonts, &fonts_of_faces, custom_display);
            commands.insert_resource(faces);
            commands.insert_resource(FontHandle(handle));
            commands.insert_resource(PaperTexture(images.add(paper_image())));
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
            extras::remote_input,
            input,
            search::control,
            sleep_and_wake,
            draw,
            update_visual,
            update_paper,
            overlay,
            extras::party_corners,
            search::panel,
            diagnostics,
        )
            .chain(),
    );
    // After layout and transform propagation, so the shift uses this frame's
    // measured text and lands before rendering.
    app.add_systems(
        PostUpdate,
        (apply_measured, fit_overlay_back)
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
    let mut rects: Vec<Entity> = (0..MAX_RECTS + 2)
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
    let marker = rects.pop().expect("MAX_RECTS + 2 rects");
    let cover = rects.pop().expect("MAX_RECTS + 2 rects");
    Pool {
        texts,
        rects,
        marker,
        cover,
        sheets: shapes::spawn_sheets(commands, &layers),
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
            Anchor::TOP_LEFT,
            RenderLayers::layer(layer),
            Transform::from_xyz(0.0, 0.0, 900.0),
            Visibility::Hidden,
            // Readable on light backgrounds too (paper, vivid palettes). A
            // TextBackgroundColor has the depth of its text and can cover it.
            children![(
                OverlayBack,
                Sprite::from_color(Color::srgba(0.0, 0.0, 0.0, 0.7), Vec2::ZERO),
                Anchor::TOP_LEFT,
                RenderLayers::layer(layer),
                Transform::from_xyz(-8.0, 6.0, -1.0),
            )],
        ))
        .id()
}

/// Fit the dark plate behind the overlay to its text.
fn fit_overlay_back(
    texts: Query<(&TextLayoutInfo, &Children), With<OverlayText>>,
    mut plates: Query<&mut Sprite, With<OverlayBack>>,
) {
    for (layout, children) in &texts {
        for child in children {
            if let Ok(mut plate) = plates.get_mut(*child) {
                let size = layout.size / layout.scale_factor.max(0.1);
                plate.custom_size = Some(size + Vec2::new(16.0, 12.0));
            }
        }
    }
}

/// Topology of the stages' monitors as arranged by the user, else as detected.
fn topology_from_monitors(
    monitors: &[(Entity, Monitor)],
    stages: &[Stage],
    cfg: &RenderConfig,
) -> Option<DisplayTopology> {
    let plain: Vec<Monitor> = monitors.iter().map(|(_, m)| m.clone()).collect();
    let arranged = screens::arrange(&plain, &cfg.screens);
    let specs: Vec<DisplaySpec> = stages
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let at = s
                .monitor
                .and_then(|e| monitors.iter().position(|(me, _)| *me == e));
            match at {
                Some(m) => screens::spec(i, &arranged[m]),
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
    match DisplayTopology::new(specs, cfg.bezel_gap) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("invalid monitor topology ({e}); falling back to one display");
            None
        }
    }
}

/// Monitors (by index) the stages go to, and their profiles.
fn stage_plan(cfg: &RenderConfig, monitors: &[Monitor]) -> Vec<(DisplayProfile, Option<usize>)> {
    let on: Vec<usize> = screens::arrange(monitors, &cfg.screens)
        .iter()
        .enumerate()
        .filter(|(_, s)| s.setup.on)
        .map(|(i, _)| i)
        .collect();
    let single = cfg.layout == LayoutMode::Single;
    let wanted = match () {
        _ if single => 1,
        _ if cfg.all_monitors && cfg.fullscreen => on.len().max(1),
        _ => cfg.displays.len().max(1),
    };
    let available = on.len().max(1);
    let n = if cfg.fullscreen && wanted > available {
        tracing::warn!(
            "{wanted} displays requested but {available} monitor(s) found; using {available}"
        );
        available
    } else {
        wanted
    };
    (0..n)
        .map(|i| {
            let profile = cfg.displays.get(i).cloned().unwrap_or(DisplayProfile {
                palette_shift: i as u8,
                ..default()
            });
            let wish = profile
                .monitor
                .filter(|m| !cfg.all_monitors && *m < monitors.len());
            (profile, wish.or_else(|| on.get(i).copied()))
        })
        .collect()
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
    let plain: Vec<Monitor> = mons.iter().map(|(_, m)| m.clone()).collect();
    let plan = stage_plan(cfg, &plain);
    let n = plan.len();
    let shared = cfg.layout == LayoutMode::SharedCanvas && n > 1;
    if shared {
        st.pools.push(spawn_pool(&mut commands, 0, &font.0));
    }
    for (i, (profile, on)) in plan.into_iter().enumerate() {
        let mon_idx = on.unwrap_or(i);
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
                    name: Some("spotvisual".into()),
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
        let note = spawn_overlay(&mut commands, overlay_layer, &font.0);
        let code = commands
            .spawn((extras::qr_sprite(), RenderLayers::layer(overlay_layer)))
            .id();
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
            note,
            code,
            paper,
            monitor,
        });
    }
    if shared {
        st.topology = match &cfg.topology_override {
            Some(specs) => DisplayTopology::new(specs.clone(), cfg.bezel_gap)
                .map_err(|e| tracing::warn!("invalid topology override: {e}"))
                .ok(),
            None => topology_from_monitors(&mons, &st.stages, cfg),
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
        let topo = topology_from_monitors(&mons, &st.stages, &cfg.0);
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
    mut images: ResMut<Assets<Image>>,
) {
    let Ok(mut link) = link.0.try_lock() else {
        return;
    };
    let link = &mut *link;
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
                if before != after {
                    settings.song_offset_ms = after
                        .as_ref()
                        .and_then(|k| link.songs.as_ref()?.saved.get(&k.to_string()))
                        .copied()
                        .unwrap_or(0);
                    let look = after.as_ref().and_then(|k| saved_look(link, k));
                    settings.look = look.cloned();
                    if let Some(t) = settings.tap.take() {
                        save_taps(t, &mut pb, &mut settings, link);
                    }
                }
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
                // Tapping goes by line and word numbers: stop on other lyrics.
                let old = pb.raw.insert(key.clone(), timeline.clone());
                if settings.tap.as_ref().is_some_and(|t| t.track == key)
                    && old.is_some_and(|o| o.source_fingerprint != timeline.source_fingerprint)
                {
                    settings.tap = None;
                }
                pb.restyle(Some(&key), &settings.style, link);
                if !pb.inserted.contains(&key) {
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
                        pb.raw.remove(&k);
                        pb.covers.remove(&k);
                        pb.covers_asked.remove(&k);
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
            EngineEvent::Cover(key, cover) => {
                let shown = cover.map(|c| ShownCover::new(c, &mut images, now));
                pb.covers.insert(key.clone(), shown);
                pb.restyle(Some(&key), &settings.style, link);
            }
            EngineEvent::LyricsFound { text, found } => {
                if let Some(s) = &mut settings.search {
                    s.answer(&text, found);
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
        let mut msg = lyrics_badge(tl, lyrics_matches);
        if settings.song_offset_ms != 0 {
            msg += &format!(" · this song {:+} ms", settings.song_offset_ms);
        }
        if pb.announced.is_none() {
            msg += " · H: all keys";
        }
        flash(&mut settings, msg, Duration::from_secs(4));
        pb.announced = current.clone();
    }
    // Covers of this song and the next one.
    if let Some(tx) = &link.covers {
        let playing = pb.clock.track().into_iter();
        let wanted: Vec<Track> = playing
            .chain(pb.queue.tracks.first())
            .filter(|t| t.art.is_some() && !pb.covers_asked.contains(&t.key))
            .cloned()
            .collect();
        for track in wanted {
            pb.covers_asked.insert(track.key.clone());
            let _ = tx.send(track);
        }
    }
    // What comes next, during the closing card.
    let closing = current
        .as_ref()
        .and_then(|k| pb.timelines.get(k))
        .and_then(|tl| {
            let i = tl.scene_at(pb.clock.lyric_position_ms(now, 0)?)?;
            Some(tl.scenes[i].effect == Effect::Outro)
        });
    if closing == Some(true)
        && !settings.party // it is on screen all the time
        && pb.next_shown != current
        && let Some(next) = pb.queue.tracks.first()
    {
        let msg = format!("Next: {} — {}", next.title, next.artist_line());
        flash(&mut settings, msg, Duration::from_secs(5));
        pb.next_shown = current;
    }
    let generation = pb.clock.generation();
    let playing = pb.clock.is_playing();
    pb.paused = if playing {
        None
    } else {
        pb.paused.or(Some(now))
    };
    if let Some(an) = link.analyzer.as_mut() {
        if !playing || (generation != pb.last_generation && !an.live) {
            an.flush(); // stale audio after seek/skip/pause
        }
        pb.audio = an.update(time.delta_secs());
        if let Some(v) = &visual {
            v.layer.feed.push_pcm(an.fresh_samples().collect());
        }
    }
    pb.last_generation = generation;
    let at = pb.clock.lyric_position_ms(now, settings.total_offset());
    if let (Some(t), Some(at)) = (&mut settings.tap, at)
        && t.generation != generation
        && let Some(raw) = pb.raw.get(&t.track)
    {
        t.tapper.restart(&raw.lines, at);
        t.generation = generation;
    }
}

/// Keep the tapped times and show the song with them.
fn save_taps(t: Tapping, pb: &mut Playback, settings: &mut Settings, link: &mut EngineLink) {
    let Some(store) = &mut link.taps else { return };
    let n = t.tapper.taps.lines.len();
    store.set(t.track.to_string(), t.tapper.taps);
    pb.restyle(Some(&t.track), &settings.style, link);
    let msg = format!("Your timing of {n} lines is saved for this song");
    flash(settings, msg, Duration::from_secs(4));
}

/// Keys while tapping along; the other keys rest.
fn tap_input(
    keys: &ButtonInput<KeyCode>,
    pb: &mut Playback,
    settings: &mut Settings,
    link: &mut EngineLink,
) {
    let Some(mut t) = settings.tap.take() else {
        return;
    };
    let Some(raw) = pb.raw.get(&t.track).cloned() else {
        return;
    };
    let offset = settings.total_offset();
    let at = pb.clock.lyric_position_ms(Instant::now(), offset);
    if keys.just_pressed(KeyCode::Escape) {
        flash(settings, "Tap to sync: nothing saved".into(), FLASH);
        return;
    }
    if keys.just_pressed(KeyCode::KeyW) {
        save_taps(t, pb, settings, link);
        return;
    }
    if keys.just_pressed(KeyCode::Delete) {
        t.tapper.taps.lines.clear();
        flash(
            settings,
            "All taps of this song forgotten. W: save".into(),
            FLASH,
        );
    }
    if keys.just_pressed(KeyCode::Backspace) {
        // The line being tapped, or the one just finished.
        let i = t.tapper.line - usize::from(t.tapper.word == 0 && t.tapper.line > 0);
        if let (Some(line), Some(at)) = (raw.lines.get(i), at) {
            let back = line.start_ms as i64 - 2_500 - at as i64;
            if let Some(tx) = &link.commands {
                let _ = tx.send(PlayerCommand::SeekBy(back.min(0)));
            }
            t.tapper.restart(&raw.lines, line.start_ms);
        }
    }
    if keys.just_pressed(KeyCode::Space)
        && let Some(at) = at
    {
        t.tapper.tap(&raw.lines, at);
    }
    settings.tap = Some(t);
}

fn start_tapping(pb: &Playback, settings: &mut Settings, link: &EngineLink) {
    let raw = pb.clock.track_key().and_then(|k| pb.raw.get(k));
    let at = pb
        .clock
        .lyric_position_ms(Instant::now(), settings.total_offset());
    let (Some(raw), Some(at), Some(store)) =
        (raw.filter(|r| r.lyrics_available), at, link.taps.as_ref())
    else {
        flash(
            settings,
            "Tap to sync needs a song with synced lines".into(),
            FLASH,
        );
        return;
    };
    let earlier = store.saved.get(&raw.track_key.to_string()).cloned();
    let taps = earlier
        .filter(|t| t.source == raw.source_fingerprint)
        .unwrap_or(Taps {
            source: raw.source_fingerprint.clone(),
            ..default()
        });
    settings.help = false;
    settings.tap = Some(Tapping {
        track: raw.track_key.clone(),
        tapper: Tapper::new(&raw.lines, at, taps),
        generation: pb.clock.generation(),
    });
}

#[derive(Resource)]
struct Awake {
    screen: KeepAwake,
    held: bool,
}

/// Run the sleep timer, and hold the screen on only while music plays.
fn sleep_and_wake(
    mut awake: ResMut<Awake>,
    mut settings: ResMut<Settings>,
    pb: Res<Playback>,
    cfg: Res<Cfg>,
    shell: Res<Shell>,
    link: Res<Link>,
    keys: Res<ButtonInput<KeyCode>>,
) {
    let playing = shell.running && pb.clock.is_playing();
    let now = Instant::now();
    if let Some(ends) = settings.timer.ends.filter(|_| shell.running) {
        if now >= ends {
            settings.timer = SleepTimer {
                done: true,
                ..default()
            };
            if playing
                && let Ok(l) = link.0.lock()
                && let Some(tx) = &l.commands
            {
                let _ = tx.send(PlayerCommand::Pause);
            }
            let msg = "Sleep timer: paused. The screen may turn off now.";
            flash(&mut settings, msg.into(), Duration::from_secs(10));
        } else if now + SleepTimer::WARNING >= ends && !settings.timer.warned {
            settings.timer.warned = true;
            let msg = "Sleep timer: pausing in 1 minute. T: more time";
            flash(&mut settings, msg.into(), Duration::from_secs(10));
        }
    }
    // Someone is there again.
    if settings.timer.done && (!playing || keys.get_just_pressed().next().is_some()) {
        settings.timer.done = false;
    }
    let hold = playing && cfg.0.keep_awake && !settings.timer.done;
    if hold != awake.held {
        awake.held = hold;
        awake.screen.set(hold);
    }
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
    mut home: Option<ResMut<home::Home>>,
    cfg: Res<Cfg>,
) {
    if !shell.running {
        return; // home screen: keys belong to the UI
    }
    if settings.search.is_some() {
        return; // `search::control` has the keys
    }
    if let Some((key, draft, mut page)) = settings.publish.take() {
        if keys.just_pressed(KeyCode::Escape) || pb.clock.track_key() != Some(&key) {
            return;
        }
        if keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter]) {
            let sent = link
                .0
                .lock()
                .ok()
                .and_then(|l| {
                    l.commands
                        .as_ref()?
                        .send(PlayerCommand::PublishLyrics(draft))
                        .ok()
                })
                .is_some();
            let text = if sent {
                "Publishing to LRCLIB…"
            } else {
                "Could not start LRCLIB upload."
            };
            flash(&mut settings, text.into(), Duration::from_secs(4));
            return;
        }
        if keys.just_pressed(KeyCode::ArrowUp) {
            page = page.saturating_sub(1);
        }
        if keys.just_pressed(KeyCode::ArrowDown) {
            page = (page + 1).min(draft.lines().len() - 1);
        }
        settings.publish = Some((key, draft, page));
        return;
    }
    if settings.tap.is_some() {
        if let Ok(mut l) = link.0.lock() {
            tap_input(&keys, &mut pb, &mut settings, &mut l);
        }
        return;
    }
    if keys.any_just_pressed([KeyCode::KeyH, KeyCode::Slash]) {
        settings.help = !settings.help;
    } else if keys.just_pressed(KeyCode::Escape) && (settings.help || settings.remote_code) {
        settings.help = false;
        settings.remote_code = false;
        return;
    }
    if keys.just_pressed(KeyCode::KeyM) {
        let on = link.0.lock().is_ok_and(|l| l.remote.is_some());
        settings.remote_code = on && !settings.remote_code;
        if !on {
            let msg = "The phone remote is off. Turn it on on the home screen or in config.toml";
            flash(&mut settings, msg.into(), Duration::from_secs(4));
        }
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
    let change = i64::from(keys.just_pressed(KeyCode::ArrowRight))
        - i64::from(keys.just_pressed(KeyCode::ArrowLeft));
    let beat = keys.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
    if change != 0 && beat {
        let mut l = link.0.lock().ok();
        let msg = match l.as_mut().and_then(|l| l.analyzer.as_mut()) {
            Some(an) => {
                let ms = i64::from(an.delay_ms()) - change * step;
                an.set_delay_ms(ms.clamp(0, i64::from(MAX_DELAY_MS)) as u32);
                settings.beat_delay_ms = Some(an.delay_ms());
                format!("Beat {} ms after the sound", an.delay_ms())
            }
            None => "Turn on \"Move with the music\" in the settings first".into(),
        };
        if let Some(h) = &mut home {
            h.save_session(&settings);
        }
        flash(&mut settings, msg, FLASH);
    }
    if change != 0
        && !beat
        && let Ok(mut l) = link.0.lock()
    {
        let song_only = keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]);
        let old = if song_only {
            settings.song_offset_ms
        } else {
            settings.offset_ms
        };
        // One song may need a lot: a video can start with a long intro.
        let most = if song_only {
            MAX_SONG_OFFSET_MS
        } else {
            10_000
        };
        let o = (old + change * step).clamp(-most, most);
        let label = match o {
            1.. => "earlier",
            0 => "neutral",
            _ => "later",
        };
        let mut saved = "";
        let what = if song_only {
            settings.song_offset_ms = o;
            if let (Some(key), Some(songs)) = (pb.clock.track_key(), &mut l.songs) {
                songs.set(key.to_string(), o);
                saved = " · saved for this song";
            }
            "This song"
        } else {
            settings.offset_ms = o;
            if let (Some(dev), Some(devices)) = (settings.device.clone(), &mut l.devices) {
                devices.set(dev, o);
                saved = " · saved for this device";
            }
            "Lyrics offset"
        };
        let msg = format!("{what} {o:+} ms ({label}){saved}");
        flash(&mut settings, msg, FLASH);
    }
    if keys.just_pressed(KeyCode::KeyA) {
        let undo = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
        let key = pb.clock.track_key();
        let first = key
            .and_then(|k| pb.timelines.get(k))
            .and_then(|tl| tl.lines.first());
        let heard = pb.clock.lyric_position_ms(Instant::now(), 0);
        let msg = if let (Some(key), Some(line), Some(heard)) = (key, first, heard) {
            let o = if undo {
                0
            } else {
                (line.start_ms as i64 - heard as i64 - settings.offset_ms)
                    .clamp(-MAX_SONG_OFFSET_MS, MAX_SONG_OFFSET_MS)
            };
            settings.song_offset_ms = o;
            if let Ok(mut l) = link.0.lock()
                && let Some(songs) = &mut l.songs
            {
                songs.set(key.to_string(), o);
            }
            if undo {
                "Lyrics start as in the song again".into()
            } else {
                format!("First line starts now ({o:+} ms) · saved for this song")
            }
        } else {
            "This song has no timed lyrics".into()
        };
        flash(&mut settings, msg, FLASH);
    }
    if keys.just_pressed(KeyCode::KeyT) {
        settings.timer = settings.timer.next(Instant::now());
        let msg = settings.timer.label();
        flash(&mut settings, msg, Duration::from_secs(3));
    }
    if keys.just_pressed(KeyCode::KeyU) {
        let draft = (|| {
            let track = pb.clock.track().ok_or("No active song.")?;
            if track.key.namespace == "demo" {
                return Err("Demo songs cannot be published.".into());
            }
            let l = link.0.lock().map_err(|_| "No active engine.")?;
            let raw = pb
                .raw
                .get(&track.key)
                .filter(|t| t.lyrics_available)
                .ok_or("This song has no synced lyrics.")?;
            let taps = l
                .taps
                .as_ref()
                .and_then(|s| s.saved.get(&track.key.to_string()))
                .filter(|t| t.source == raw.source_fingerprint && !t.lines.is_empty())
                .ok_or("Save taps with W before publishing.")?;
            let lines = taps.apply(&raw.lines);
            if !taps.lines.iter().any(|(&i, starts)| {
                lines.get(i as usize).is_some_and(|l| {
                    l.words.len() == starts.len()
                        && l.words.iter().zip(starts).all(|(w, at)| {
                            w.start_ms == *at
                                && w.accuracy == spotvisual_core::lyrics::TimingAccuracy::Exact
                        })
                })
            }) {
                return Err("No saved taps fit these lyrics.".into());
            }
            let draft = spotvisual_engine::lrclib::Submission::new(track, lines)?;
            Ok((track.key.clone(), draft, 0))
        })();
        match draft {
            Ok(draft) => settings.publish = Some(draft),
            Err(e) => flash(&mut settings, e, Duration::from_secs(4)),
        }
        return;
    }
    if keys.just_pressed(KeyCode::KeyW)
        && let Ok(l) = link.0.lock()
    {
        start_tapping(&pb, &mut settings, &l);
    }
    if keys.just_pressed(KeyCode::KeyR) {
        settings.reduced_motion = !settings.reduced_motion;
        let m = if settings.reduced_motion { "on" } else { "off" };
        flash(&mut settings, format!("Reduced motion {m}"), FLASH);
    }
    let change = [KeyCode::KeyV, KeyCode::KeyC, KeyCode::KeyF].map(|k| keys.just_pressed(k));
    let own = keys.just_pressed(KeyCode::KeyD);
    if (own || change.contains(&true))
        && let Ok(mut l) = link.0.lock()
    {
        change_look(change, own, shift, &mut pb, &mut settings, &mut l);
        if let Some(h) = &mut home {
            h.save_session(&settings);
        }
    }
    if keys.just_pressed(KeyCode::KeyB) {
        settings.party = !settings.party;
        if let Some(h) = &mut home {
            h.save_session(&settings);
        }
        let m = if settings.party { "on" } else { "off" };
        flash(&mut settings, format!("Party mode {m}"), FLASH);
    }
    if keys.just_pressed(KeyCode::KeyL) {
        if !shift {
            send(PlayerCommand::NextLyricsMatch);
        } else if let Some(track) = pb.clock.track().filter(|_| cfg.0.lyrics_matches) {
            let (search, ask) = search::Search::open(track.clone());
            settings.search = Some(search);
            settings.help = false;
            send(ask);
        } else {
            let msg = "Finding lyrics needs online lyrics, and Spotify or another player";
            flash(&mut settings, msg.into(), Duration::from_secs(4));
        }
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

/// V, C and F change the look of all songs, or only of this one when it has
/// its own or Shift is held. D gives this song its own look or takes it away.
fn change_look(
    [style, colours, font]: [bool; 3],
    own: bool,
    shift: bool,
    pb: &mut Playback,
    settings: &mut Settings,
    link: &mut EngineLink,
) {
    let track = pb.clock.track().cloned();
    let (mut now, mut lettering) = settings.effective();
    if style {
        now.preset = next_of(&Preset::ALL, now.preset);
    }
    if colours {
        now.theme = next_of(&Theme::ALL, now.theme);
    }
    if font {
        lettering = next_of(&Lettering::ALL, lettering);
    }
    let had = settings.look.is_some();
    let (Some(track), Some(looks), true) = (track, &mut link.looks, own || shift || had) else {
        if own || shift {
            let msg = "Play a song first to give it its own look";
            return flash(settings, msg.into(), FLASH);
        }
        settings.style = now;
        settings.lettering = lettering;
        pb.restyle(None, &settings.style, link);
        return flash(settings, settings.effective_label(), FLASH);
    };
    settings.look = (!own || !had).then(|| SongLook {
        preset: now.preset,
        theme: now.theme,
        lettering,
        title: track.title.clone(),
        artists: track.artist_line(),
    });
    looks.set(track.key.to_string(), settings.look.clone());
    pb.restyle(Some(&track.key), &settings.style, link);
    let what = match settings.look {
        Some(_) => "Own look, saved for this song",
        None => "Same look as other songs again",
    };
    let msg = format!("{what}: {}", settings.effective_label());
    flash(settings, msg, Duration::from_secs(3));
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

#[allow(clippy::too_many_arguments)]
fn apply(
    frame: &Frame,
    cover: Option<&ShownCover>,
    pool: &Pool,
    faces: &Faces,
    texts: &mut TextQ,
    spans: &mut SpanQ,
    rects: &mut RectQ,
    painter: &mut shapes::Painter,
) {
    painter.paint(frame, pool, cover.and_then(|c| c.thumb.as_ref()));
    let cover = cover.map(|c| &c.image);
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
        // East Asian text has thousands of different glyphs: few sizes for it.
        let wide = item.spans.iter().any(|s| s.text.contains(compose::is_wide));
        let raster = if wide {
            let steps = [48.0, 96.0, WIDE_RASTER_PX];
            steps
                .into_iter()
                .find(|s| item.size_px <= *s)
                .unwrap_or(WIDE_RASTER_PX)
        } else {
            item.size_px.round().clamp(8.0, MAX_RASTER_PX)
        };
        let size = FontSize::Px(raster);
        let extra_scale = item.size_px.max(8.0) / raster;
        if text.0 != item.spans[0].text {
            text.0.clear();
            text.0.push_str(item.spans[0].text);
        }
        if font.font_size != size {
            font.font_size = size;
        }
        let face = &faces.0[item.face as usize];
        let weight = weight(item.face);
        if font.font != *face {
            font.font = face.clone();
            font.weight = weight;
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
                    sfont.weight = weight;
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
    if let Ok((mut sprite, mut tf, mut vis)) = rects.get_mut(pool.cover) {
        match (frame.cover.filter(|r| r.color.a > 0.0), cover) {
            (Some(r), Some(image)) => {
                if sprite.image != *image {
                    sprite.image = image.clone();
                }
                sprite.color = color(r.color);
                sprite.custom_size = Some(Vec2::new(r.w, r.h));
                *tf = Transform::from_xyz(r.x, r.y, 5.0);
                *vis = Visibility::Inherited;
            }
            _ => *vis = Visibility::Hidden,
        }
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

/// How long a pause lasts before the clock comes, and half of its crossfade.
const CLOCK_AFTER_S: f32 = 10.0;
const CLOCK_FADE_S: f32 = 0.6;

/// Hours and minutes in the time zone of this computer.
fn local_time() -> String {
    // SAFETY: `tm` is plain data that may be zero, and both pointers are to
    // live local values.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        #[cfg(unix)]
        libc::localtime_r(&now, &mut tm);
        #[cfg(windows)]
        libc::localtime_s(&mut tm, &now);
        tm
    };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// The display with the word that leads from one song to the next.
struct Place {
    vp: Viewport,
    centre: (f32, f32),
    /// The whole canvas: left, bottom, right, top.
    area: [f32; 4],
}

impl Place {
    fn alone(vp: Viewport) -> Self {
        let (w, h) = (vp.width / 2.0, vp.height / 2.0);
        Self {
            vp,
            centre: (0.0, 0.0),
            area: [-w, -h, w, h],
        }
    }

    fn of(topo: &DisplayTopology) -> Self {
        let mut area = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (i, d) in topo.displays().iter().enumerate() {
            let (x, y) = topo.world_center(i);
            let (w, h) = (d.bounds.w / 2.0, d.bounds.h / 2.0);
            area = [
                area[0].min(x - w),
                area[1].min(y - h),
                area[2].max(x + w),
                area[3].max(y + h),
            ];
        }
        let b = topo.displays()[topo.primary()].bounds;
        Self {
            vp: Viewport {
                width: b.w,
                height: b.h,
            },
            centre: topo.world_center(topo.primary()),
            area,
        }
    }
}

/// Camera scale for a small push toward the picture on each kick of the bass.
/// Karaoke and match cut keep a steady page to read.
fn beat_zoom(frame: &Frame, beat: f32, reduced_motion: bool) -> f32 {
    match frame.effect {
        None | Some(Effect::Karaoke | Effect::MatchCut) => 1.0,
        _ if reduced_motion => 1.0,
        _ => 1.0 - 0.025 * beat.clamp(0.0, 1.0),
    }
}

/// The songs before and after a change.
struct Between<'a> {
    next: Option<&'a Timeline>,
    /// The current song came out of the last word of the one before.
    arrived: bool,
}

impl<'a> Between<'a> {
    fn apply(
        &self,
        frame: Frame<'a>,
        tl: &'a Timeline,
        pos: u64,
        place: &Place,
        opts: ComposeOptions,
    ) -> Frame<'a> {
        let Place { vp, centre, area } = *place;
        match self.next {
            Some(n) if !self.arrived => {
                compose::hand_off(frame, tl, n, pos, vp, centre, area, opts)
            }
            _ if self.arrived => compose::arrive(frame, tl, pos, vp, centre, area, opts),
            _ => frame,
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
    faces: Res<Faces>,
    mut paper: ResMut<Paper>,
    mut painter: shapes::Painter,
    // The song that the last word turned into.
    mut handed: Local<Option<TrackKey>>,
) {
    paper.0 = 0.0;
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
    let track = pb.clock.track();
    let shown = track.and_then(|t| pb.covers.get(&t.key));
    let untouched = track
        .and_then(|t| t.art.as_deref())
        .is_some_and(spotvisual_engine::cover::is_spotifys);
    let cover = match shown {
        Some(c) => c.as_ref().map(|c| CoverArt {
            aspect: c.aspect,
            alpha: (now.saturating_duration_since(c.since).as_secs_f32() / 0.5).min(1.0),
            untouched,
        }),
        None => track
            .filter(|t| pb.covers_asked.contains(&t.key))
            .map(|_| CoverArt {
                aspect: 1.0,
                alpha: 0.0,
                untouched,
            }),
    };
    let image = shown.and_then(Option::as_ref);
    let lettering = settings.effective().1;
    let base_opts = |p: &DisplayProfile| ComposeOptions {
        cover,
        party: settings.party,
        reduced_motion: settings.reduced_motion || p.reduced_motion,
        palette_shift: p.palette_shift,
        audio,
        lettering,
    };
    let stale = pb.clock.is_stale(now);
    let tapping = settings
        .tap
        .as_ref()
        .and_then(|t| Some((&t.tapper, pb.raw.get(&t.track)?)));
    let still = |vp: Viewport| match tapping {
        Some((t, raw)) => compose::tap_frame(&raw.lines, t.line, t.word, vp),
        None => compose::idle_frame(title.as_deref(), &waiting, vp),
    };
    // A song paused for a while gives way to the time, through dark.
    let away = pb
        .paused
        .filter(|_| tapping.is_none())
        .map_or(0.0, |p| (now - p).as_secs_f32() - CLOCK_AFTER_S);
    let clock_text = if away > 0.0 {
        local_time()
    } else {
        String::new()
    };
    let artists = track.map(|t| t.artist_line()).unwrap_or_default();
    let clock = |vp: Viewport| {
        let name = title.as_deref().unwrap_or(&waiting);
        let mut f = compose::clock_frame(&clock_text, name, &artists, cover, vp);
        f.dim(((away - CLOCK_FADE_S) / CLOCK_FADE_S).min(1.0));
        f
    };
    let still = |vp| {
        if away > CLOCK_FADE_S {
            clock(vp)
        } else {
            still(vp)
        }
    };
    let leave = (1.0 - away / CLOCK_FADE_S).min(1.0);
    let lyrics_on = !stale && tapping.is_none() && away <= CLOCK_FADE_S;
    // The next song, when the last word can turn into its first one.
    let next = timeline.as_ref().and_then(|tl| {
        let next = pb.timelines.get(&pb.queue.tracks.first()?.key)?;
        compose::can_hand_off(tl, next).then_some(next)
    });
    let arrived = handed.is_some() && handed.as_ref() == pb.clock.track_key();
    if let (Some(tl), Some(p)) = (
        &timeline,
        pb.clock.lyric_position_ms(now, settings.total_offset()),
    ) {
        let leading = next.filter(|_| p + compose::HANDOFF_MS >= tl.duration_ms);
        if let Some(n) = leading {
            *handed = Some(n.track_key.clone());
        } else if !arrived || p >= compose::ARRIVAL_MS {
            *handed = None;
        }
    }
    let next = next.map(Arc::as_ref);
    let between = Between { next, arrived };

    // Shared canvas: compose once in world space.
    if let Some(topo) = &st.topology {
        let pos = pb.clock.lyric_position_ms(now, settings.total_offset());
        let frame = match (&timeline, pos) {
            (Some(tl), Some(p)) if lyrics_on => {
                let opts = base_opts(&DisplayProfile::default());
                let f = compose::compose_canvas(tl, p, topo, opts);
                let mut f = between.apply(f, tl, p, &Place::of(topo), opts);
                f.dim(leave);
                f
            }
            _ => {
                let b = topo.displays()[topo.primary()].bounds;
                let mut f = still(Viewport {
                    width: b.w,
                    height: b.h,
                });
                let (cx, cy) = topo.world_center(topo.primary());
                f.texts.iter_mut().for_each(|t| {
                    t.x += cx;
                    t.y += cy;
                });
                f.cover.iter_mut().for_each(|c| {
                    c.x += cx;
                    c.y += cy;
                });
                f
            }
        };
        paper.0 = frame.paper;
        let zoom = beat_zoom(&frame, pb.audio.beat, settings.reduced_motion);
        let middle = topo.world_center(topo.primary());
        apply(
            &frame,
            image,
            &st.pools[0],
            &faces,
            &mut texts,
            &mut spans,
            &mut rects,
            &mut painter,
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
                // All displays move toward one point, so the picture stays whole.
                tf.translation.x = middle.0 + (cx - middle.0) * zoom;
                tf.translation.y = middle.1 + (cy - middle.1) * zoom;
                if let Projection::Orthographic(o) = proj.as_mut() {
                    // Fit the display's logical rect into the window (1.0 when fullscreen on that output).
                    o.scale = (d.bounds.w / w.width().max(1.0))
                        .max(d.bounds.h / w.height().max(1.0))
                        * zoom;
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
            .lyric_position_ms(now, settings.total_offset() + s.profile.offset_ms);
        let frame = match (&timeline, pos) {
            (Some(tl), Some(p)) if lyrics_on => {
                let opts = base_opts(&s.profile);
                let f = compose::compose(tl, p, vp, opts);
                let mut f = between.apply(f, tl, p, &Place::alone(vp), opts);
                f.dim(leave);
                f
            }
            _ => still(vp),
        };
        tracing::trace!(pos = ?pos, effect = ?frame.effect, texts = frame.texts.len(), "draw");
        paper.0 = paper.0.max(frame.paper);
        apply(
            &frame,
            image,
            &st.pools[s.pool],
            &faces,
            &mut texts,
            &mut spans,
            &mut rects,
            &mut painter,
        );
        if let Ok((mut cam, mut tf, mut proj)) = cams.get_mut(s.camera) {
            cam.clear_color = ClearColorConfig::Custom(color(frame.background));
            tf.translation = Vec3::new(0.0, 0.0, tf.translation.z);
            if let Projection::Orthographic(o) = proj.as_mut() {
                let still = base_opts(&s.profile).reduced_motion;
                o.scale = beat_zoom(&frame, pb.audio.beat, still);
            }
        }
    }
}

/// Apply [`Measured`]: uses the text layout Bevy measured this frame.
#[allow(clippy::type_complexity)]
fn apply_measured(
    mut texts: Query<
        (&Measured, &TextLayoutInfo, &Transform, &mut GlobalTransform),
        (With<PoolText>, Without<PoolRect>),
    >,
    mut markers: Query<(&Transform, &mut GlobalTransform), With<PoolRect>>,
) {
    for (m, info, tf, mut gt) in &mut texts {
        let size = info.size / info.scale_factor.max(1e-3);
        if let Some((mtf, mut mgt)) = m.marker.and_then(|e| markers.get_mut(e).ok()) {
            // Side padding like a marker stroke that overshoots the word. The
            // sprite is 1x1: a new sprite size would be a frame late here.
            let size = size + Vec2::new(size.y * 0.4, size.y * 0.06);
            *mgt =
                GlobalTransform::from(mtf.mul_transform(Transform::from_scale(size.extend(1.0))));
        }
        // Section 0 is the root text, section 1 the first child span. A span
        // has several runs when its characters come from different scripts.
        let span = info
            .run_geometry
            .iter()
            .filter(|r| r.section_index == 1)
            .map(|r| r.bounds)
            .reduce(|a, b| a.union(b));
        if m.pivot
            && let Some(span) = span
        {
            let off = size / 2.0 - span.center(); // layout y points down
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
    let remote = settings
        .remote_code
        .then(|| link.0.try_lock().ok())
        .flatten()
        .and_then(|l| extras::remote_url(&l).map(String::from));
    let text = if let Some((_, draft, page)) = &settings.publish {
        let line = &draft.lines()[*page];
        let words = if line
            .words
            .iter()
            .all(|w| w.accuracy == spotvisual_core::lyrics::TimingAccuracy::Exact)
        {
            line.words
                .iter()
                .map(|w| format!("{:.3}", w.start_ms as f64 / 1000.0))
                .collect::<Vec<_>>()
                .chunks(8)
                .map(|row| row.join(" · "))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            "Line timing only".into()
        };
        let lyric = line
            .text
            .chars()
            .collect::<Vec<_>>()
            .chunks(36)
            .map(|row| row.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!(
            "PUBLISH TO LRCLIB\n\n{}\n\nLine {} of {} · {:.3}–{:.3} s\n{lyric}\n{words}\n\nUploads are public and permanent.\nPublish only lyrics you have permission to share.\n\n↑ / ↓: review line    Esc: cancel\nEnter: publish lyrics and timing",
            draft.label(),
            page + 1,
            draft.lines().len(),
            line.start_ms as f64 / 1000.0,
            line.end_ms as f64 / 1000.0
        ))
    } else if settings.help {
        // Keep answering the keys that are tried while reading.
        Some(match &settings.flash {
            Some((m, _)) => format!("{}\n\n{m}", help()),
            None => help(),
        })
    } else if let Some(url) = &remote {
        Some(format!(
            "PHONE REMOTE\n\nScan the code with your phone, or open\n{url}\n\n\
             The phone has to be on the same network as this computer.\n\
             Everyone with this address can use the remote.\n\nM   close"
        ))
    } else if settings.overlay {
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
                "offset {:+} ms, this song {:+} ms · {} · reduced motion {}",
                settings.offset_ms,
                settings.song_offset_ms,
                settings
                    .timer
                    .ends
                    .map_or("no sleep timer".into(), |e| format!(
                        "pause in {} min",
                        e.saturating_duration_since(now).as_secs().div_ceil(60)
                    )),
                if settings.reduced_motion { "on" } else { "off" }
            ),
            format!(
                "audio rms {:.2} · onset {:.2} · beat {:.2} · dropped {}",
                pb.audio.rms, pb.audio.onset, pb.audio.beat, dropped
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
        lines.push("H: all keys".into());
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
        // Notes and the remote are read from the sofa.
        let far = settings.publish.is_none()
            && (remote.is_some() || (settings.party && !settings.overlay));
        let big = if settings.publish.is_some() {
            let rows = body.lines().count().max(1) as f32;
            let width = body.lines().map(|l| l.chars().count()).max().unwrap_or(1) as f32;
            ((w.height() - 48.0) / (rows * 21.0))
                .min((w.width() - 48.0) / (width * 11.0))
                .clamp(0.2, 1.0)
        } else if far && !settings.help {
            (w.height() / 700.0).max(1.0)
        } else {
            1.0
        };
        let label =
            if settings.publish.is_none() && settings.overlay && !settings.help && remote.is_none()
            {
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
        tf.scale = Vec3::splat(scale * big);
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
        assert_eq!(next_of(&Theme::ALL, Theme::Album), Theme::Vivid);
        assert_eq!(next_of(&Preset::ALL, Preset::Adaptive), Preset::Calm);
        let demo = &spotvisual_engine::demo::demo_tracks(Duration::from_secs(20))[0];
        let from = PlannerConfig::default();
        let planner = spotvisual_core::planner::ProceduralPlanner;
        let tl =
            spotvisual_core::planner::TimelinePlanner::plan(&planner, &demo.track, None, &from);
        let tl = Arc::new(tl.unwrap());
        assert!(
            Arc::ptr_eq(&styled(&tl, &from, None, None), &tl),
            "unchanged"
        );
        let dark = PlannerConfig {
            theme: Theme::Dark,
            ..from
        };
        assert_eq!(styled(&tl, &dark, None, None).config_hash, dark.hash());
    }

    /// The real input, ingest and timer systems without a window.
    #[allow(clippy::type_complexity)]
    struct Session {
        app: App,
        events: Sender<EngineEvent>,
        commands: Receiver<PlayerCommand>,
        saved: (Receiver<(String, i64)>, Receiver<(String, Taps)>),
        covers: Receiver<Track>,
        position_ms: u64,
        generation: u64,
        track: Track,
    }

    impl Session {
        fn new(timer: u32) -> Self {
            Self::with_namespace(timer, "demo")
        }

        fn with_namespace(timer: u32, namespace: &str) -> Self {
            let demo = &spotvisual_engine::demo::demo_tracks(Duration::from_secs(20))[0];
            let mut track = demo.track.clone();
            track.key.namespace = namespace.into();
            track.art = Some("/cover.png".into());
            let src = "[00:02.00]one two three\n[00:05.00]four five\n[00:08.00]six\n";
            let lyrics = spotvisual_core::lyrics::parse_lrc(src, Some(20_000))
                .unwrap()
                .0;
            let tl = spotvisual_core::planner::TimelinePlanner::plan(
                &spotvisual_core::planner::ProceduralPlanner,
                &track,
                Some(&lyrics),
                &PlannerConfig::default(),
            )
            .unwrap();
            let (events, rx) = std::sync::mpsc::channel();
            let (tx, commands) = std::sync::mpsc::channel();
            let (songs_tx, songs) = std::sync::mpsc::channel();
            let (taps_tx, taps) = std::sync::mpsc::channel();
            let (covers_tx, covers) = std::sync::mpsc::channel();
            let link = EngineLink {
                events: rx,
                commands: Some(tx),
                songs: Some(Saved {
                    saved: HashMap::new(),
                    save: songs_tx,
                }),
                taps: Some(Saved {
                    saved: HashMap::new(),
                    save: taps_tx,
                }),
                covers: Some(covers_tx),
                looks: Some(Saved {
                    saved: HashMap::new(),
                    save: std::sync::mpsc::channel().0,
                }),
                ..idle_link()
            };
            let cfg = test_config(timer);
            let mut app = App::new();
            app.add_message::<AppExit>()
                .insert_resource(new_playback())
                .init_resource::<Assets<Image>>()
                .insert_resource(Link(Mutex::new(link)))
                .insert_resource(Stages::default())
                .insert_resource(Time::<()>::default())
                .insert_resource(ButtonInput::<KeyCode>::default())
                .insert_resource(settings_from(&cfg))
                .insert_resource(Cfg(cfg))
                .insert_resource(Awake {
                    screen: KeepAwake::disconnected(),
                    held: false,
                })
                .insert_resource(Shell {
                    running: true,
                    has_home: false,
                })
                .add_systems(
                    Update,
                    (
                        ingest,
                        extras::remote_input,
                        input,
                        search::control,
                        sleep_and_wake,
                    )
                        .chain(),
                );
            events
                .send(EngineEvent::Prepared(SchedulerEvent::Ready {
                    key: track.key.clone(),
                    timeline: Arc::new(tl),
                    source: spotvisual_engine::scheduler::ReadySource::Planned,
                    elapsed: Duration::ZERO,
                }))
                .unwrap();
            let mut s = Self {
                app,
                events,
                commands,
                saved: (songs, taps),
                covers,
                position_ms: 0,
                generation: 0,
                track,
            };
            s.play(0, true);
            s
        }

        /// Report a jump to `position_ms`.
        fn play(&mut self, position_ms: u64, playing: bool) {
            self.generation += 1;
            self.position_ms = position_ms;
            let snap = spotvisual_core::PlaybackSnapshot {
                track: Some(self.track.clone()),
                status: if playing {
                    spotvisual_core::PlaybackStatus::Playing
                } else {
                    spotvisual_core::PlaybackStatus::Paused
                },
                position_ms,
                rate: 1.0,
                sampled_at: Instant::now(),
                uncertainty_ms: 0,
                source_id: "local".into(),
                generation: self.generation,
                sequence: self.generation,
            };
            self.events.send(EngineEvent::Playback(snap)).unwrap();
            self.app.update();
        }

        fn press(&mut self, keys: &[KeyCode]) {
            let mut input = self.app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            input.reset_all();
            keys.iter().for_each(|k| input.press(*k));
            self.app.update();
            let mut input = self.app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            input.reset_all();
        }

        fn settings(&self) -> &Settings {
            self.app.world().resource()
        }

        fn timeline(&self) -> Arc<Timeline> {
            self.app.world().resource::<Playback>().timelines[&self.track.key].clone()
        }

        fn held(&self) -> bool {
            self.app.world().resource::<Awake>().held
        }
    }

    fn test_config(sleep_timer_min: u32) -> RenderConfig {
        RenderConfig {
            fullscreen: true,
            layout: LayoutMode::Single,
            displays: vec![DisplayProfile::default()],
            topology_override: None,
            screens: Vec::new(),
            all_monitors: true,
            bezel_gap: 0.0,
            global_offset_ms: 0,
            reduced_motion: false,
            font: None,
            background_fps: 30,
            provider_label: "test".into(),
            notice: None,
            screenshot_dir: None,
            screenshot_every: None,
            exit_after: None,
            lyrics_matches: false,
            style: PlannerConfig::default(),
            lettering: Lettering::default(),
            keep_awake: true,
            sleep_timer_min,
            party: false,
        }
    }

    #[test]
    fn lyrics_are_found_by_text_and_picked() {
        let mut s = Session::new(0);
        let find = [KeyCode::ShiftLeft, KeyCode::KeyL];
        s.press(&find);
        assert!(s.settings().search.is_none(), "no online lyrics here");
        s.app.world_mut().resource_mut::<Cfg>().0.lyrics_matches = true;
        s.press(&find);
        let Ok(PlayerCommand::SearchLyrics(track, text)) = s.commands.try_recv() else {
            panic!("no search");
        };
        assert_eq!(track.key, s.track.key);
        assert!(text.ends_with(&s.track.title));
        let hit = |id: u64| spotvisual_engine::lrclib::LyricsHit {
            id,
            title: format!("Song {id}"),
            artist: "Someone".into(),
            secs: Some(20.0),
            words: false,
        };
        let answer = |s: &mut Session, text: &str, ids: &[u64]| {
            let found = Ok(ids.iter().map(|i| hit(*i)).collect());
            let text = text.to_string();
            let ev = EngineEvent::LyricsFound { text, found };
            s.events.send(ev).unwrap();
            s.app.update();
        };
        // Nothing to use yet, and an answer to other words does not count.
        answer(&mut s, "older words", &[9]);
        // Letters belong to the text: they skip no song.
        s.press(&[KeyCode::KeyN]);
        assert!(s.commands.try_recv().is_err());
        answer(&mut s, &text, &[4, 5]);
        for _ in 0..3 {
            s.press(&[KeyCode::ArrowDown]); // stops at the last one
        }
        s.press(&[KeyCode::Enter]);
        let used = PlayerCommand::UseLyrics(s.track.key.clone(), 5);
        assert_eq!(s.commands.try_recv(), Ok(used));
        assert!(s.settings().search.is_none());
        // Esc leaves everything as it was.
        s.press(&find);
        s.press(&[KeyCode::Escape]);
        assert!(s.settings().search.is_none());
        assert_eq!(s.settings().song_offset_ms, 0);
    }

    #[test]
    fn beats_push_the_picture_except_where_it_is_read() {
        let demo = &spotvisual_engine::demo::demo_tracks(Duration::from_secs(20))[0];
        let planner = spotvisual_core::planner::ProceduralPlanner;
        let zoom = |preset: Preset, beat: f32, reduced: bool| {
            let style = PlannerConfig {
                preset,
                ..PlannerConfig::default()
            };
            let lyrics = spotvisual_core::lyrics::parse_lrc("[00:05.00]one two\n", Some(20_000));
            let tl = spotvisual_core::planner::TimelinePlanner::plan(
                &planner,
                &demo.track,
                Some(&lyrics.unwrap().0),
                &style,
            )
            .unwrap();
            let vp = Viewport {
                width: 1280.0,
                height: 720.0,
            };
            let frame = compose::compose(&tl, 5_100, vp, ComposeOptions::default());
            beat_zoom(&frame, beat, reduced)
        };
        assert_eq!(zoom(Preset::Neon, 0.0, false), 1.0);
        assert!((0.97..0.99).contains(&zoom(Preset::Neon, 1.0, false)));
        assert_eq!(zoom(Preset::Neon, 1.0, true), 1.0);
        assert_eq!(zoom(Preset::Karaoke, 1.0, false), 1.0);
        assert_eq!(zoom(Preset::MatchCut, 1.0, false), 1.0);
    }

    #[test]
    fn the_beat_can_wait_for_late_speakers() {
        let mut s = Session::new(0);
        s.press(&[KeyCode::AltLeft, KeyCode::ArrowLeft]);
        assert_eq!(s.settings().beat_delay_ms, None, "no sound to follow");
        let (_tap, analyzer) = spotvisual_engine::audio::session_ring(2048, 150);
        let link = s.app.world().resource::<Link>();
        link.0.lock().unwrap().analyzer = Some(analyzer);
        s.press(&[KeyCode::AltLeft, KeyCode::ArrowLeft]);
        assert_eq!(s.settings().beat_delay_ms, Some(170));
        s.press(&[KeyCode::AltLeft, KeyCode::ShiftLeft, KeyCode::ArrowRight]);
        s.press(&[KeyCode::AltLeft, KeyCode::ShiftLeft, KeyCode::ArrowRight]);
        assert_eq!(s.settings().beat_delay_ms, Some(0));
        assert_eq!(s.settings().offset_ms, 0, "the lyrics stay");
    }

    #[test]
    fn the_screen_stays_on_only_while_music_plays() {
        let mut s = Session::new(30);
        assert!(s.held());
        s.play(1_000, false);
        assert!(!s.held(), "paused");
        s.play(1_000, true);
        assert!(s.held());
        // The last minute is announced, then the song is paused.
        let set = |s: &mut Session, left: i64| {
            let mut settings = s.app.world_mut().resource_mut::<Settings>();
            let now = Instant::now();
            settings.timer.ends = Some(now + Duration::from_secs(left.max(0) as u64));
            s.app.update();
        };
        set(&mut s, 50);
        assert!(s.settings().flash.as_ref().unwrap().0.contains("1 minute"));
        assert!(s.held() && s.commands.try_recv().is_err());
        set(&mut s, 0);
        assert_eq!(s.commands.try_recv(), Ok(PlayerCommand::Pause));
        // Even if the player ignores it, the screen is released.
        s.app.update();
        assert!(!s.held() && s.commands.try_recv().is_err());
        s.press(&[KeyCode::KeyH]);
        assert!(s.held(), "someone is there");
        // T goes through the times and back to off.
        s.press(&[KeyCode::KeyT]);
        assert_eq!(s.settings().timer.minutes, 15);
        for _ in 1..SleepTimer::STEPS.len() {
            s.press(&[KeyCode::KeyT]);
        }
        assert!(s.settings().timer.ends.is_none());
    }

    #[test]
    fn publishing_needs_saved_taps_and_separate_confirmation() {
        let mut s = Session::with_namespace(0, "local");
        s.press(&[KeyCode::KeyU]);
        assert!(s.settings().publish.is_none());
        let raw = s.timeline();
        let starts = vec![2_100, 2_600, 3_400];
        let taps = Taps {
            source: raw.source_fingerprint.clone(),
            lines: [(0, starts.clone())].into(),
        };
        s.app
            .world_mut()
            .resource_mut::<Link>()
            .0
            .get_mut()
            .unwrap()
            .taps
            .as_mut()
            .unwrap()
            .saved
            .insert(s.track.key.to_string(), taps);
        s.press(&[KeyCode::KeyU, KeyCode::Enter]);
        assert!(
            s.commands.try_recv().is_err(),
            "opening the preview sends nothing"
        );
        s.press(&[KeyCode::Escape]);
        assert!(s.settings().publish.is_none());
        assert!(s.commands.try_recv().is_err());
        s.press(&[KeyCode::KeyU]);
        s.press(&[KeyCode::ArrowDown]);
        assert_eq!(s.settings().publish.as_ref().unwrap().2, 1);
        s.press(&[KeyCode::Enter]);
        let PlayerCommand::PublishLyrics(draft) = s.commands.try_recv().unwrap() else {
            panic!("expected publish")
        };
        assert_eq!(
            draft.lines()[0]
                .words
                .iter()
                .map(|w| w.start_ms)
                .collect::<Vec<_>>(),
            starts
        );
        assert!(s.settings().publish.is_none());
    }

    #[test]
    fn tapped_words_are_saved_and_shown() {
        let mut s = Session::new(0);
        s.press(&[KeyCode::KeyW]);
        for at in [2_100, 2_600, 3_400] {
            // Reported as a small step, not as a jump.
            let mut pb = s.app.world_mut().resource_mut::<Playback>();
            let mut snap = spotvisual_core::PlaybackSnapshot {
                track: Some(s.track.clone()),
                status: spotvisual_core::PlaybackStatus::Playing,
                position_ms: at,
                rate: 1.0,
                sampled_at: Instant::now(),
                uncertainty_ms: 0,
                source_id: "local".into(),
                generation: s.generation,
                sequence: s.generation + 1,
            };
            snap.sequence += at;
            pb.clock = PlaybackClock::new(ClockConfig::default());
            pb.clock.observe(&snap, Instant::now());
            let g = pb.clock.generation();
            let mut settings = s.app.world_mut().resource_mut::<Settings>();
            settings.tap.as_mut().unwrap().generation = g;
            s.press(&[KeyCode::Space]);
        }
        assert!(
            s.commands.try_recv().is_err(),
            "Space taps, it does not pause"
        );
        s.press(&[KeyCode::KeyW]);
        let (key, taps) = s.saved.1.try_recv().unwrap();
        assert_eq!(key, s.track.key.to_string());
        let starts = &taps.lines[&0];
        for (got, want) in starts.iter().zip([2_100, 2_600, 3_400]) {
            assert!(got.abs_diff(want) < 100, "{starts:?}");
        }
        let tl = s.timeline();
        assert_eq!(tl.lines[0].words[2].start_ms, starts[2]);
        // A style change keeps the tapped times.
        s.press(&[KeyCode::KeyV]);
        assert_eq!(s.timeline().lines, tl.lines);
    }

    #[test]
    fn the_first_line_can_start_now() {
        let mut s = Session::new(0);
        s.press(&[KeyCode::ArrowRight]);
        s.press(&[KeyCode::KeyA]);
        let start = s.timeline().lines[0].start_ms as i64;
        let settings = s.settings();
        let o = settings.song_offset_ms;
        assert!(
            (o + settings.offset_ms - start).abs() < 5_000,
            "{o} {start}"
        );
        s.app.update();
        let pb = s.app.world().resource::<Playback>();
        let total = s.settings().total_offset();
        let at = pb.clock.lyric_position_ms(Instant::now(), total).unwrap() as i64;
        assert!((at - start).abs() < 500, "{at} {start}");
        assert_eq!(s.saved.0.try_recv().unwrap(), (s.track.key.to_string(), o));
        s.press(&[KeyCode::ShiftLeft, KeyCode::KeyA]);
        assert_eq!(s.settings().song_offset_ms, 0);
    }

    #[test]
    fn song_offset_is_separate_and_cover_colours_arrive() {
        let mut s = Session::new(0);
        s.press(&[KeyCode::ControlLeft, KeyCode::ArrowRight]);
        s.press(&[KeyCode::ArrowLeft]);
        assert_eq!(s.settings().song_offset_ms, 20);
        assert_eq!(s.settings().offset_ms, -20);
        assert_eq!(s.settings().total_offset(), 0);
        let saved = s.saved.0.try_recv().unwrap();
        assert_eq!(saved, (s.track.key.to_string(), 20));

        assert_eq!(s.covers.try_recv().unwrap().key, s.track.key);
        for _ in 0..3 {
            s.press(&[KeyCode::KeyC]);
        }
        s.app.update();
        assert_eq!(s.settings().style.theme, Theme::Album);
        let cover = spotvisual_core::cover::palettes(&[[10, 200, 90]; 50]).unwrap();
        let loaded = spotvisual_engine::cover::Cover {
            width: 2,
            height: 1,
            rgba: vec![255; 8],
            palettes: Some(cover.clone()),
        };
        let event = EngineEvent::Cover(s.track.key.clone(), Some(loaded));
        s.events.send(event).unwrap();
        s.app.update();
        assert!(cover.contains(&s.timeline().scenes[0].palette));
        assert!(s.covers.try_recv().is_err(), "asked once");
    }

    #[test]
    fn stages_go_to_the_monitors_that_are_on() {
        let mons = [
            screens::monitor("a", (1920, 1080), (0, 0), 1.0),
            screens::monitor("b", (1920, 1080), (1920, 0), 1.0),
            screens::monitor("c", (1920, 1080), (3840, 0), 1.0),
        ];
        let mut cfg = test_config(0);
        let to = |cfg: &RenderConfig| -> Vec<Option<usize>> {
            stage_plan(cfg, &mons).into_iter().map(|s| s.1).collect()
        };
        assert_eq!(to(&cfg), [Some(0)]);
        cfg.layout = LayoutMode::SharedCanvas;
        assert_eq!(to(&cfg), [Some(0), Some(1), Some(2)]);
        cfg.screens = vec![ScreenSetup {
            name: "a".into(),
            on: false,
            x: 0.0,
            y: 0.0,
            scale: 1.0,
        }];
        assert_eq!(to(&cfg), [Some(1), Some(2)]);
        cfg.layout = LayoutMode::Single;
        assert_eq!(to(&cfg), [Some(1)]);
        // Monitors named in the config file stay as they are.
        cfg.all_monitors = false;
        cfg.displays[0].monitor = Some(2);
        assert_eq!(to(&cfg), [Some(2)]);
        assert_eq!(stage_plan(&cfg, &[]).len(), 1, "no monitor information");
    }

    #[test]
    fn v_and_c_keys_restyle_the_loaded_timelines() {
        let mut s = Session::new(0);
        s.press(&[KeyCode::KeyV, KeyCode::KeyC]);
        let want = PlannerConfig {
            preset: Preset::Calm,
            theme: Theme::Dark,
            ..Default::default()
        };
        let flash = &s.settings().flash;
        assert_eq!(flash.as_ref().unwrap().0, "Calm · Dark · Inter Display");
        assert_eq!(s.timeline().config_hash, want.hash());
    }

    #[test]
    fn a_song_can_have_its_own_look() {
        use KeyCode::{KeyC, KeyD, KeyF, KeyV, ShiftLeft};
        let mut s = Session::new(0);
        let theme = |s: &Session| s.settings().effective().0.theme;
        s.press(&[ShiftLeft, KeyC]);
        assert_eq!(
            (theme(&s), s.settings().style.theme),
            (Theme::Dark, Theme::Vivid)
        );
        // From now on the plain keys change this song only.
        s.press(&[KeyV]);
        s.press(&[KeyF]);
        let (style, font) = s.settings().effective();
        assert_eq!((style.preset, font), (Preset::Calm, Lettering::Anton));
        assert_eq!(s.settings().style, PlannerConfig::default());
        assert_eq!(s.settings().lettering, Lettering::Inter);
        assert_eq!(s.timeline().config_hash, style.hash());

        // Another song looks like all others; this one keeps its look.
        let first = s.track.clone();
        s.track.key = TrackKey::new("demo", "other");
        s.play(0, true);
        assert!(s.settings().look.is_none());
        s.track = first;
        s.play(0, true);
        assert_eq!(s.settings().effective().0, style);
        assert_eq!(s.settings().look.as_ref().unwrap().title, s.track.title);

        // D takes the look away, and gives a new one like the others.
        s.press(&[KeyD]);
        assert!(s.settings().look.is_none());
        assert_eq!(s.timeline().config_hash, PlannerConfig::default().hash());
        s.press(&[KeyD]);
        assert_eq!(s.settings().look.as_ref().unwrap().preset, Preset::Adaptive);
        s.press(&[KeyD]);
        s.press(&[KeyF]);
        assert_eq!(s.settings().lettering, Lettering::Anton);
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

    #[test]
    fn phone_buttons_work_like_keys_and_the_phone_sees_the_song() {
        let mut s = Session::new(0);
        let (tx, commands) = std::sync::mpsc::channel();
        let state = Arc::default();
        {
            let link = s.app.world().resource::<Link>();
            link.0.lock().unwrap().remote = Some(Remote {
                url: "http://192.168.1.2:8890/token/".into(),
                commands,
                state: Arc::clone(&state),
            });
        }
        use spotvisual_engine::remote::RemoteCommand as C;
        for c in [C::Next, C::PlayPause, C::Party, C::Style] {
            tx.send(c).unwrap();
        }
        let before = s.settings().style.preset;
        s.press(&[]);
        let sent: Vec<_> = s.commands.try_iter().collect();
        assert_eq!(sent, [PlayerCommand::TogglePause, PlayerCommand::Next]);
        assert!(s.settings().party);
        assert_ne!(s.settings().style.preset, before);
        let told = state.lock().unwrap().clone();
        assert_eq!(told.title, s.track.title);
        assert!(told.playing);
        // The same button again is a new press.
        tx.send(C::Party).unwrap();
        s.press(&[]);
        assert!(!s.settings().party);
        // Taps have the keys to themselves.
        s.press(&[KeyCode::KeyW]);
        tx.send(C::PlayPause).unwrap();
        s.press(&[]);
        assert!(s.commands.try_recv().is_err());
    }

    #[test]
    fn a_pause_is_timed_until_the_music_goes_on() {
        let mut s = Session::new(0);
        let paused = |s: &Session| s.app.world().resource::<Playback>().paused;
        assert!(paused(&s).is_none());
        s.play(1_000, false);
        let since = paused(&s).unwrap();
        s.play(1_000, false);
        assert_eq!(paused(&s), Some(since));
        s.play(1_000, true);
        assert!(paused(&s).is_none());
        assert_eq!(local_time().len(), 5);
    }
}
