//! Provider interfaces. Object-safe (via `async_trait`) so the app can choose
//! providers at runtime. Provider-specific details never leak into core models.

use crate::local::PlayerCommand;
use async_trait::async_trait;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics};
use spotvisual_core::{PlaybackSnapshot, QueueSnapshot, Track};
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum PlaybackError {
    #[error("not authorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("rate limited, retry after {retry_after:?}")]
    RateLimited { retry_after: Duration },
    #[error("server error {0}")]
    Server(u16),
    #[error("network error: {0}")]
    Network(String),
    #[error("unexpected response: {0}")]
    Parse(String),
    #[error("provider disconnected")]
    Disconnected,
}

#[async_trait]
pub trait PlaybackProvider: Send + Sync {
    async fn current(&self) -> Result<PlaybackSnapshot, PlaybackError>;
    async fn queue(&self) -> Result<QueueSnapshot, PlaybackError>;
    /// Remote control on a key press. Commands the provider lacks are ignored.
    async fn control(&self, _cmd: &PlayerCommand) -> Result<(), PlaybackError> {
        Ok(())
    }
}

#[async_trait]
pub trait LyricsProvider: Send + Sync {
    /// Cheap source revision (file size/mtime, document hash...) used in the
    /// cache identity so edited lyrics invalidate cached timelines.
    async fn revision(&self, _track: &Track) -> Option<String> {
        None
    }
    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError>;
    /// Whether the provider's terms allow persisting derived lyric data.
    fn storage_allowed(&self) -> bool {
        false
    }
}

/// Used when synchronized lyrics are not authorized (e.g. Spotify metadata
/// without the required approval): every track gets a title/ambient timeline.
pub struct NoLyrics;

#[async_trait]
impl LyricsProvider for NoLyrics {
    async fn revision(&self, _track: &Track) -> Option<String> {
        Some("none".into())
    }
    async fn lyrics(&self, _track: &Track) -> Result<TimedLyrics, LyricsError> {
        Err(LyricsError::NotFound)
    }
}
