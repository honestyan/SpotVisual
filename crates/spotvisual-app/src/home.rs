//! Home-screen backend: saved preferences, Spotify login, playlist chooser
//! and session start/stop for the desktop app.

use crate::config::{AudioSource, Config, Layout, Mode, paths};
use crate::export;
use crate::{
    Engine, ViewArgs,
    extract::{Extract, Provider, check_provider},
    lyrics_key_store, render_cfg, spotify_cfg, start_local, start_mpris, start_spotify,
    token_store,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use spotvisual_core::compose::Lettering;
use spotvisual_core::planner::{EffectMix, Preset, Theme};
use spotvisual_core::topology::ScreenSetup;
use spotvisual_engine::audio::MAX_DELAY_MS;
use spotvisual_engine::demo::demo_tracks;
use spotvisual_engine::local::load_playlist;
use spotvisual_engine::{spotify, updates};
use spotvisual_render::{
    Backend, Choices, HomeStatus, LayoutMode, LyricsApi, Session, SongLook, Source, SpotifyStatus,
    StartRequest, VisualChoice,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// 9Router on this computer.
const DEFAULT_LYRICS_API: &str = "http://localhost:20128/v1";

/// What the home screen remembers between launches. Not secret: the client ID
/// of a PKCE app is public; tokens and API keys live in the keyring.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub client_id: Option<String>,
    playlist: Option<PathBuf>,
    /// Label of the source to start with.
    source: Option<String>,
    mode: Option<Mode>,
    layout: Option<Layout>,
    fullscreen: Option<bool>,
    reduced_motion: Option<bool>,
    preset: Option<Preset>,
    theme: Option<Theme>,
    font: Option<Lettering>,
    effects: Option<EffectMix>,
    /// Spotify-only lyric offset; overrides spotify.offset_ms in config.toml.
    spotify_offset_ms: Option<i64>,
    sleep_timer_min: Option<u32>,
    check_updates: Option<bool>,
    party: Option<bool>,
    remote: Option<bool>,
    system_sound: Option<bool>,
    beat_delay_ms: Option<u32>,
    lyrics_ai: Option<bool>,
    lyrics_api_base: Option<String>,
    lyrics_api_model: Option<String>,
    /// An API key is in the keyring; saves asking it at every start.
    lyrics_api_key_saved: bool,
    /// Monitors as arranged on the home screen.
    pub screens: Vec<ScreenSetup>,
}

pub fn load_prefs(path: &std::path::Path) -> Prefs {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

struct State {
    cfg: Config,
    config_path: PathBuf,
    prefs: Prefs,
    spotify: SpotifyStatus,
    notice: Option<String>,
    engine: Option<Engine>,
    update: Option<String>,
    export: Option<ExportJob>,
}

struct ExportJob {
    cancel: CancellationToken,
    worker: std::thread::JoinHandle<()>,
}

struct AppBackend {
    extract: Extract,
    state: Arc<Mutex<State>>,
    prefs_path: PathBuf,
    /// Runs the browser login; sessions have their own runtimes.
    rt: tokio::runtime::Handle,
    projectm: bool,
}

pub fn run(cfg: Config, config_path: PathBuf) -> Result<()> {
    let prefs_path = paths()?.app_state;
    let prefs = load_prefs(&prefs_path);
    let spotify = initial_spotify_status(&cfg);
    let base = render_cfg(
        &cfg,
        &ViewArgs {
            mode: Some(Mode::Lyrics),
            windowed: true,
            ..Default::default()
        },
        "home",
        None,
    )
    .0;
    let rt = crate::runtime()?;
    let backend = AppBackend {
        extract: Extract::default(),
        state: Arc::new(Mutex::new(State {
            cfg,
            config_path,
            prefs,
            spotify,
            notice: None,
            engine: None,
            update: None,
            export: None,
        })),
        prefs_path,
        rt: rt.handle().clone(),
        projectm: cfg!(feature = "projectm") && spotvisual_projectm::detect().library.is_some(),
    };
    backend.use_provider();
    let state = backend.state.clone();
    if backend.status().choices.check_updates {
        backend.check_updates();
    }
    let extract = backend.extract.clone();
    let failed = spotvisual_render::run_home(base, Arc::new(backend)).is_error();
    extract.cancel();
    // Stop background work before shutting down its runtime.
    let (engine, export) = state
        .lock()
        .map(|mut s| (s.engine.take(), s.export.take()))
        .unwrap_or_default();
    if let Some(job) = &export {
        job.cancel.cancel();
    }
    if let Some(e) = engine {
        e.stop();
    }
    if let Some(job) = export {
        let _ = job.worker.join();
    }
    // Dropping it would wait for a name lookup that hangs.
    rt.shutdown_timeout(Duration::from_secs(1));
    crate::drawn(failed)
}

fn initial_spotify_status(cfg: &Config) -> SpotifyStatus {
    if cfg.spotify.client_id.is_none() {
        return SpotifyStatus::NeedsClientId;
    }
    match token_store(cfg).map(|s| s.load()) {
        Ok(Ok(Some(_))) => SpotifyStatus::Connected,
        _ => SpotifyStatus::Disconnected,
    }
}

fn lyrics_api(prefs: &Prefs) -> LyricsApi {
    LyricsApi {
        base: prefs
            .lyrics_api_base
            .clone()
            .unwrap_or_else(|| DEFAULT_LYRICS_API.into()),
        model: prefs.lyrics_api_model.clone().unwrap_or_default(),
        key_saved: prefs.lyrics_api_key_saved,
    }
}

/// Spotify client IDs are 32 hexadecimal characters.
fn valid_client_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())
}

impl AppBackend {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Give the saved provider settings to the lyric review.
    fn use_provider(&self) {
        let provider = {
            let s = self.lock();
            let api = lyrics_api(&s.prefs);
            Provider {
                base: api.base,
                model: api.model,
                key: api
                    .key_saved
                    .then(|| lyrics_key_store(&s.cfg).ok())
                    .flatten(),
            }
        };
        self.extract.set_provider(provider);
    }

    fn check_updates(&self) {
        let state = self.state.clone();
        self.rt.spawn(async move {
            match updates::newer_than(env!("CARGO_PKG_VERSION"), updates::DEFAULT_BASE).await {
                Ok(v) => state.lock().unwrap_or_else(|e| e.into_inner()).update = v,
                Err(e) => tracing::debug!("update check failed: {e}"),
            }
        });
    }

    fn select_playlist(&self, folder: bool, dropped: Option<PathBuf>) {
        let state = self.state.clone();
        let prefs_path = self.prefs_path.clone();
        std::thread::spawn(move || {
            let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
            let path = if let Some(path) = dropped {
                path
            } else {
                let (mut chooser, name) = file_chooser(folder);
                match chooser.output() {
                    Ok(o) if o.status.success() && !o.stdout.trim_ascii().is_empty() => {
                        PathBuf::from(
                            String::from_utf8_lossy(&o.stdout).trim_end_matches(['\n', '\r']),
                        )
                    }
                    Ok(_) => return, // cancelled
                    Err(e) => {
                        lock().notice = Some(format!("No file chooser available ({name}): {e}"));
                        return;
                    }
                }
            };
            lock().notice = Some("Reading songs…".into());
            let tracks = load_playlist(&path);
            let mut s = lock();
            match tracks {
                Ok(t) => {
                    s.prefs.playlist = Some(path);
                    let written = (|| -> Result<()> {
                        if let Some(dir) = prefs_path.parent() {
                            std::fs::create_dir_all(dir)?;
                        }
                        std::fs::write(&prefs_path, toml::to_string(&s.prefs)?)?;
                        Ok(())
                    })();
                    s.notice = Some(match written {
                        Ok(()) => format!("{} tracks ready.", t.len()),
                        Err(e) => format!(
                            "{} tracks ready, but could not save selection: {e}",
                            t.len()
                        ),
                    });
                }
                Err(e) => s.notice = Some(format!("Could not open music: {e}")),
            }
        });
    }

    fn save_prefs(&self, prefs: &Prefs) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.prefs_path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let text = toml::to_string(prefs).map_err(std::io::Error::other)?;
            std::fs::write(&self.prefs_path, text)
        };
        if let Err(e) = write() {
            tracing::warn!("could not save preferences: {e}");
        }
    }
}

impl Backend for AppBackend {
    fn status(&self) -> HomeStatus {
        let s = self.lock();
        let p = &s.prefs;
        HomeStatus {
            spotify: s.spotify.clone(),
            playlist: p.playlist.clone(),
            projectm_available: self.projectm,
            redirect_uri: s.cfg.spotify.redirect_uri.clone(),
            choices: Choices {
                source: Source::ALL
                    .iter()
                    .copied()
                    .find(|v| p.source.as_deref() == Some(v.label()))
                    .unwrap_or_default(),
                visual: match p.mode.unwrap_or(s.cfg.visualizer.mode) {
                    Mode::Hybrid if self.projectm => VisualChoice::Hybrid,
                    Mode::Milkdrop if self.projectm => VisualChoice::Milkdrop,
                    _ => VisualChoice::Lyrics,
                },
                layout: match p.layout.unwrap_or(s.cfg.visualizer.layout) {
                    Layout::Single => LayoutMode::Single,
                    Layout::Independent => LayoutMode::Independent,
                    Layout::SharedCanvas => LayoutMode::SharedCanvas,
                },
                fullscreen: p.fullscreen.unwrap_or(s.cfg.visualizer.fullscreen),
                reduced_motion: p.reduced_motion.unwrap_or(s.cfg.visualizer.reduced_motion),
                spotify_offset_ms: p.spotify_offset_ms.unwrap_or(s.cfg.spotify.offset_ms),
                preset: p.preset.unwrap_or(s.cfg.visualizer.preset),
                theme: p.theme.unwrap_or(s.cfg.visualizer.theme),
                lettering: p.font.unwrap_or(s.cfg.visualizer.font),
                mix: p.effects.unwrap_or(s.cfg.visualizer.effects),
                sleep_timer_min: p
                    .sleep_timer_min
                    .unwrap_or(s.cfg.visualizer.sleep_timer_min),
                check_updates: p.check_updates.unwrap_or(s.cfg.updates.check),
                party: p.party.unwrap_or(s.cfg.visualizer.party),
                remote: p.remote.unwrap_or(s.cfg.remote.enabled),
                system_sound: p
                    .system_sound
                    .unwrap_or(s.cfg.audio.source == AudioSource::System),
                beat_delay_ms: p.beat_delay_ms.or(s.cfg.audio.delay_ms),
                lyrics_ai: p.lyrics_ai.unwrap_or_default(),
            },
            lyrics_api: lyrics_api(p),
            screens: p.screens.clone(),
            update: s
                .update
                .clone()
                .filter(|_| p.check_updates != Some(false))
                .map(|v| (v, updates::RELEASES_URL)),
            notice: s.notice.clone(),
            extract: self.extract.status(),
            exporting: s
                .export
                .as_ref()
                .is_some_and(|job| !job.worker.is_finished()),
        }
    }

    fn save_client_id(&self, client_id: &str) -> Result<(), String> {
        if !valid_client_id(client_id) {
            return Err(
                "That does not look like a Client ID (32 letters and digits from your Spotify app's settings)."
                    .into(),
            );
        }
        let prefs = {
            let mut s = self.lock();
            s.prefs.client_id = Some(client_id.to_string());
            s.cfg.spotify.client_id = Some(client_id.to_string());
            s.spotify = initial_spotify_status(&s.cfg);
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
        Ok(())
    }

    fn forget_client_id(&self) {
        let prefs = {
            let mut s = self.lock();
            s.prefs.client_id = None;
            // An ID from SPOTIFY_CLIENT_ID or config.toml still applies.
            s.cfg.spotify.client_id = crate::config::Config::load(&s.config_path)
                .ok()
                .and_then(|c| c.spotify.client_id);
            if s.cfg.spotify.client_id.is_some() {
                s.notice = Some(
                    "The Client ID comes from SPOTIFY_CLIENT_ID or config.toml; change it there."
                        .into(),
                );
            }
            s.spotify = initial_spotify_status(&s.cfg);
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
    }

    fn connect_spotify(&self) {
        let (sc, store) = {
            let mut s = self.lock();
            if s.spotify == SpotifyStatus::Connecting {
                return;
            }
            let (Ok(sc), Ok(store)) = (spotify_cfg(&s.cfg), token_store(&s.cfg)) else {
                s.spotify = SpotifyStatus::Error("Spotify is not set up".into());
                return;
            };
            s.spotify = SpotifyStatus::Connecting;
            (sc, store)
        };
        let state = self.state.clone();
        self.rt.spawn(async move {
            // The user logs in on Spotify's own page in their browser;
            // SpotVisual only receives the authorization code on 127.0.0.1.
            let r = spotify::authorize(
                &sc,
                store.as_ref(),
                |url| spotvisual_render::open_url(url.as_str()),
                Duration::from_secs(180),
            )
            .await;
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.spotify = match r {
                Ok(()) => SpotifyStatus::Connected,
                Err(e) => SpotifyStatus::Error(e.to_string()),
            };
        });
    }

    fn disconnect_spotify(&self) {
        let mut s = self.lock();
        if let Ok(store) = token_store(&s.cfg)
            && let Err(e) = store.delete()
        {
            s.notice = Some(format!("Could not remove the stored login: {e}"));
            return;
        }
        s.spotify = SpotifyStatus::Disconnected;
    }

    fn choose_playlist(&self) {
        self.select_playlist(false, None);
    }

    fn choose_music_folder(&self, dropped: Option<PathBuf>) {
        self.select_playlist(true, dropped);
    }

    fn extract(&self, action: spotvisual_render::ExtractAction) {
        self.extract.action(&self.rt, action);
    }

    fn save_lyrics_api(&self, base: &str, model: &str, key: &str) -> Result<(), String> {
        let (base, model, key) = (base.trim(), model.trim(), key.trim());
        check_provider(base, model, key).map_err(|e| e.to_string())?;
        let prefs = {
            let mut s = self.lock();
            if !key.is_empty() {
                lyrics_key_store(&s.cfg)
                    .map_err(|e| e.to_string())
                    .and_then(|store| store.save(key))
                    .map_err(|e| format!("Could not save the API key: {e}"))?;
                s.prefs.lyrics_api_key_saved = true;
            }
            s.prefs.lyrics_api_base = Some(base.into());
            s.prefs.lyrics_api_model = Some(model.into());
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
        self.use_provider();
        Ok(())
    }

    fn forget_lyrics_key(&self) -> Result<(), String> {
        let prefs = {
            let mut s = self.lock();
            lyrics_key_store(&s.cfg)
                .map_err(|e| e.to_string())
                .and_then(|store| store.delete())
                .map_err(|e| format!("Could not remove the API key: {e}"))?;
            s.prefs.lyrics_api_key_saved = false;
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
        self.use_provider();
        Ok(())
    }

    fn export_video(&self, choices: Choices) {
        let mut s = self.lock();
        if s.export
            .as_ref()
            .is_some_and(|job| !job.worker.is_finished())
        {
            return;
        }
        let playlist = match choices.source {
            Source::Demo => None,
            Source::Playlist => match &s.prefs.playlist {
                Some(path) => Some(path.clone()),
                None => return,
            },
            _ => return,
        };
        let mut cfg = s.cfg.clone();
        apply_look(&mut cfg, &choices);
        cfg.visualizer.reduced_motion = choices.reduced_motion;
        let cancel = CancellationToken::new();
        let check = cancel.clone();
        let state = self.state.clone();
        let rt = self.rt.clone();
        s.notice = Some("Choose where to save the video…".into());
        match std::thread::Builder::new()
            .name("spotvisual-export".into())
            .spawn(move || {
                let notice = |msg| state.lock().unwrap_or_else(|e| e.into_inner()).notice = msg;
                let result = (|| -> Result<Option<PathBuf>> {
                    let Some(out) = rt.block_on(export::choose_output(&check))? else {
                        return Ok(None);
                    };
                    let args = export::ExportArgs::home(playlist, out.clone());
                    export::run(&cfg, &args, &check, |done, total| {
                        if done == total || done % u64::from(export::DEFAULT_FPS) == 0 {
                            notice(Some(format!("Exporting video… {done}/{total} frames")));
                        }
                    })?;
                    Ok(Some(out))
                })();
                notice(match result {
                    Ok(Some(path)) => Some(format!("Saved video to {}", path.display())),
                    Ok(None) => None,
                    Err(e) => Some(format!("Video export failed: {e:#}")),
                });
            }) {
            Ok(worker) => s.export = Some(ExportJob { cancel, worker }),
            Err(e) => s.notice = Some(format!("Could not start video export: {e}")),
        }
    }

    fn start(&self, request: &StartRequest) -> Result<Session, String> {
        let mut s = self.lock();
        s.notice = None;
        if let Some(old) = s.engine.take() {
            old.stop();
        }
        let c = request.choices;
        let view = ViewArgs {
            mode: Some(match c.visual {
                VisualChoice::Lyrics => Mode::Lyrics,
                VisualChoice::Hybrid => Mode::Hybrid,
                VisualChoice::Milkdrop => Mode::Milkdrop,
            }),
            layout: Some(match c.layout {
                LayoutMode::Single => Layout::Single,
                LayoutMode::Independent => Layout::Independent,
                LayoutMode::SharedCanvas => Layout::SharedCanvas,
            }),
            windowed: !c.fullscreen,
            reduced_motion: c.reduced_motion,
            ..Default::default()
        };
        let mut cfg = s.cfg.clone();
        apply_look(&mut cfg, &c);
        cfg.visualizer.sleep_timer_min = c.sleep_timer_min;
        cfg.remote.enabled = c.remote;
        cfg.audio.source = if c.system_sound {
            AudioSource::System
        } else {
            AudioSource::Local
        };
        cfg.audio.delay_ms = c.beat_delay_ms.map(|d| d.min(MAX_DELAY_MS));
        let started = match request.source {
            Source::Demo => start_local(&cfg, &view, demo_tracks(Duration::from_secs(36)), "demo"),
            Source::Players => start_mpris(&cfg, &view),
            Source::Playlist => match &s.prefs.playlist {
                Some(p) => load_playlist(p)
                    .map_err(anyhow::Error::from)
                    .and_then(|t| start_local(&cfg, &view, t, "local")),
                None => Err(anyhow::anyhow!("Choose a playlist first.")),
            },
            Source::Spotify => {
                cfg.spotify.offset_ms = c.spotify_offset_ms;
                start_spotify(&cfg, &view)
            }
        };
        let (config, link, engine) = started.map_err(|e| format!("{e:#}"))?;
        s.engine = Some(engine);
        Ok(Session { config, link })
    }

    fn stop(&self) {
        let engine = self.lock().engine.take();
        if let Some(e) = engine {
            e.stop();
        }
    }

    fn save_choices(&self, c: &Choices) {
        let prefs = {
            let mut s = self.lock();
            s.prefs.source = Some(c.source.label().into());
            s.prefs.mode = Some(match c.visual {
                VisualChoice::Lyrics => Mode::Lyrics,
                VisualChoice::Hybrid => Mode::Hybrid,
                VisualChoice::Milkdrop => Mode::Milkdrop,
            });
            s.prefs.layout = Some(match c.layout {
                LayoutMode::Single => Layout::Single,
                LayoutMode::Independent => Layout::Independent,
                LayoutMode::SharedCanvas => Layout::SharedCanvas,
            });
            s.prefs.fullscreen = Some(c.fullscreen);
            s.prefs.reduced_motion = Some(c.reduced_motion);
            s.prefs.spotify_offset_ms = Some(c.spotify_offset_ms);
            s.prefs.preset = Some(c.preset);
            s.prefs.theme = Some(c.theme);
            s.prefs.font = Some(c.lettering);
            s.prefs.effects = Some(c.mix);
            s.prefs.sleep_timer_min = Some(c.sleep_timer_min);
            if c.check_updates && s.prefs.check_updates == Some(false) {
                self.check_updates();
            }
            s.prefs.check_updates = Some(c.check_updates);
            s.prefs.party = Some(c.party);
            s.prefs.remote = Some(c.remote);
            s.prefs.system_sound = Some(c.system_sound);
            s.prefs.beat_delay_ms = c.beat_delay_ms;
            s.prefs.lyrics_ai = Some(c.lyrics_ai);
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
    }

    fn save_screens(&self, screens: &[ScreenSetup]) {
        let prefs = {
            let mut s = self.lock();
            s.prefs.screens = screens.to_vec();
            s.prefs.clone()
        };
        self.save_prefs(&prefs);
    }

    fn song_looks(&self) -> Vec<(String, SongLook)> {
        let all = crate::song_looks().map(|l| l.saved).unwrap_or_default();
        all.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
    }

    fn forget_song_look(&self, track: &str) {
        if let Some(l) = crate::song_looks() {
            let _ = l.save.send((track.into(), None));
        }
    }
}

fn apply_look(cfg: &mut Config, choices: &Choices) {
    cfg.visualizer.preset = choices.preset;
    cfg.visualizer.theme = choices.theme;
    cfg.visualizer.font = choices.lettering;
    cfg.visualizer.effects = choices.mix;
    cfg.visualizer.party = choices.party;
}

/// The system's own dialog, through a program that prints the chosen path.
fn file_chooser(folder: bool) -> (std::process::Command, &'static str) {
    let (name, args): (_, &[&str]) = if cfg!(windows) && folder {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description = 'Choose a music folder'; \
             if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }";
        ("powershell", &["-NoProfile", "-STA", "-Command", script])
    } else if cfg!(target_os = "macos") && folder {
        (
            "osascript",
            &[
                "-e",
                "POSIX path of (choose folder with prompt \"Choose a music folder\")",
            ],
        )
    } else if folder {
        (
            "zenity",
            &[
                "--file-selection",
                "--directory",
                "--title=Choose a music folder",
            ],
        )
    } else if cfg!(windows) {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title = 'Choose a SpotVisual playlist'; \
             $d.Filter = 'Playlist (JSON)|*.json'; \
             if ($d.ShowDialog() -eq 'OK') { $d.FileName }";
        ("powershell", &["-NoProfile", "-STA", "-Command", script])
    } else if cfg!(target_os = "macos") {
        let script = "POSIX path of (choose file with prompt \
             \"Choose a SpotVisual playlist\" of type {\"public.json\"})";
        ("osascript", &["-e", script])
    } else {
        (
            "zenity",
            &[
                "--file-selection",
                "--title=Choose a SpotVisual playlist",
                "--file-filter=Playlist (JSON) | *.json",
            ],
        )
    };
    let mut command = std::process::Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.args(args);
    (command, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::planner::{Amount, EffectKind};

    #[test]
    fn client_id_shape() {
        assert!(valid_client_id("0123456789abcdef0123456789ABCDEF"));
        assert!(!valid_client_id(""));
        assert!(!valid_client_id("0123456789abcdef0123456789abcde")); // 31
        assert!(!valid_client_id("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn prefs_round_trip() {
        let mut mix = EffectMix::default();
        mix.set(EffectKind::Travel, Amount::Off);
        let p = Prefs {
            client_id: Some("0123456789abcdef0123456789abcdef".into()),
            playlist: Some("/music/list.json".into()),
            source: Some("Demo".into()),
            mode: Some(Mode::Hybrid),
            layout: Some(Layout::SharedCanvas),
            fullscreen: Some(true),
            reduced_motion: Some(false),
            spotify_offset_ms: Some(-120),
            preset: Some(Preset::MatchCut),
            theme: Some(Theme::Dark),
            font: Some(Lettering::Pacifico),
            effects: Some(mix),
            sleep_timer_min: Some(45),
            check_updates: Some(false),
            party: Some(true),
            remote: Some(true),
            system_sound: Some(true),
            beat_delay_ms: Some(170),
            lyrics_ai: Some(true),
            lyrics_api_base: Some("https://example.org/v1".into()),
            lyrics_api_model: Some("some/model".into()),
            lyrics_api_key_saved: true,
            screens: vec![ScreenSetup {
                name: "DP-1".into(),
                on: true,
                x: -100.0,
                y: 0.0,
                scale: 1.25,
            }],
        };
        let back: Prefs = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.mode, Some(Mode::Hybrid));
        assert_eq!(back.layout, Some(Layout::SharedCanvas));
        assert_eq!(back.playlist, p.playlist);
        assert_eq!(back.spotify_offset_ms, Some(-120));
        assert_eq!(back.preset, Some(Preset::MatchCut));
        assert_eq!(back.theme, Some(Theme::Dark));
        assert_eq!(back.font, Some(Lettering::Pacifico));
        assert_eq!(back.effects, Some(mix));
        assert_eq!(back.sleep_timer_min, Some(45));
        assert_eq!(back.check_updates, Some(false));
        assert_eq!((back.party, back.remote), (Some(true), Some(true)));
        assert_eq!(
            (back.system_sound, back.beat_delay_ms),
            (Some(true), Some(170))
        );
        assert_eq!(back.screens, p.screens);
        assert_eq!(back.lyrics_ai, Some(true));
        let api = lyrics_api(&back);
        assert_eq!(
            (&*api.base, &*api.model, api.key_saved),
            ("https://example.org/v1", "some/model", true)
        );
        // Files from before these settings still load.
        assert!(toml::from_str::<Prefs>("fullscreen = true").is_ok());
    }
}
