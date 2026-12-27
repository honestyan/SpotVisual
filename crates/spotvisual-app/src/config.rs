//! `config.toml` (XDG config dir) with environment overrides. See config.example.toml.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use spotvisual_core::compose::Lettering;
use spotvisual_core::planner::{EffectMix, PlannerConfig, Preset, Theme};
use spotvisual_core::topology::DisplaySpec;
use spotvisual_core::{DisplayProfile, VisualMode};
use spotvisual_engine::audio::MAX_DELAY_MS;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    Single,
    /// Independent composition per monitor (alias: dual-screen).
    #[serde(alias = "dual-screen")]
    #[value(alias = "dual-screen")]
    Independent,
    SharedCanvas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Lyrics,
    Milkdrop,
    Hybrid,
    Ambient,
}

impl Mode {
    pub fn visual(self) -> VisualMode {
        match self {
            Mode::Lyrics => VisualMode::Lyrics,
            Mode::Milkdrop => VisualMode::Milkdrop,
            Mode::Hybrid => VisualMode::Hybrid,
            Mode::Ambient => VisualMode::Ambient,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Low,
    Balanced,
    High,
    Auto,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Visualizer {
    pub fullscreen: bool,
    pub target_fps: u32,
    pub mode: Mode,
    pub quality: Quality,
    pub layout: Layout,
    pub reduced_motion: bool,
    pub preset: Preset,
    pub theme: Theme,
    /// Font of ordinary lyrics.
    pub font: Lettering,
    /// Effect groups to use more or not at all, e.g. `{ match_cut = "more" }`.
    pub effects: EffectMix,
    pub offset_ms: i64,
    pub background_fps: u32,
    /// Keep the screen on while music plays.
    pub keep_awake: bool,
    /// Pause the music after this many minutes (0 = never).
    pub sleep_timer_min: u32,
    /// Bigger text, the next song and a QR code of this one.
    pub party: bool,
}

impl Default for Visualizer {
    fn default() -> Self {
        Self {
            fullscreen: true,
            target_fps: 60,
            mode: Mode::Lyrics,
            quality: Quality::Balanced,
            layout: Layout::Single,
            reduced_motion: false,
            preset: Preset::Adaptive,
            theme: Theme::Vivid,
            font: Lettering::default(),
            effects: EffectMix::default(),
            offset_ms: 0,
            background_fps: 30,
            keep_awake: true,
            sleep_timer_min: 0,
            party: false,
        }
    }
}

/// Web page for a phone on the same network to skip songs and change styles.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Remote {
    pub enabled: bool,
    pub port: u16,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 8890,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Updates {
    /// Ask GitHub, when the home screen opens, whether a newer version is out.
    pub check: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Self { check: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectM {
    pub enabled: bool,
    pub background_fps: u32,
    pub render_scale: f32,
    pub max_internal_width: u32,
    pub max_internal_height: u32,
    pub background_opacity: f32,
    pub preset_dirs: Vec<PathBuf>,
}

impl Default for ProjectM {
    fn default() -> Self {
        Self {
            enabled: false,
            background_fps: 30,
            render_scale: 0.65,
            max_internal_width: 1280,
            max_internal_height: 720,
            background_opacity: 0.85,
            preset_dirs: Vec::new(),
        }
    }
}

/// The sound that beats and MilkDrop follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSource {
    /// Only what SpotVisual plays itself (demo and local playlists).
    Local,
    /// With Spotify and other players: everything this computer plays.
    System,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    pub source: AudioSource,
    pub fft_size: usize,
    /// How much later than the sound the visuals react (Bluetooth speakers).
    /// Not set = 150 for Bluetooth, 0 for everything else.
    pub delay_ms: Option<u32>,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            source: AudioSource::Local,
            fft_size: 2048,
            delay_ms: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Prefetch {
    pub depth: usize,
    pub max_concurrent_jobs: usize,
}

impl Default for Prefetch {
    fn default() -> Self {
        Self {
            depth: 5,
            max_concurrent_jobs: 2,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cache {
    pub max_mb: u64,
    pub missing_ttl_secs: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            max_mb: 500,
            missing_ttl_secs: 600,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStoreKind {
    Keyring,
    /// Explicit opt-in: 0600 file in a 0700 directory.
    File,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Spotify {
    /// Public client ID (not a secret); prefer SPOTIFY_CLIENT_ID.
    pub client_id: Option<String>,
    pub redirect_uri: String,
    pub playback_poll_ms: u64,
    pub queue_poll_ms: u64,
    pub token_store: TokenStoreKind,
    /// Keep false unless you have verified the rights/approval required to
    /// synchronize Spotify playback with lyrics or visuals (README).
    pub synchronized_visuals_authorized: bool,
    /// Added to visualizer.offset_ms for Spotify sessions only: compensates the
    /// lag between Spotify's reported position and what you hear (positive =
    /// lyrics earlier).
    pub offset_ms: i64,
}

impl Default for Spotify {
    fn default() -> Self {
        Self {
            client_id: None,
            redirect_uri: spotvisual_engine::spotify::DEFAULT_REDIRECT.into(),
            playback_poll_ms: 1500,
            queue_poll_ms: 12_000,
            token_store: TokenStoreKind::Keyring,
            synchronized_visuals_authorized: false,
            offset_ms: 0,
        }
    }
}

/// Other media players on this computer (MPRIS).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mpris {
    /// Look up lyrics on LRCLIB by title and artist. Off = only your own files.
    pub online_lyrics: bool,
}

impl Default for Mpris {
    fn default() -> Self {
        Self {
            online_lyrics: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Diagnostics {
    /// Opt-in local JSON-lines log of lyric availability, timing and drift.
    pub session_log: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ai {
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SharedCanvas {
    pub bezel_gap: f32,
    pub choreography: Option<String>,
    /// Manual arrangement (logical px, +y down). Empty = detect from monitors.
    pub displays: Vec<DisplaySpec>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Display {
    pub monitor: Option<usize>,
    pub offset_ms: i64,
    pub palette_shift: u8,
    pub reduced_motion: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub visualizer: Visualizer,
    pub projectm: ProjectM,
    pub audio: Audio,
    pub prefetch: Prefetch,
    pub cache: Cache,
    pub spotify: Spotify,
    pub mpris: Mpris,
    pub ai: Ai,
    pub diagnostics: Diagnostics,
    pub updates: Updates,
    pub remote: Remote,
    pub shared_canvas: SharedCanvas,
    pub displays: Vec<Display>,
}

impl Config {
    pub fn planner(&self) -> PlannerConfig {
        PlannerConfig {
            preset: self.visualizer.preset,
            theme: self.visualizer.theme,
            mix: self.visualizer.effects,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str::<Config>(&s)
                .with_context(|| format!("invalid config {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        cfg.apply_env(|k| std::env::var(k).ok())?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Environment overrides (`SPOTVISUAL_*`, `SPOTIFY_CLIENT_ID`).
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> Result<()> {
        fn parse<T: std::str::FromStr>(k: &str, v: String) -> Result<T> {
            v.trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid value for {k}"))
        }
        if let Some(v) = get("SPOTIFY_CLIENT_ID").filter(|v| !v.trim().is_empty()) {
            self.spotify.client_id = Some(v.trim().to_string());
        }
        if let Some(v) = get("SPOTVISUAL_OFFSET_MS") {
            self.visualizer.offset_ms = parse("SPOTVISUAL_OFFSET_MS", v)?;
        }
        if let Some(v) = get("SPOTVISUAL_REDUCED_MOTION") {
            self.visualizer.reduced_motion = parse("SPOTVISUAL_REDUCED_MOTION", v)?;
        }
        if let Some(v) = get("SPOTVISUAL_FULLSCREEN") {
            self.visualizer.fullscreen = parse("SPOTVISUAL_FULLSCREEN", v)?;
        }
        if let Some(v) = get("SPOTVISUAL_CACHE_MAX_MB") {
            self.cache.max_mb = parse("SPOTVISUAL_CACHE_MAX_MB", v)?;
        }
        if let Some(v) = get("SPOTVISUAL_PREFETCH_DEPTH") {
            self.prefetch.depth = parse("SPOTVISUAL_PREFETCH_DEPTH", v)?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if !(1..=20).contains(&self.prefetch.depth) {
            bail!("prefetch.depth must be 1..=20");
        }
        if !(1..=2).contains(&self.prefetch.max_concurrent_jobs) {
            bail!(
                "prefetch.max_concurrent_jobs must be 1 or 2 (bounded for this hardware profile)"
            );
        }
        if !(1..=144).contains(&self.visualizer.target_fps)
            || !(1..=60).contains(&self.visualizer.background_fps)
        {
            bail!("visualizer fps out of range");
        }
        if self.visualizer.sleep_timer_min > 24 * 60 {
            bail!("visualizer.sleep_timer_min must be at most 1440");
        }
        if self.visualizer.offset_ms.abs() > 10_000 {
            bail!("visualizer.offset_ms must be within ±10000");
        }
        if self.spotify.offset_ms.abs() > 10_000 {
            bail!("spotify.offset_ms must be within ±10000");
        }
        if ![1024, 2048].contains(&self.audio.fft_size) {
            bail!("audio.fft_size must be 1024 or 2048");
        }
        if self.audio.delay_ms.is_some_and(|d| d > MAX_DELAY_MS) {
            bail!("audio.delay_ms must be at most {MAX_DELAY_MS}");
        }
        if self.cache.max_mb == 0 {
            bail!("cache.max_mb must be > 0");
        }
        if self.ai.enabled {
            bail!(
                "ai.enabled: the optional AI planner is not implemented; the procedural planner is always used"
            );
        }
        Ok(())
    }

    pub fn display_profiles(&self, mode: VisualMode) -> Vec<DisplayProfile> {
        let mut v: Vec<DisplayProfile> = self
            .displays
            .iter()
            .enumerate()
            .map(|(i, d)| DisplayProfile {
                monitor: d.monitor.or(Some(i)),
                mode,
                palette_shift: d.palette_shift,
                offset_ms: d.offset_ms,
                reduced_motion: d.reduced_motion,
            })
            .collect();
        if v.is_empty() {
            v.push(DisplayProfile {
                mode,
                ..Default::default()
            });
        }
        v
    }
}

pub struct Paths {
    pub config_file: PathBuf,
    /// Choices made in the home screen (client ID, playlist, display options).
    pub app_state: PathBuf,
    pub cache_db: PathBuf,
    pub token_file: PathBuf,
    /// User lyrics files that replace online lyrics ("Artist - Title.lrc").
    pub lyrics_dir: PathBuf,
    /// Lyrics match picked per track with the L key.
    pub lyrics_choices: PathBuf,
    /// Lyrics offset remembered per Spotify playback device.
    pub device_offsets: PathBuf,
    /// Lyrics offset remembered per track.
    pub song_offsets: PathBuf,
    /// Songs with a style, colours and font of their own.
    pub song_looks: PathBuf,
    /// Word times tapped by the user (no lyrics text).
    pub taps: PathBuf,
    pub session_log: PathBuf,
}

pub fn paths() -> Result<Paths> {
    let dirs = directories::ProjectDirs::from("", "", "spotvisual")
        .context("cannot determine home directory")?;
    Ok(Paths {
        config_file: dirs.config_dir().join("config.toml"),
        app_state: dirs.config_dir().join("app-state.toml"),
        cache_db: dirs.cache_dir().join("timelines.sqlite"),
        token_file: dirs
            .data_local_dir()
            .join("private")
            .join("spotify-refresh-token"),
        lyrics_dir: dirs.config_dir().join("lyrics"),
        lyrics_choices: dirs.data_local_dir().join("lyrics-choices.json"),
        device_offsets: dirs.config_dir().join("device-offsets.toml"),
        song_offsets: dirs.data_local_dir().join("song-offsets.toml"),
        song_looks: dirs.data_local_dir().join("song-looks.toml"),
        taps: dirs.data_local_dir().join("tapped-words.json"),
        session_log: dirs
            .state_dir()
            .unwrap_or(dirs.data_local_dir())
            .join("session-log.jsonl"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::planner::{Amount, EffectKind};

    #[test]
    fn example_config_parses() {
        let src = include_str!("../../../config.example.toml");
        let cfg: Config = toml::from_str(src).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.prefetch.depth, 5);
        assert_eq!(cfg.visualizer.layout, Layout::Single);
        assert!(!cfg.spotify.synchronized_visuals_authorized);
    }

    #[test]
    fn env_overrides_and_validation() {
        let mut cfg = Config::default();
        cfg.apply_env(|k| match k {
            "SPOTIFY_CLIENT_ID" => Some(" abc ".into()),
            "SPOTVISUAL_OFFSET_MS" => Some("-150".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.spotify.client_id.as_deref(), Some("abc"));
        assert_eq!(cfg.visualizer.offset_ms, -150);
        assert!(
            cfg.apply_env(|k| (k == "SPOTVISUAL_OFFSET_MS").then(|| "x".into()))
                .is_err()
        );
        let mix = toml::from_str::<Config>("[visualizer.effects]\ntunnel = \"off\"").unwrap();
        assert_eq!(mix.planner().mix.get(EffectKind::Tunnel), Amount::Off);
        assert!(toml::from_str::<Config>("[visualizer.effects]\nbogus = \"off\"").is_err());
        cfg.prefetch.max_concurrent_jobs = 8;
        assert!(cfg.validate().is_err());
        assert!(
            toml::from_str::<Config>("[visualizer]\nbogus = 1").is_err(),
            "unknown keys rejected"
        );
        assert_eq!(
            toml::from_str::<Config>("[visualizer]\nlayout = \"dual-screen\"")
                .unwrap()
                .visualizer
                .layout,
            Layout::Independent
        );
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(&dir.path().join("none.toml")).unwrap();
        assert_eq!(cfg.cache.max_mb, 500);
        assert_eq!(cfg.display_profiles(VisualMode::Lyrics).len(), 1);
    }
}
