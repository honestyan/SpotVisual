//! Playback watcher: polls a provider (never per frame), forwards observations
//! to the renderer and keeps the scheduler's queue window current.

use crate::cover::Cover;
use crate::lrclib::LyricsHit;
use crate::provider::{PlaybackError, PlaybackProvider};
use crate::scheduler::{SchedulerEvent, SchedulerHandle};
use spotvisual_core::{PlaybackSnapshot, PlaybackStatus, QueueSnapshot, TrackKey};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Playback(PlaybackSnapshot),
    Queue(QueueSnapshot),
    Prepared(SchedulerEvent),
    /// A track's album cover, or `None` when it could not be read.
    Cover(TrackKey, Option<Cover>),
    /// Answer to `PlayerCommand::SearchLyrics` for `text`.
    LyricsFound {
        text: String,
        found: Result<Vec<LyricsHit>, String>,
    },
    /// Human-readable provider status (errors, rate limits); no secrets.
    Status(String),
    /// Short message flashed on screen (e.g. a failed play/pause request).
    Notice(String),
    Disconnected,
}

pub type EngineSink = Arc<dyn Fn(EngineEvent) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct WatchConfig {
    pub active_poll: Duration,
    pub idle_poll: Duration,
    pub queue_poll: Duration,
    /// Consecutive failures before reporting the provider as disconnected.
    pub disconnect_after: u32,
}

impl WatchConfig {
    pub fn local() -> Self {
        Self {
            active_poll: Duration::from_millis(100),
            idle_poll: Duration::from_millis(250),
            queue_poll: Duration::from_millis(500),
            disconnect_after: 3,
        }
    }
    /// Local D-Bus calls. Polls often because players refresh their position
    /// rarely, and only a fresh reading is exact.
    pub fn mpris() -> Self {
        Self {
            active_poll: Duration::from_millis(200),
            idle_poll: Duration::from_secs(1),
            queue_poll: Duration::from_secs(3_600),
            disconnect_after: 3,
        }
    }
    pub fn spotify(playback_poll_ms: u64, queue_poll_ms: u64) -> Self {
        Self {
            active_poll: Duration::from_millis(playback_poll_ms.max(1_000)),
            idle_poll: Duration::from_secs(5),
            queue_poll: Duration::from_millis(queue_poll_ms.max(5_000)),
            disconnect_after: 3,
        }
    }
}

pub async fn watch(
    provider: Arc<dyn PlaybackProvider>,
    scheduler: SchedulerHandle,
    cfg: WatchConfig,
    sink: EngineSink,
    cancel: CancellationToken,
) {
    let mut last_track: Option<TrackKey> = None;
    let mut last_queue = QueueSnapshot::default();
    let mut last_queue_at: Option<Instant> = None;
    let mut failures = 0u32;
    loop {
        let mut delay = cfg.idle_poll;
        match provider.current().await {
            Ok(snap) => {
                failures = 0;
                let key = snap.track.as_ref().map(|t| t.key.clone());
                let changed = key != last_track;
                last_track = key;
                if snap.status == PlaybackStatus::Playing {
                    delay = cfg.active_poll;
                }
                let current = snap.track.clone();
                sink(EngineEvent::Playback(snap));
                if changed || last_queue_at.is_none_or(|t| t.elapsed() >= cfg.queue_poll) {
                    match provider.queue().await {
                        Ok(q) => {
                            last_queue_at = Some(Instant::now());
                            if q != last_queue || changed {
                                last_queue = q.clone();
                                sink(EngineEvent::Queue(q));
                            }
                        }
                        Err(e) => {
                            last_queue_at = Some(Instant::now());
                            sink(EngineEvent::Status(format!("queue unavailable: {e}")));
                        }
                    }
                    scheduler.update(current, last_queue.tracks.clone());
                } else if changed {
                    scheduler.update(current, last_queue.tracks.clone());
                }
            }
            Err(PlaybackError::RateLimited { retry_after }) => {
                sink(EngineEvent::Status(format!(
                    "rate limited; waiting {}s",
                    retry_after.as_secs()
                )));
                delay = retry_after;
            }
            Err(e) => {
                failures += 1;
                sink(EngineEvent::Status(e.to_string()));
                if failures == cfg.disconnect_after {
                    last_track = None;
                    sink(EngineEvent::Disconnected);
                }
                // Bounded exponential backoff for network/server errors.
                delay = cfg
                    .idle_poll
                    .saturating_mul(1 << failures.min(4))
                    .min(Duration::from_secs(60));
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::demo_tracks;
    use crate::local::{LocalLyrics, LocalPlayer, PlayerCommand};
    use crate::scheduler::{Deps, ReadySource, SchedulerConfig, spawn_scheduler};
    use spotvisual_core::planner::ProceduralPlanner;
    use std::sync::Mutex;

    /// End-to-end: demo player + watcher + scheduler. Next track becomes Ready
    /// before the current one ends; skipping switches to a prepared timeline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn demo_prepares_ahead_and_survives_skips() {
        let tracks = demo_tracks(Duration::from_secs(4));
        let player = LocalPlayer::spawn(tracks.clone(), false, None);
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::default();
        let ev = events.clone();
        let sink: EngineSink = Arc::new(move |e| ev.lock().unwrap().push(e));
        let s2 = sink.clone();
        let scheduler = spawn_scheduler(
            SchedulerConfig::default(),
            Deps {
                lyrics: Arc::new(LocalLyrics::new(&tracks)),
                planner: Arc::new(ProceduralPlanner),
                cache: None,
            },
            Arc::new(move |e| s2(EngineEvent::Prepared(e))),
        );
        let cancel = CancellationToken::new();
        tokio::spawn(watch(
            Arc::new(player.clone()),
            scheduler,
            WatchConfig::local(),
            sink,
            cancel.clone(),
        ));
        let ready = |id: &str| {
            events.lock().unwrap().iter().any(|e| matches!(e, EngineEvent::Prepared(SchedulerEvent::Ready { key, .. }) if key.id == id))
        };
        let start = Instant::now();
        while !(ready("city-lights")
            && ready("paper-planes")
            && ready("static-bloom")
            && ready("night-drive"))
        {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "all four should be ready well before track 1 ends"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Skip twice quickly; the watcher must report the new current track.
        player.send(PlayerCommand::Next);
        player.send(PlayerCommand::Next);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let last_track = events.lock().unwrap().iter().rev().find_map(|e| match e {
            EngineEvent::Playback(s) => s.track.clone(),
            _ => None,
        });
        assert_eq!(last_track.unwrap().key.id, "static-bloom");
        // Becoming current re-publishes the cached timeline from memory.
        let mem = events.lock().unwrap().iter().any(|e| matches!(e, EngineEvent::Prepared(SchedulerEvent::Ready { key, source: ReadySource::Memory, .. }) if key.id == "static-bloom"));
        assert!(mem);
        cancel.cancel();
        player.send(PlayerCommand::Shutdown);
    }
}
