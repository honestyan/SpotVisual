//! Runtime services: playback providers (demo, local files, Spotify metadata, MPRIS players),
//! predictive timeline preparation, persistent cache and audio analysis.
//! Nothing here runs on the render thread except the non-blocking `audio::Analyzer`.

pub mod audio;
pub mod awake;
pub mod cache;
pub mod cover;
pub mod demo;
pub mod local;
pub mod lrclib;
pub mod mpris;
pub mod overrides;
pub mod provider;
pub mod remote;
pub mod scheduler;
pub mod spotify;
pub mod updates;
pub mod watcher;
