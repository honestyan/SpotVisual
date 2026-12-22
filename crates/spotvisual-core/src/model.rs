//! Provider-independent shared models.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Instant;

/// Stable track identity: provider namespace + provider ID (or a local file
/// fingerprint). Artist/title/duration are only used for matching, never as the
/// sole identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TrackKey {
    pub namespace: String,
    pub id: String,
}

impl TrackKey {
    pub fn new(namespace: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            id: id.into(),
        }
    }
}

impl fmt::Display for TrackKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub key: TrackKey,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    /// `None` when the provider does not know the duration.
    pub duration_ms: Option<u64>,
    pub art: Option<String>,
    /// Web page of the song, for the QR code in party mode.
    pub link: Option<String>,
}

impl Track {
    pub fn artist_line(&self) -> String {
        self.artists.join(", ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    Playing,
    Paused,
    Stopped,
}

/// One observation of the player. `sampled_at` is a local monotonic instant
/// (for remote providers: the request midpoint).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSnapshot {
    pub track: Option<Track>,
    pub status: PlaybackStatus,
    pub position_ms: u64,
    pub rate: f32,
    pub sampled_at: Instant,
    /// Half the request round-trip for remote providers; zero for local.
    pub uncertainty_ms: u64,
    pub source_id: String,
    /// Provider-side generation: bumps on explicit discontinuities the provider
    /// knows about (skip, seek, repeat restart).
    pub generation: u64,
    /// Monotonic observation counter, used to drop out-of-order observations.
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueueSnapshot {
    /// Upcoming tracks in order (not including the current track).
    pub tracks: Vec<Track>,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparationState {
    Missing,
    Queued,
    FetchingLyrics,
    Planning,
    Ready,
    Failed,
    Unsupported,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    #[default]
    Single,
    DualScreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualMode {
    #[default]
    Lyrics,
    Milkdrop,
    Hybrid,
    Ambient,
}

/// Per-display composition settings. The playback clock is shared; everything
/// here is local to one window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayProfile {
    /// Monitor index as enumerated by the windowing system; `None` = primary.
    pub monitor: Option<usize>,
    pub mode: VisualMode,
    /// Shifts palette choices so two screens never look identical.
    pub palette_shift: u8,
    /// Positive values show lyrics EARLIER (lyric_position = position + offset).
    pub offset_ms: i64,
    pub reduced_motion: bool,
}

impl Default for DisplayProfile {
    fn default() -> Self {
        Self {
            monitor: None,
            mode: VisualMode::Lyrics,
            palette_shift: 0,
            offset_ms: 0,
            reduced_motion: false,
        }
    }
}
