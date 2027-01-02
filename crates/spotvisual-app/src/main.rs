//! `spotvisual` — See the sound.

mod config;
mod export;
mod extract;
mod home;
mod session_log;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use config::{AudioSource, Config, Layout, Mode, TokenStoreKind, paths};
use session_log::SessionLog;
use spotvisual_core::Track;
use spotvisual_core::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};
use spotvisual_core::taps::Taps;
use spotvisual_engine::audio::{Analyzer, capture_system, session_ring, usual_delay_ms};
use spotvisual_engine::cache::TimelineCache;
use spotvisual_engine::cover::Covers;
use spotvisual_engine::demo::demo_tracks;
use spotvisual_engine::local::{
    LocalLyrics, LocalPlayer, PlayerCommand, PlayerTrack, load_playlist,
};
use spotvisual_engine::lrclib::Lrclib;
use spotvisual_engine::mpris::{Mpris, NS_SPOTIFY, SongsOnly};
use spotvisual_engine::overrides::WithOverrides;
use spotvisual_engine::provider::{LyricsProvider, NoLyrics, PlaybackError, PlaybackProvider};
use spotvisual_engine::remote;
use spotvisual_engine::scheduler::{Deps, SchedulerConfig, spawn_scheduler};
use spotvisual_engine::spotify::{
    self, FileStore, KeyringStore, SpotifyClient, SpotifyConfig, TokenManager, TokenStore,
};
use spotvisual_engine::watcher::{EngineEvent, EngineSink, WatchConfig, watch};
use spotvisual_render::{EngineLink, LayoutMode, RenderConfig, Saved, SongLook, VisualLayer};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const FONT: &[u8] = include_bytes!("../../../assets/fonts/InterDisplay-Black.otf");

#[derive(Parser)]
#[command(
    name = "spotvisual",
    version,
    about = "SpotVisual — See the sound. Native kinetic-typography music visualizer."
)]
struct Cli {
    /// Config file (default: $XDG_CONFIG_HOME/spotvisual/config.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Without a subcommand, the home screen opens.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args, Clone, Default)]
struct ViewArgs {
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    #[arg(long, value_enum)]
    layout: Option<Layout>,
    /// Start in a window instead of fullscreen.
    #[arg(long)]
    windowed: bool,
    #[arg(long)]
    reduced_motion: bool,
    /// Visual lyrics offset in ms (positive = earlier).
    #[arg(long, allow_hyphen_values = true)]
    offset_ms: Option<i64>,
    /// Do not open an audio output device (clock-only playback).
    #[arg(long)]
    mute: bool,
    /// Do not read or write the persistent timeline cache.
    #[arg(long)]
    no_cache: bool,
    /// Simulate the stacked 2560×1080 / 1920×1200 arrangement for shared-canvas testing.
    #[arg(long)]
    simulate_stacked: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Offline demo: original lyrics and synthesized audio, no network or credentials.
    Demo {
        #[command(flatten)]
        view: ViewArgs,
        /// Length of each demo track in seconds.
        #[arg(long, default_value_t = 36)]
        track_seconds: u64,
    },
    /// Run against a playback provider.
    Run {
        #[command(flatten)]
        view: ViewArgs,
        #[arg(long, value_parser = ["local", "spotify", "mpris"])]
        provider: String,
        /// Music folder or playlist JSON (provider=local).
        #[arg(long)]
        playlist: Option<PathBuf>,
    },
    /// Export a lyrics video from the demo or authorized local audio (requires FFmpeg).
    Export(export::ExportArgs),
    /// Report graphics, audio, projectM and configuration diagnostics (no secrets).
    Doctor,
    /// Spotify authorization (official PKCE flow: playback state, plus play/pause/skip).
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Privacy-conscious metadata diagnostics for a provider.
    Inspect {
        #[arg(long, value_parser = ["spotify"])]
        provider: String,
        /// Also print track titles (off by default).
        #[arg(long)]
        show_titles: bool,
    },
    /// Timeline cache maintenance.
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Benchmark procedural planning on the demo fixtures.
    Bench {
        #[arg(long, default_value_t = 200)]
        iterations: usize,
    },
}

#[derive(Subcommand)]
enum AuthAction {
    /// Log in via the browser and store the refresh token.
    Spotify,
    /// Show whether a client ID and token are configured.
    Status,
    /// Delete the stored refresh token.
    Logout,
}

#[derive(Subcommand)]
enum CacheAction {
    Stats,
    Prune,
    /// Delete every cached timeline (requires --yes).
    Clear {
        #[arg(long)]
        yes: bool,
    },
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("SPOTVISUAL_LOG")
        .unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,wgpu_core=warn,wgpu_hal=warn,naga=warn,bevy_render=warn,bevy_winit=warn,symphonia=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging();
    let p = paths()?;
    let cfg_path = cli.config.clone().unwrap_or_else(|| p.config_file.clone());
    let mut cfg = Config::load(&cfg_path)?;
    // A client ID entered on the home screen works for the commands too.
    if cfg.spotify.client_id.is_none() {
        cfg.spotify.client_id = home::load_prefs(&p.app_state).client_id;
    }
    let Some(command) = cli.command else {
        #[cfg(windows)]
        close_own_console();
        return home::run(cfg, cfg_path);
    };
    match command {
        Command::Demo {
            view,
            track_seconds,
        } => {
            if !(5..=600).contains(&track_seconds) {
                bail!("--track-seconds must be 5..=600");
            }
            let tracks = demo_tracks(Duration::from_secs(track_seconds));
            run_local(&cfg, &view, tracks, "demo")
        }
        Command::Run {
            view,
            provider,
            playlist,
        } => match provider.as_str() {
            "local" => {
                let pl = playlist.context("--playlist is required for --provider local")?;
                let tracks = load_playlist(&pl)?;
                run_local(&cfg, &view, tracks, "local")
            }
            "mpris" => run_remote(start_mpris(&cfg, &view)?),
            _ => run_remote(start_spotify(&cfg, &view)?),
        },
        Command::Export(args) => export::cli(&cfg, args),
        Command::Doctor => doctor(&cfg, &cfg_path),
        Command::Auth { action } => auth(&cfg, action),
        Command::Inspect { show_titles, .. } => inspect(&cfg, show_titles),
        Command::Cache { action } => cache_cmd(&cfg, action),
        Command::Bench { iterations } => bench(iterations),
    }
}

/// Windows opens a console for a double click on the program. Leave it, which
/// closes it, unless it belongs to a shell too.
#[cfg(windows)]
fn close_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut users = [0u32; 2];
    // SAFETY: the pointer and length describe `users`; `FreeConsole` takes
    // nothing, and Rust ignores writes to a console that is gone.
    unsafe {
        if GetConsoleProcessList(users.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    // Two workers: bounded background work on an 8-core laptop shared with the renderer.
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("spotvisual-bg")
        .enable_all()
        .build()?)
}

fn open_cache(cfg: &Config, view: &ViewArgs) -> Option<Arc<TimelineCache>> {
    if view.no_cache {
        return None;
    }
    let p = paths().ok()?;
    match TimelineCache::open(&p.cache_db, cfg.cache.max_mb * 1024 * 1024) {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            tracing::warn!("timeline cache disabled: {e}");
            None
        }
    }
}

fn scheduler_cfg(cfg: &Config) -> SchedulerConfig {
    SchedulerConfig {
        prefetch_depth: cfg.prefetch.depth,
        max_concurrent_jobs: cfg.prefetch.max_concurrent_jobs,
        missing_ttl: Duration::from_secs(cfg.cache.missing_ttl_secs),
        planner: cfg.planner(),
        ..Default::default()
    }
}

/// Resolve the visual mode. Milkdrop/hybrid start the projectM visualizer,
/// or fall back to lyrics with an on-screen notice.
fn resolve_mode(cfg: &Config, requested: Mode) -> (Mode, Option<String>, Option<VisualLayer>) {
    if !matches!(requested, Mode::Milkdrop | Mode::Hybrid) {
        return (requested, None, None);
    }
    match start_visualizer(cfg, requested == Mode::Hybrid) {
        Ok(layer) => (requested, None, Some(layer)),
        Err(why) => {
            tracing::warn!("{requested:?} mode unavailable ({why}); showing lyrics instead");
            (
                Mode::Lyrics,
                Some(format!(
                    "{requested:?} mode unavailable: {why}. Showing lyrics."
                )),
                None,
            )
        }
    }
}

#[cfg(feature = "projectm")]
fn start_visualizer(cfg: &Config, lyrics: bool) -> Result<VisualLayer, String> {
    use spotvisual_projectm::visualizer::{PresetSource, VisualizerConfig, spawn};
    let pm = &cfg.projectm;
    let mut files: Vec<PathBuf> = pm
        .preset_dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| {
            spotvisual_projectm::validate_preset(&p, &pm.preset_dirs)
                .map_err(|e| tracing::debug!("skipping preset {}: {e}", p.display()))
                .ok()
        })
        .collect();
    files.sort();
    let presets: Vec<PresetSource> = if files.is_empty() {
        spotvisual_projectm::BUNDLED_PRESETS
            .iter()
            .map(|p| PresetSource::Data(p))
            .collect()
    } else {
        tracing::info!("{} presets from the allowlisted directories", files.len());
        files.into_iter().map(PresetSource::File).collect()
    };
    let feed = spawn(VisualizerConfig {
        width: pm.max_internal_width,
        height: pm.max_internal_height,
        max_width: pm.max_internal_width,
        max_height: pm.max_internal_height,
        fps: pm.background_fps,
        presets,
        preset_duration: Duration::from_secs(30),
    })
    .map_err(|e| e.to_string())?;
    Ok(VisualLayer {
        feed,
        opacity: if lyrics { pm.background_opacity } else { 1.0 },
        lyrics,
        render_scale: pm.render_scale,
    })
}

#[cfg(not(feature = "projectm"))]
fn start_visualizer(_: &Config, _: bool) -> Result<VisualLayer, String> {
    Err("built without the `projectm` feature".into())
}

fn render_cfg(
    cfg: &Config,
    view: &ViewArgs,
    provider_label: &str,
    notice: Option<String>,
) -> (RenderConfig, Option<VisualLayer>) {
    let (mode, fallback, visual) = resolve_mode(cfg, view.mode.unwrap_or(cfg.visualizer.mode));
    let layout = view.layout.unwrap_or(cfg.visualizer.layout);
    let mut displays = cfg.display_profiles(mode.visual());
    let mut topology_override =
        (!cfg.shared_canvas.displays.is_empty()).then(|| cfg.shared_canvas.displays.clone());
    if view.simulate_stacked {
        topology_override = Some(
            spotvisual_core::topology::DisplayTopology::stacked_example()
                .displays()
                .to_vec(),
        );
    }
    if layout != Layout::Single && displays.len() < 2 {
        // Two displays by default for multi-display layouts.
        displays.push(spotvisual_core::DisplayProfile {
            monitor: Some(1),
            palette_shift: 1,
            mode: mode.visual(),
            ..Default::default()
        });
    }
    let screens = paths().map_or_else(|_| Vec::new(), |p| home::load_prefs(&p.app_state).screens);
    let rc = RenderConfig {
        fullscreen: cfg.visualizer.fullscreen && !view.windowed,
        layout: match layout {
            Layout::Single => LayoutMode::Single,
            Layout::Independent => LayoutMode::Independent,
            Layout::SharedCanvas => LayoutMode::SharedCanvas,
        },
        displays,
        // The arrangement made on the home screen is newer than the file.
        topology_override: topology_override
            .filter(|_| view.simulate_stacked || screens.is_empty()),
        screens,
        all_monitors: cfg.displays.is_empty(),
        bezel_gap: cfg.shared_canvas.bezel_gap,
        global_offset_ms: view.offset_ms.unwrap_or(cfg.visualizer.offset_ms),
        reduced_motion: view.reduced_motion || cfg.visualizer.reduced_motion,
        font: Some(FONT.to_vec()),
        background_fps: cfg.visualizer.background_fps,
        provider_label: provider_label.into(),
        notice: [notice, fallback]
            .into_iter()
            .flatten()
            .reduce(|a, b| format!("{a}\n{b}")),
        screenshot_dir: std::env::var_os("SPOTVISUAL_SCREENSHOT_DIR").map(PathBuf::from),
        screenshot_every: std::env::var("SPOTVISUAL_SCREENSHOT_EVERY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis),
        exit_after: std::env::var("SPOTVISUAL_EXIT_AFTER_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_secs),
        lyrics_matches: false,
        style: cfg.planner(),
        lettering: cfg.visualizer.font,
        keep_awake: cfg.visualizer.keep_awake,
        sleep_timer_min: cfg.visualizer.sleep_timer_min,
        party: cfg.visualizer.party,
    };
    (rc, visual)
}

fn engine_channel() -> (EngineSink, std::sync::mpsc::Receiver<EngineEvent>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    (
        Arc::new(move |e| {
            if let Ok(t) = tx.lock() {
                let _ = t.send(e);
            }
        }),
        rx,
    )
}

/// A running engine (scheduler, watcher, player). Stopped explicitly.
struct Engine {
    rt: tokio::runtime::Runtime,
    cancel: CancellationToken,
    player: Option<LocalPlayer>,
    log: Option<SessionLog>,
}

impl Engine {
    fn stop(self) {
        self.cancel.cancel();
        if let Some(p) = &self.player {
            p.send(spotvisual_engine::local::PlayerCommand::Shutdown);
        }
        self.rt.shutdown_timeout(Duration::from_secs(1));
        if let Some(l) = &self.log {
            l.flush();
        }
    }
}

/// Engine event channel, recorded by the session log when it is enabled.
fn engine_events(
    cfg: &Config,
    provider: &str,
) -> (
    EngineSink,
    std::sync::mpsc::Receiver<EngineEvent>,
    Option<SessionLog>,
) {
    let (sink, rx) = engine_channel();
    let log = cfg
        .diagnostics
        .session_log
        .then(|| paths().ok())
        .flatten()
        .and_then(|p| SessionLog::start(p.session_log, provider));
    let sink = log.as_ref().map_or(sink.clone(), |l| l.wrap(sink));
    (sink, rx, log)
}

/// The phone remote, when it is turned on. Without a network the session goes
/// on without it.
fn phone_remote(
    cfg: &Config,
    rt: &tokio::runtime::Runtime,
    sink: &EngineSink,
    cancel: &CancellationToken,
) -> Option<remote::Remote> {
    if !cfg.remote.enabled {
        return None;
    }
    match rt.block_on(remote::start(cfg.remote.port, cancel.clone())) {
        Ok(r) => Some(r),
        Err(e) => {
            sink(EngineEvent::Notice(format!("No phone remote: {e}")));
            None
        }
    }
}

/// Values saved in the file `path`, and a sender that persists changes off
/// the render thread. `text` returns the file's content.
fn saved<T: Clone + Send + 'static>(
    path: PathBuf,
    load: impl Fn(&str) -> Option<HashMap<String, T>>,
    text: impl Fn(&HashMap<String, T>) -> std::io::Result<String> + Send + 'static,
    keep: impl Fn(&str, &T) -> bool + Send + 'static,
) -> Saved<T> {
    let saved = match std::fs::read_to_string(&path) {
        Ok(s) => load(&s).unwrap_or_else(|| {
            // Keep a damaged file for the user instead of writing over it.
            let backup = path.with_extension("damaged");
            tracing::warn!(
                "{} is damaged; kept as {}",
                path.display(),
                backup.display()
            );
            let _ = std::fs::rename(&path, backup);
            HashMap::new()
        }),
        Err(_) => HashMap::new(),
    };
    let (save, rx) = std::sync::mpsc::channel::<(String, T)>();
    let mut all = saved.clone();
    std::thread::spawn(move || {
        for (key, value) in rx {
            if keep(&key, &value) {
                all.insert(key, value);
            } else {
                all.remove(&key);
            }
            let write = || -> std::io::Result<()> {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                // Never leave half a file behind.
                let new = path.with_extension("new");
                std::fs::write(&new, text(&all)?)?;
                std::fs::rename(new, &path)
            };
            if let Err(e) = write() {
                tracing::warn!("could not save {}: {e}", path.display());
            }
        }
    });
    Saved { saved, save }
}

fn saved_offsets(path: PathBuf, keep: impl Fn(&str, &i64) -> bool + Send + 'static) -> Saved<i64> {
    saved(
        path,
        |s| toml::from_str(s).ok(),
        |all| toml::to_string(all).map_err(std::io::Error::other),
        keep,
    )
}

/// Offsets per playback device; changes also go to the session log.
fn device_offsets(log: Option<SessionLog>) -> Option<Saved<i64>> {
    Some(saved_offsets(
        paths().ok()?.device_offsets,
        move |device, o| {
            if let Some(l) = &log {
                l.offset(device, *o);
            }
            true
        },
    ))
}

fn song_offsets() -> Option<Saved<i64>> {
    Some(saved_offsets(paths().ok()?.song_offsets, |_, o| *o != 0))
}

fn song_looks() -> Option<Saved<Option<SongLook>>> {
    Some(saved(
        paths().ok()?.song_looks,
        |s| toml::from_str(s).ok(),
        |all| toml::to_string(all).map_err(std::io::Error::other),
        |_, look: &Option<SongLook>| look.is_some(),
    ))
}

fn tapped_words() -> Option<Saved<Taps>> {
    Some(saved(
        paths().ok()?.taps,
        |s| serde_json::from_str(s).ok(),
        |all| serde_json::to_string(all).map_err(std::io::Error::other),
        |_, t: &Taps| !t.lines.is_empty(),
    ))
}

/// How long visuals wait for the sound to leave the speakers.
fn beat_delay(cfg: &Config, rt: &tokio::runtime::Runtime) -> u32 {
    let usual = || rt.block_on(usual_delay_ms());
    cfg.audio.delay_ms.unwrap_or_else(usual)
}

/// Listen to what this computer plays, until the session ends.
fn system_sound(
    cfg: &Config,
    rt: &tokio::runtime::Runtime,
    sink: EngineSink,
    cancel: CancellationToken,
) -> Analyzer {
    let (tap, mut analyzer) = session_ring(cfg.audio.fft_size, beat_delay(cfg, rt));
    analyzer.live = true;
    rt.spawn(async move {
        if let Some(e) = cancel.run_until_cancelled(capture_system(tap)).await {
            sink(EngineEvent::Notice(format!(
                "Cannot follow the sound of this computer: parec did not start ({e}). It comes \
                 with PulseAudio's tools (pulseaudio-utils or libpulse)."
            )));
        }
    });
    analyzer
}

/// Answers requests for covers until the session ends.
fn cover_service(rt: &tokio::runtime::Runtime, sink: EngineSink) -> std::sync::mpsc::Sender<Track> {
    let (tx, rx) = std::sync::mpsc::channel::<Track>();
    let handle = rt.handle().clone();
    std::thread::spawn(move || {
        let covers = Arc::new(Covers::default());
        for track in rx {
            let (covers, sink) = (covers.clone(), sink.clone());
            handle.spawn(async move {
                let cover = covers.load(&track).await;
                sink(EngineEvent::Cover(track.key, cover));
            });
        }
    });
    tx
}

/// The renderer logs what went wrong itself; the exit code has to say so too.
fn drawn(failed: bool) -> Result<()> {
    if failed {
        bail!("the graphics stopped working (see the messages above)");
    }
    Ok(())
}

fn run_local(cfg: &Config, view: &ViewArgs, tracks: Vec<PlayerTrack>, label: &str) -> Result<()> {
    let (rc, link, engine) = start_local(cfg, view, tracks, label)?;
    let failed = spotvisual_render::run(rc, link).is_error();
    engine.stop();
    drawn(failed)
}

fn start_local(
    cfg: &Config,
    view: &ViewArgs,
    tracks: Vec<PlayerTrack>,
    label: &str,
) -> Result<(RenderConfig, EngineLink, Engine)> {
    let rt = runtime()?;
    let (sink, rx, log) = engine_events(cfg, label);
    let (tap, analyzer) = session_ring(cfg.audio.fft_size, beat_delay(cfg, &rt));
    let audio = !view.mute;
    let player = LocalPlayer::spawn(tracks.clone(), audio, audio.then_some(tap));
    let cache = open_cache(cfg, view);
    let cancel = CancellationToken::new();
    let covers = cover_service(&rt, sink.clone());
    let phone = phone_remote(cfg, &rt, &sink, &cancel);
    {
        let _guard = rt.enter();
        let s2 = sink.clone();
        let scheduler = spawn_scheduler(
            scheduler_cfg(cfg),
            Deps {
                lyrics: Arc::new(LocalLyrics::new(&tracks)),
                planner: Arc::new(ProceduralPlanner),
                cache: cache.clone(),
            },
            Arc::new(move |e| s2(EngineEvent::Prepared(e))),
        );
        rt.spawn(watch(
            Arc::new(player.clone()),
            scheduler,
            WatchConfig::local(),
            sink.clone(),
            cancel.clone(),
        ));
        if let Some(c) = cache {
            rt.spawn_blocking(move || match c.prune(&[]) {
                Ok(n) if n > 0 => tracing::info!("pruned {n} cached timelines"),
                Err(e) => tracing::warn!("cache prune failed: {e}"),
                _ => {}
            });
        }
    }
    let (commands, command_rx) = std::sync::mpsc::channel();
    {
        let (handle, cancel, player) = (rt.handle().clone(), cancel.clone(), player.commands());
        std::thread::spawn(move || {
            let publisher = publisher();
            for cmd in command_rx {
                if cancel.is_cancelled() {
                    break;
                }
                match cmd {
                    PlayerCommand::PublishLyrics(draft) => {
                        publish(&handle, &publisher, &sink, &cancel, draft)
                    }
                    cmd => {
                        if player.send(cmd).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    let (rc, visual) = render_cfg(cfg, view, label, None);
    let link = EngineLink {
        events: rx,
        commands: Some(commands),
        analyzer: audio.then_some(analyzer),
        visual,
        devices: None,
        songs: song_offsets(),
        looks: song_looks(),
        taps: tapped_words(),
        covers: Some(covers),
        remote: phone,
    };
    Ok((
        rc,
        link,
        Engine {
            rt,
            cancel,
            player: Some(player),
            log,
        },
    ))
}

fn spotify_cfg(cfg: &Config) -> Result<SpotifyConfig> {
    let id = cfg.spotify.client_id.clone().context(
        "No Spotify client ID. Create an app at https://developer.spotify.com/dashboard, register the redirect URI \
         http://127.0.0.1:8888/callback, then set SPOTIFY_CLIENT_ID (or spotify.client_id in config.toml).",
    )?;
    Ok(SpotifyConfig::new(id, cfg.spotify.redirect_uri.clone()))
}

fn token_store(cfg: &Config) -> Result<Arc<dyn TokenStore>> {
    Ok(match cfg.spotify.token_store {
        TokenStoreKind::Keyring => Arc::new(KeyringStore(spotify::KEYRING_USER)),
        TokenStoreKind::File => Arc::new(FileStore {
            path: paths()?.token_file,
        }),
    })
}

/// The lyric provider's API key, kept the same way as the Spotify login.
fn lyrics_key_store(cfg: &Config) -> Result<Arc<dyn TokenStore>> {
    const NAME: &str = "lyrics-api-key";
    Ok(match cfg.spotify.token_store {
        TokenStoreKind::Keyring => Arc::new(KeyringStore(NAME)),
        TokenStoreKind::File => Arc::new(FileStore {
            path: paths()?.token_file.with_file_name(NAME),
        }),
    })
}

fn spotify_client(cfg: &Config) -> Result<SpotifyClient> {
    let sc = spotify_cfg(cfg)?;
    let tokens = Arc::new(TokenManager::new(sc.clone(), token_store(cfg)?));
    Ok(SpotifyClient::new(sc, tokens))
}

fn run_remote((rc, link, engine): (RenderConfig, EngineLink, Engine)) -> Result<()> {
    let failed = spotvisual_render::run(rc, link).is_error();
    engine.stop();
    drawn(failed)
}

fn start_spotify(cfg: &Config, view: &ViewArgs) -> Result<(RenderConfig, EngineLink, Engine)> {
    let client = Arc::new(spotify_client(cfg)?);
    // Synchronized lyrics stay disabled unless the user marks them authorized;
    // then synced lyrics come from the user's own files or LRCLIB
    // (third-party, fetched, never stored).
    let p = paths()?;
    let lrclib = cfg.spotify.synchronized_visuals_authorized.then(|| {
        Arc::new(
            Lrclib::new(spotvisual_engine::lrclib::DEFAULT_BASE).with_choices(p.lyrics_choices),
        )
    });
    let (notice, lyrics): (&str, Arc<dyn LyricsProvider>) = match &lrclib {
        Some(l) => (
            "Spotify: synced lyrics from your lyrics folder or LRCLIB (marked authorized in config). Tracks without synced lyrics show title/ambient visuals.",
            Arc::new(WithOverrides::new(p.lyrics_dir, l.clone())),
        ),
        None => (
            "Spotify: metadata only. Synchronized lyrics are disabled (see README, Spotify policy).",
            Arc::new(NoLyrics),
        ),
    };
    let (mut rc, link, engine) = start_remote(
        cfg,
        view,
        Remote {
            label: "spotify",
            rt: runtime()?,
            client,
            lyrics,
            lrclib,
            watch: WatchConfig::spotify(cfg.spotify.playback_poll_ms, cfg.spotify.queue_poll_ms),
            notice,
        },
    )?;
    rc.global_offset_ms = (rc.global_offset_ms + cfg.spotify.offset_ms).clamp(-10_000, 10_000);
    Ok((rc, link, engine))
}

/// Follow another media player on this computer through MPRIS.
fn start_mpris(cfg: &Config, view: &ViewArgs) -> Result<(RenderConfig, EngineLink, Engine)> {
    let rt = runtime()?;
    let client = Arc::new(rt.block_on(Mpris::connect())?);
    let p = paths()?;
    let lrclib = cfg.mpris.online_lyrics.then(|| {
        Arc::new(
            Lrclib::new(spotvisual_engine::lrclib::DEFAULT_BASE).with_choices(p.lyrics_choices),
        )
    });
    let online: Arc<dyn LyricsProvider> = match &lrclib {
        Some(l) => l.clone(),
        None => Arc::new(NoLyrics),
    };
    let lyrics = Arc::new(SongsOnly {
        inner: Arc::new(WithOverrides::new(p.lyrics_dir, online)),
        spotify_authorized: cfg.spotify.synchronized_visuals_authorized,
        picked: lrclib.clone(),
    });
    start_remote(
        cfg,
        view,
        Remote {
            label: "mpris",
            rt,
            client,
            lyrics,
            lrclib,
            watch: WatchConfig::mpris(),
            notice: if cfg.mpris.online_lyrics {
                "Media players: titles and artists of songs are looked up on LRCLIB ([mpris] online_lyrics)."
            } else {
                "Media players: lyrics come only from your lyrics folder."
            },
        },
    )
}

/// A player SpotVisual only follows: no audio and nothing cached on disk.
struct Remote {
    label: &'static str,
    rt: tokio::runtime::Runtime,
    client: Arc<dyn PlaybackProvider>,
    lyrics: Arc<dyn LyricsProvider>,
    lrclib: Option<Arc<Lrclib>>,
    watch: WatchConfig,
    notice: &'static str,
}

fn start_remote(
    cfg: &Config,
    view: &ViewArgs,
    remote: Remote,
) -> Result<(RenderConfig, EngineLink, Engine)> {
    let Remote {
        label,
        rt,
        client,
        lyrics,
        lrclib,
        watch: wc,
        notice,
    } = remote;
    let (sink, rx, log) = engine_events(cfg, label);
    let cancel = CancellationToken::new();
    let covers = cover_service(&rt, sink.clone());
    let phone = phone_remote(cfg, &rt, &sink, &cancel);
    let scheduler = {
        let _guard = rt.enter();
        let s2 = sink.clone();
        let scheduler = spawn_scheduler(
            scheduler_cfg(cfg),
            Deps {
                lyrics,
                planner: Arc::new(ProceduralPlanner),
                cache: None,
            },
            Arc::new(move |e| s2(EngineEvent::Prepared(e))),
        );
        rt.spawn(watch(
            client.clone(),
            scheduler.clone(),
            wc,
            sink.clone(),
            cancel.clone(),
        ));
        scheduler
    };
    // Play/pause/skip keys: forwarded to the player one at a time.
    // L picks another LRCLIB match for the current track.
    let (commands, command_rx) = std::sync::mpsc::channel::<PlayerCommand>();
    {
        let (handle, cancel) = (rt.handle().clone(), cancel.clone());
        let lrclib = lrclib.clone();
        let spotify_allowed = cfg.spotify.synchronized_visuals_authorized;
        let sink = sink.clone();
        std::thread::spawn(move || {
            let publisher = publisher();
            for cmd in command_rx {
                if cancel.is_cancelled() {
                    break;
                }
                if let PlayerCommand::PublishLyrics(draft) = cmd {
                    publish(&handle, &publisher, &sink, &cancel, draft);
                    continue;
                }
                if cmd == PlayerCommand::NextLyricsMatch {
                    let msg = match &lrclib {
                        Some(l) => {
                            handle.block_on(next_lyrics_match(client.as_ref(), l, &scheduler))
                        }
                        None => "Lyrics matches need LRCLIB (see README).".into(),
                    };
                    sink(EngineEvent::Notice(msg));
                    continue;
                }
                if let PlayerCommand::SearchLyrics(track, text) = cmd {
                    let (lrclib, sink) = (lrclib.clone(), sink.clone());
                    // Not in the way of the other keys.
                    handle.spawn(async move {
                        let found = match &lrclib {
                            Some(l) if spotify_allowed || track.key.namespace != NS_SPOTIFY => l
                                .find(&text, &track)
                                .await
                                .map_err(|e| format!("LRCLIB did not answer: {e}")),
                            _ => Err("Online lyrics are off for this song (see README).".into()),
                        };
                        sink(EngineEvent::LyricsFound { text, found });
                    });
                    continue;
                }
                if let PlayerCommand::UseLyrics(key, id) = cmd {
                    if let Some(l) = &lrclib {
                        l.choose(&key, id);
                        scheduler.refresh(key);
                    }
                    continue;
                }
                if let Err(e) = handle.block_on(client.control(&cmd)) {
                    let hint = match e {
                        PlaybackError::Forbidden(_) | PlaybackError::Unauthorized(_) => {
                            " (needs Spotify Premium; log out and log in again to grant playback control)"
                        }
                        _ => "",
                    };
                    sink(EngineEvent::Notice(format!(
                        "Playback control failed: {e}{hint}"
                    )));
                }
            }
        });
    }
    // Other players hand over no sound. Without the system's, MilkDrop presets
    // still move, but not with the music.
    let analyzer = (cfg.audio.source == AudioSource::System)
        .then(|| system_sound(cfg, &rt, sink, cancel.clone()));
    let (mut rc, visual) = render_cfg(cfg, view, label, Some(notice.into()));
    rc.lyrics_matches = lrclib.is_some();
    let link = EngineLink {
        events: rx,
        commands: Some(commands),
        analyzer,
        visual,
        devices: device_offsets(log.clone()),
        songs: song_offsets(),
        looks: song_looks(),
        taps: tapped_words(),
        covers: Some(covers),
        remote: phone,
    };
    Ok((
        rc,
        link,
        Engine {
            rt,
            cancel,
            player: None,
            log,
        },
    ))
}

fn publisher() -> Arc<(Lrclib, tokio::sync::Mutex<()>)> {
    Arc::new((
        Lrclib::new(spotvisual_engine::lrclib::DEFAULT_BASE),
        tokio::sync::Mutex::new(()),
    ))
}

fn publish(
    rt: &tokio::runtime::Handle,
    publisher: &Arc<(Lrclib, tokio::sync::Mutex<()>)>,
    sink: &EngineSink,
    cancel: &CancellationToken,
    draft: spotvisual_engine::lrclib::Submission,
) {
    let (publisher, sink, cancel) = (publisher.clone(), sink.clone(), cancel.clone());
    rt.spawn(async move {
        let message = if let Ok(_guard) = publisher.1.try_lock() {
            match publisher.0.publish(draft, cancel).await {
                Ok(()) => "Published timing to LRCLIB.".into(),
                Err(e) => format!("Could not publish to LRCLIB: {e}"),
            }
        } else {
            "An LRCLIB upload is already in progress.".into()
        };
        sink(EngineEvent::Notice(message));
    });
}

/// L key: switch the current track to the next LRCLIB upload and prepare it
/// again. Returns the message to flash.
async fn next_lyrics_match(
    player: &dyn PlaybackProvider,
    lrclib: &Lrclib,
    scheduler: &spotvisual_engine::scheduler::SchedulerHandle,
) -> String {
    let track = match player.current().await {
        Ok(s) => s.track,
        Err(e) => return format!("Could not read the current track: {e}"),
    };
    let Some(track) = track else {
        return "Nothing is playing.".into();
    };
    match lrclib.next_match(&track).await {
        Ok((i, n)) => {
            scheduler.refresh(track.key);
            if n == 1 {
                "This is the only synced match on LRCLIB.".into()
            } else {
                format!("Lyrics match {i} of {n}")
            }
        }
        Err(_) => "No other synced lyrics on LRCLIB for this track.".into(),
    }
}

fn auth(cfg: &Config, action: AuthAction) -> Result<()> {
    let store = token_store(cfg)?;
    match action {
        AuthAction::Spotify => {
            let sc = spotify_cfg(cfg)?;
            let rt = runtime()?;
            println!(
                "Opening your browser for Spotify authorization (scope: {}).",
                spotify::SCOPE
            );
            println!(
                "Waiting up to 3 minutes for the redirect to {} …",
                sc.redirect_uri
            );
            rt.block_on(spotify::authorize(
                &sc,
                store.as_ref(),
                |url| {
                    println!("If the browser does not open, visit:\n  {url}");
                    spotvisual_render::open_url(url.as_str());
                },
                Duration::from_secs(180),
            ))?;
            println!("Authorized. Refresh token stored in {}.", store.describe());
        }
        AuthAction::Status => {
            println!(
                "client id: {}",
                if cfg.spotify.client_id.is_some() {
                    "configured"
                } else {
                    "missing (set SPOTIFY_CLIENT_ID)"
                }
            );
            println!("redirect uri: {}", cfg.spotify.redirect_uri);
            println!("token store: {}", store.describe());
            match store.load() {
                Ok(Some(_)) => println!("refresh token: stored"),
                Ok(None) => println!("refresh token: none (run `spotvisual auth spotify`)"),
                Err(e) => println!(
                    "refresh token: store unavailable ({e}); set spotify.token_store = \"file\" to opt in to a private file"
                ),
            }
            println!(
                "synchronized visuals: {}",
                if cfg.spotify.synchronized_visuals_authorized {
                    "marked authorized in config"
                } else {
                    "disabled (default)"
                }
            );
        }
        AuthAction::Logout => {
            store.delete().map_err(|e| anyhow::anyhow!(e))?;
            println!("Refresh token removed from {}.", store.describe());
        }
    }
    Ok(())
}

fn inspect(cfg: &Config, show_titles: bool) -> Result<()> {
    let client = spotify_client(cfg)?;
    let rt = runtime()?;
    rt.block_on(async {
        let t0 = Instant::now();
        let s = client.current().await?;
        println!(
            "GET /v1/me/player: ok in {} ms (±{} ms sample uncertainty)",
            t0.elapsed().as_millis(),
            s.uncertainty_ms
        );
        println!(
            "status: {:?}, active device: {}",
            s.status,
            if s.source_id == "spotify:none" {
                "no"
            } else {
                "yes"
            }
        );
        match &s.track {
            Some(t) => {
                let title = if show_titles {
                    format!("{} — {}", t.title, t.artist_line())
                } else {
                    "(hidden; --show-titles)".into()
                };
                println!(
                    "item: {title}, position {} ms, duration {}",
                    s.position_ms,
                    t.duration_ms
                        .map_or("unknown".into(), |d| format!("{d} ms"))
                );
            }
            None => println!("item: none (nothing playing, ad, or unsupported item)"),
        }
        let q = client.queue().await?;
        println!(
            "GET /v1/me/player/queue: {} upcoming item(s)",
            q.tracks.len()
        );
        if show_titles {
            for t in q.tracks.iter().take(5) {
                println!("  {} — {}", t.title, t.artist_line());
            }
        }
        anyhow::Ok(())
    })
}

fn cache_cmd(cfg: &Config, action: CacheAction) -> Result<()> {
    let p = paths()?;
    let cache = TimelineCache::open(&p.cache_db, cfg.cache.max_mb * 1024 * 1024)?;
    match action {
        CacheAction::Stats => {
            let s = cache.stats()?;
            println!("path: {}", p.cache_db.display());
            println!(
                "entries: {} ({} expired), size: {:.2} MiB / cap {} MB",
                s.entries,
                s.expired,
                s.bytes as f64 / 1_048_576.0,
                cfg.cache.max_mb
            );
        }
        CacheAction::Prune => println!("removed {} entries", cache.prune(&[])?),
        CacheAction::Clear { yes } => {
            if !yes {
                bail!("refusing to clear the cache without --yes");
            }
            println!("removed {} entries", cache.clear()?);
        }
    }
    Ok(())
}

fn bench(iterations: usize) -> Result<()> {
    let tracks = demo_tracks(Duration::from_secs(36));
    let lyrics = LocalLyrics::new(&tracks);
    let rt = runtime()?;
    let mut times = Vec::new();
    for t in &tracks {
        let l = rt.block_on(lyrics.lyrics(&t.track)).ok();
        for _ in 0..iterations.max(1) {
            let start = Instant::now();
            let tl = ProceduralPlanner.plan(&t.track, l.as_ref(), &PlannerConfig::default())?;
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(tl);
        }
    }
    times.sort_by(f64::total_cmp);
    let pct = |p: f64| times[((times.len() - 1) as f64 * p) as usize];
    println!(
        "procedural planning over {} runs: p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
        times.len(),
        pct(0.5),
        pct(0.95),
        pct(1.0)
    );
    Ok(())
}

fn run_capture(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn doctor(cfg: &Config, cfg_path: &std::path::Path) -> Result<()> {
    let p = paths()?;
    println!("SpotVisual doctor {}", env!("CARGO_PKG_VERSION"));
    println!("\n[session]");
    for k in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "WAYLAND_DISPLAY",
        "DISPLAY",
    ] {
        println!(
            "  {k} = {}",
            std::env::var(k).unwrap_or_else(|_| "(unset)".into())
        );
    }
    println!("\n[graphics]");
    match run_capture("vulkaninfo", &["--summary"]) {
        Some(out) => {
            let mut any = false;
            for l in out.lines().map(str::trim).filter(|l| {
                l.starts_with("deviceName")
                    || l.starts_with("driverName")
                    || l.starts_with("deviceType")
            }) {
                println!("  {l}");
                any = true;
            }
            if out.contains("llvmpipe") {
                println!(
                    "  WARNING: software rasterizer (llvmpipe) present; ensure the Radeon/RADV device is selected"
                );
            }
            if !any {
                println!("  vulkaninfo produced no device summary");
            }
        }
        None => {
            println!("  vulkaninfo not found (package vulkan-tools); cannot list Vulkan adapters")
        }
    }
    match run_capture("glxinfo", &["-B"]) {
        Some(out) => {
            for l in out.lines().map(str::trim).filter(|l| {
                l.starts_with("OpenGL renderer") || l.starts_with("OpenGL core profile version")
            }) {
                println!("  GLX/XWayland: {l}");
            }
        }
        None => println!("  glxinfo not found (package mesa-utils); optional"),
    }
    println!("\n[audio]");
    match run_capture("wpctl", &["status"]) {
        Some(out) => println!(
            "  PipeWire: {}",
            if out.contains("PipeWire") {
                "running"
            } else {
                "status unknown"
            }
        ),
        None => println!("  wpctl not found"),
    }
    println!("  analyzed source: local/demo player PCM only (no system capture)");
    println!("\n[projectM]");
    let d = spotvisual_projectm::detect();
    println!(
        "  cargo feature `projectm`: {}",
        if d.feature_enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    println!(
        "  pkg-config projectM-4: {}",
        d.pkg_config_version.as_deref().unwrap_or("not found")
    );
    println!(
        "  runtime library: {}",
        d.library.as_deref().unwrap_or("not found")
    );
    println!(
        "  milkdrop/hybrid modes: {}",
        match (d.feature_enabled, d.library.is_some()) {
            (true, true) => "available",
            (true, false) => "need libprojectM 4 (see README)",
            (false, _) => "need a build with the `projectm` feature",
        }
    );
    println!("\n[memory]");
    if let Ok(mi) = std::fs::read_to_string("/proc/meminfo") {
        for l in mi.lines().filter(|l| {
            ["MemTotal", "MemAvailable", "SwapTotal", "SwapFree"]
                .iter()
                .any(|k| l.starts_with(k))
        }) {
            println!("  {l}");
        }
    }
    println!("  (use `vmstat 1` to check for active swap in/out; occupancy alone is not churn)");
    println!("\n[configuration]");
    println!(
        "  config: {} ({})",
        cfg_path.display(),
        if cfg_path.exists() {
            "found"
        } else {
            "defaults"
        }
    );
    println!("  cache:  {}", p.cache_db.display());
    println!("  lyrics folder: {}", p.lyrics_dir.display());
    println!(
        "  session log: {} ({})",
        p.session_log.display(),
        if cfg.diagnostics.session_log {
            "on"
        } else {
            "off; set [diagnostics] session_log = true"
        }
    );
    println!(
        "  mode {:?}, layout {:?}, prefetch depth {}, workers {}",
        cfg.visualizer.mode,
        cfg.visualizer.layout,
        cfg.prefetch.depth,
        cfg.prefetch.max_concurrent_jobs
    );
    println!("\n[media players]");
    match runtime()?.block_on(async { Mpris::connect().await?.current().await }) {
        // The player's name only: titles stay private.
        Ok(s) if s.track.is_some() => println!("  following {} ({:?})", s.source_id, s.status),
        Ok(_) => println!("  no MPRIS player is playing or paused"),
        Err(e) => println!("  {e}"),
    }
    println!("\n[spotify]");
    println!(
        "  client id: {}",
        if cfg.spotify.client_id.is_some() {
            "configured"
        } else {
            "not configured"
        }
    );
    match token_store(cfg).map(|s| (s.describe(), s.load())) {
        Ok((desc, Ok(Some(_)))) => println!("  token: stored in {desc}"),
        Ok((desc, Ok(None))) => println!("  token: none in {desc}"),
        Ok((desc, Err(e))) => println!("  token store {desc} unavailable: {e}"),
        Err(e) => println!("  token store error: {e}"),
    }
    println!(
        "  synchronized visuals: {}",
        if cfg.spotify.synchronized_visuals_authorized {
            "marked authorized"
        } else {
            "disabled"
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_values_survive_and_damage_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("songs.toml");
        let open = || saved_offsets(path.clone(), |_, o| *o != 0);
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(5), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let s = open();
        s.save.send(("spotify:a".into(), 40)).unwrap();
        s.save.send(("spotify:b".into(), -20)).unwrap();
        wait_for("two songs", &|| open().saved.len() == 2);
        s.save.send(("spotify:a".into(), 0)).unwrap();
        wait_for("back to normal: forgotten", &|| open().saved.len() == 1);
        assert_eq!(open().saved["spotify:b"], -20);
        drop(s);
        std::fs::write(&path, "not = [valid").unwrap();
        assert!(open().saved.is_empty());
        let kept = std::fs::read_to_string(path.with_extension("damaged")).unwrap();
        assert_eq!(kept, "not = [valid");
    }
}
