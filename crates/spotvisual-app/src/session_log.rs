//! Opt-in local session log (`[diagnostics] session_log = true`): one JSON
//! object per line with lyric availability, timing source, playback-position
//! drift and offset changes, so bug reports can include real data. It stays
//! on this machine; nothing is uploaded. Track IDs are logged, titles are not.

use serde_json::{Value, json};
use spotvisual_core::{PlaybackSnapshot, PlaybackStatus, PreparationState, TrackKey};
use spotvisual_engine::scheduler::SchedulerEvent;
use spotvisual_engine::watcher::{EngineEvent, EngineSink};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Start a new file once the log passes this size (one previous file kept).
const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Position jumps beyond this are seeks, not drift.
const SEEK_MS: i64 = 3_000;

enum Msg {
    Engine(Box<EngineEvent>),
    Offset(String, i64),
    Flush(SyncSender<()>),
}

#[derive(Clone)]
pub struct SessionLog {
    tx: Sender<Msg>,
}

impl SessionLog {
    pub fn start(path: PathBuf, provider: &str) -> Option<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok()?;
        }
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let _ = std::fs::rename(&path, path.with_extension("jsonl.1"));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| tracing::warn!("session log disabled: {e}"))
            .ok()?;
        tracing::info!("session log: {}", path.display());
        let (tx, rx) = channel();
        let provider = provider.to_string();
        std::thread::spawn(move || run(file, rx, &provider));
        Some(Self { tx })
    }

    /// Forward engine events to `inner` and record them.
    pub fn wrap(&self, inner: EngineSink) -> EngineSink {
        let tx = Mutex::new(self.tx.clone());
        Arc::new(move |e: EngineEvent| {
            if let Ok(t) = tx.lock() {
                let _ = t.send(Msg::Engine(Box::new(e.clone())));
            }
            inner(e)
        })
    }

    pub fn offset(&self, source: &str, offset_ms: i64) {
        let _ = self.tx.send(Msg::Offset(source.into(), offset_ms));
    }

    /// Write the last track summary; waits briefly so it lands before exit.
    pub fn flush(&self) {
        let (ack, done) = sync_channel(1);
        if self.tx.send(Msg::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_millis(500));
        }
    }
}

/// Measured minus expected position between two polls of one playing track.
fn drift_ms(prev: &PlaybackSnapshot, snap: &PlaybackSnapshot) -> Option<i64> {
    let same = prev.track.as_ref().map(|t| &t.key) == snap.track.as_ref().map(|t| &t.key);
    if !same
        || prev.status != PlaybackStatus::Playing
        || snap.status != PlaybackStatus::Playing
        || prev.generation != snap.generation
    {
        return None;
    }
    let elapsed = snap.sampled_at.checked_duration_since(prev.sampled_at)?;
    let d = snap.position_ms as i64 - (prev.position_ms as i64 + elapsed.as_millis() as i64);
    (d.abs() < SEEK_MS).then_some(d)
}

#[derive(Default)]
struct TrackStats {
    key: Option<TrackKey>,
    polls: u32,
    drift_abs_sum: i64,
    drift_max: i64,
}

fn run(mut file: std::fs::File, rx: Receiver<Msg>, provider: &str) {
    let mut write = |v: Value| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut v = v;
        v["t"] = json!(t);
        let _ = writeln!(file, "{v}");
    };
    write(
        json!({"event": "session_start", "version": env!("CARGO_PKG_VERSION"), "provider": provider}),
    );
    let mut last: Option<PlaybackSnapshot> = None;
    let mut track = TrackStats::default();
    let mut timing: HashMap<TrackKey, &'static str> = HashMap::new();
    let mut last_status = String::new();
    let summary = |t: &TrackStats, timing: &HashMap<TrackKey, &str>| {
        t.key.as_ref().map(|k| {
            json!({
                "event": "track",
                "track": k.to_string(),
                "lyrics": timing.get(k).copied().unwrap_or("not ready"),
                "drift_polls": t.polls,
                "drift_ms_avg_abs": if t.polls > 0 { t.drift_abs_sum / i64::from(t.polls) } else { 0 },
                "drift_ms_max": t.drift_max,
            })
        })
    };
    for msg in rx {
        let msg = match msg {
            Msg::Engine(e) => Ok(*e),
            other => Err(other),
        };
        match msg {
            Ok(EngineEvent::Playback(snap)) => {
                let key = snap.track.as_ref().map(|t| t.key.clone());
                if key != track.key {
                    if let Some(s) = summary(&track, &timing) {
                        write(s);
                    }
                    track = TrackStats {
                        key,
                        ..Default::default()
                    };
                }
                if let Some(d) = last.as_ref().and_then(|p| drift_ms(p, &snap)) {
                    track.polls += 1;
                    track.drift_abs_sum += d.abs();
                    if d.abs() > track.drift_max.abs() {
                        track.drift_max = d;
                    }
                }
                last = Some(snap);
            }
            Ok(EngineEvent::Prepared(SchedulerEvent::Ready { key, timeline, .. })) => {
                let t = if timeline.instrumental {
                    "instrumental"
                } else if !timeline.lyrics_available {
                    "none"
                } else if timeline.estimated_words {
                    "line-synced"
                } else {
                    "word-synced"
                };
                timing.insert(key, t);
            }
            Ok(EngineEvent::Prepared(SchedulerEvent::State { key, state, detail }))
                if matches!(
                    state,
                    PreparationState::Failed | PreparationState::Unsupported
                ) =>
            {
                write(
                    json!({"event": "lyrics_failed", "track": key.to_string(), "state": format!("{state:?}"), "detail": detail}),
                );
            }
            Ok(EngineEvent::Status(s) | EngineEvent::Notice(s)) if s != last_status => {
                write(json!({"event": "status", "message": s}));
                last_status = s;
            }
            Ok(EngineEvent::Disconnected) => write(json!({"event": "disconnected"})),
            Ok(_) | Err(Msg::Engine(_)) => {}
            Err(Msg::Offset(source, o)) => {
                write(json!({"event": "offset", "source": source, "offset_ms": o}));
            }
            Err(Msg::Flush(ack)) => {
                if let Some(s) = summary(&track, &timing) {
                    write(s);
                }
                track = TrackStats::default();
                write(json!({"event": "session_end"}));
                let _ = ack.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::Track;
    use std::time::Instant;

    fn snap(pos: u64, at: Instant, generation: u64) -> PlaybackSnapshot {
        PlaybackSnapshot {
            track: Some(Track {
                key: TrackKey::new("spotify", "a"),
                title: String::new(),
                artists: vec![],
                album: None,
                duration_ms: None,
                art: None,
                link: None,
            }),
            status: PlaybackStatus::Playing,
            position_ms: pos,
            rate: 1.0,
            sampled_at: at,
            uncertainty_ms: 0,
            source_id: "spotify:dev".into(),
            generation,
            sequence: 0,
        }
    }

    #[test]
    fn drift_ignores_seeks_and_generation_changes() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(1500);
        assert_eq!(
            drift_ms(&snap(10_000, t0, 0), &snap(11_620, t1, 0)),
            Some(120)
        );
        assert_eq!(
            drift_ms(&snap(10_000, t0, 0), &snap(11_400, t1, 0)),
            Some(-100)
        );
        assert_eq!(
            drift_ms(&snap(10_000, t0, 0), &snap(60_000, t1, 0)),
            None,
            "seek"
        );
        assert_eq!(drift_ms(&snap(10_000, t0, 0), &snap(11_500, t1, 1)), None);
    }

    #[test]
    fn writes_summaries_and_events() {
        let path = std::env::temp_dir().join(format!("sv-log-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let log = SessionLog::start(path.clone(), "spotify").unwrap();
        let sink = log.wrap(Arc::new(|_| {}));
        let t0 = Instant::now();
        sink(EngineEvent::Playback(snap(10_000, t0, 0)));
        sink(EngineEvent::Playback(snap(
            11_600,
            t0 + Duration::from_millis(1500),
            0,
        )));
        log.offset("spotify:dev", 250);
        log.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let events: Vec<&str> = lines.iter().map(|v| v["event"].as_str().unwrap()).collect();
        assert_eq!(events, ["session_start", "offset", "track", "session_end"]);
        assert_eq!(lines[2]["drift_ms_max"], 100);
        assert_eq!(lines[2]["lyrics"], "not ready");
        std::fs::remove_file(&path).unwrap();
    }
}
