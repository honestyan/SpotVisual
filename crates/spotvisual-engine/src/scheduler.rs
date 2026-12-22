//! Predictive preparation scheduler.
//!
//! Prepares the current track and the next `prefetch_depth` distinct upcoming
//! tracks with at most `max_concurrent_jobs` workers, current track first.
//! Jobs have explicit identity (track key) and cancellation tokens; queue
//! revisions reprioritize, cancel out-of-window work (unless nearly done) and
//! preempt lower-priority work for the current track. Completed results are
//! never discarded, they are cached and published even if the queue moved on.

use crate::cache::{TimelineCache, cache_key};
use crate::provider::LyricsProvider;
use spotvisual_core::lyrics::LyricsError;
use spotvisual_core::planner::{PlannerConfig, TimelinePlanner};
use spotvisual_core::timeline::Timeline;
use spotvisual_core::{PreparationState, Track, TrackKey};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const STAGE_FETCHING: u8 = 1;
const STAGE_PLANNING: u8 = 2;
const MEMORY_ENTRIES: usize = 32;

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub prefetch_depth: usize,
    pub max_concurrent_jobs: usize,
    pub lyrics_timeout: Duration,
    pub max_attempts: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    /// Negative-cache TTL for tracks without usable lyrics.
    pub missing_ttl: Duration,
    pub planner: PlannerConfig,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            prefetch_depth: 5,
            max_concurrent_jobs: 2,
            lyrics_timeout: Duration::from_secs(10),
            max_attempts: 4,
            base_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
            missing_ttl: Duration::from_secs(600),
            planner: PlannerConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadySource {
    Memory,
    Disk,
    Planned,
    /// Lyrics failed after retries: title/ambient timeline, not persisted.
    Fallback,
}

#[derive(Debug, Clone)]
pub enum SchedulerEvent {
    State {
        key: TrackKey,
        state: PreparationState,
        detail: Option<String>,
    },
    Ready {
        key: TrackKey,
        timeline: Arc<Timeline>,
        source: ReadySource,
        elapsed: Duration,
    },
}

pub type EventSink = Arc<dyn Fn(SchedulerEvent) + Send + Sync>;

pub struct Deps {
    pub lyrics: Arc<dyn LyricsProvider>,
    pub planner: Arc<dyn TimelinePlanner>,
    pub cache: Option<Arc<TimelineCache>>,
}

struct Shared {
    deps: Deps,
    cfg: SchedulerConfig,
    config_hash: String,
    sink: EventSink,
    memory: Mutex<MemoryLru>,
}

/// In-memory LRU: timelines by cache key plus recency order.
type MemoryLru = (HashMap<String, Arc<Timeline>>, VecDeque<String>);

impl Shared {
    fn emit_state(&self, key: &TrackKey, state: PreparationState, detail: Option<String>) {
        (self.sink)(SchedulerEvent::State {
            key: key.clone(),
            state,
            detail,
        });
    }
    fn memory_get(&self, key: &str) -> Option<Arc<Timeline>> {
        self.memory.lock().ok()?.0.get(key).cloned()
    }
    fn memory_put(&self, key: String, t: Arc<Timeline>) {
        let Ok(mut m) = self.memory.lock() else {
            return;
        };
        if m.0.insert(key.clone(), t).is_none() {
            m.1.push_back(key);
            while m.1.len() > MEMORY_ENTRIES {
                if let Some(old) = m.1.pop_front() {
                    m.0.remove(&old);
                }
            }
        }
    }
}

#[derive(Debug)]
enum WorkError {
    Cancelled,
    Retry {
        after: Option<Duration>,
        msg: String,
    },
    Fatal(String),
}

type WorkResult = Result<(Arc<Timeline>, ReadySource), WorkError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Running,
    Done,
    Failed,
}

struct Job {
    track: Track,
    priority: usize,
    status: Status,
    attempt: u32,
    not_before: Instant,
    stage: Arc<AtomicU8>,
    cancel: CancellationToken,
    cancel_requested: bool,
    started: Instant,
}

enum Cmd {
    Update {
        current: Option<Track>,
        upcoming: Vec<Track>,
    },
    /// Prepare this track again (its lyrics source changed).
    Refresh(TrackKey),
    Shutdown,
}

#[derive(Clone)]
pub struct SchedulerHandle {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl SchedulerHandle {
    /// New playback/queue observation. Cheap; call on every queue revision.
    pub fn update(&self, current: Option<Track>, upcoming: Vec<Track>) {
        let _ = self.tx.send(Cmd::Update { current, upcoming });
    }
    /// Re-prepare a track whose lyrics changed (e.g. another match picked).
    pub fn refresh(&self, key: TrackKey) {
        let _ = self.tx.send(Cmd::Refresh(key));
    }
    pub fn shutdown(&self) {
        let _ = self.tx.send(Cmd::Shutdown);
    }
}

/// Spawn the scheduler actor on the current Tokio runtime.
pub fn spawn_scheduler(cfg: SchedulerConfig, deps: Deps, sink: EventSink) -> SchedulerHandle {
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        config_hash: cfg.planner.hash(),
        deps,
        cfg,
        sink,
        memory: Mutex::new((HashMap::new(), VecDeque::new())),
    });
    tokio::spawn(run(shared, rx));
    SchedulerHandle { tx }
}

fn backoff(cfg: &SchedulerConfig, attempt: u32, retry_after: Option<Duration>) -> Duration {
    let exp = cfg
        .base_backoff
        .saturating_mul(1u32 << attempt.min(16))
        .min(cfg.max_backoff);
    // Jitter in [0.5, 1.0) of the exponential delay, from the clock's low bits.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let jittered = exp.mul_f64(0.5 + f64::from(nanos % 1000) / 2000.0);
    retry_after.map_or(jittered, |ra| ra.max(jittered))
}

async fn run(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(TrackKey, WorkResult)>();
    let mut jobs: HashMap<TrackKey, Job> = HashMap::new();
    let mut current: Option<TrackKey> = None;
    loop {
        let wake = jobs
            .values()
            .filter(|j| j.status == Status::Pending)
            .map(|j| j.not_before)
            .min()
            .filter(|t| *t > Instant::now());
        tokio::select! {
            cmd = rx.recv() => match cmd {
                None | Some(Cmd::Shutdown) => {
                    for j in jobs.values() { j.cancel.cancel(); }
                    return;
                }
                Some(Cmd::Refresh(key)) => {
                    if let Some(j) = jobs.get_mut(&key) {
                        match j.status {
                            // A cancelled run in the window is requeued, then
                            // runs again with the new lyrics revision.
                            Status::Running => {
                                j.cancel_requested = true;
                                j.cancel.cancel();
                            }
                            _ => {
                                j.status = Status::Pending;
                                j.attempt = 0;
                                j.not_before = Instant::now();
                            }
                        }
                    }
                }
                Some(Cmd::Update { current: cur, upcoming }) => {
                    let new_current = cur.as_ref().map(|t| t.key.clone());
                    let changed = new_current != current;
                    current = new_current;
                    // Window: current + next N distinct tracks (dedupe repeated IDs).
                    let mut seen = HashSet::new();
                    let window: Vec<Track> = cur.into_iter().chain(upcoming)
                        .filter(|t| seen.insert(t.key.clone()))
                        .take(shared.cfg.prefetch_depth + 1)
                        .collect();
                    let prio: HashMap<&TrackKey, usize> = window.iter().enumerate().map(|(i, t)| (&t.key, i)).collect();
                    jobs.retain(|key, job| match prio.get(key) {
                        Some(p) => { job.priority = *p; true }
                        None => match job.status {
                            Status::Running => {
                                job.priority = usize::MAX;
                                // Let nearly complete work finish: its result is reusable.
                                if job.stage.load(Ordering::Relaxed) < STAGE_PLANNING && !job.cancel_requested {
                                    job.cancel_requested = true;
                                    job.cancel.cancel();
                                }
                                true
                            }
                            Status::Pending => { shared.emit_state(key, PreparationState::Cancelled, Some("left prefetch window".into())); false }
                            Status::Done | Status::Failed => false,
                        },
                    });
                    for (i, t) in window.iter().enumerate() {
                        match jobs.get_mut(&t.key) {
                            // Re-publish a finished current track (cheap memory hit) so the
                            // renderer has it even if it evicted it.
                            Some(j) if i == 0 && changed && matches!(j.status, Status::Done | Status::Failed) => {
                                j.status = Status::Pending;
                                j.attempt = 0;
                                j.not_before = Instant::now();
                            }
                            // A failed current track retries promptly when re-selected.
                            Some(_) => {}
                            None => {
                                shared.emit_state(&t.key, PreparationState::Queued, None);
                                jobs.insert(t.key.clone(), Job {
                                    track: t.clone(),
                                    priority: i,
                                    status: Status::Pending,
                                    attempt: 0,
                                    not_before: Instant::now(),
                                    stage: Arc::new(AtomicU8::new(0)),
                                    cancel: CancellationToken::new(),
                                    cancel_requested: false,
                                    started: Instant::now(),
                                });
                            }
                        }
                    }
                }
            },
            Some((key, result)) = done_rx.recv() => {
                let in_window = jobs.get(&key).is_some_and(|j| j.priority != usize::MAX);
                let Some(job) = jobs.get_mut(&key) else { continue };
                let elapsed = job.started.elapsed();
                match result {
                    Ok((timeline, source)) => {
                        job.status = Status::Done;
                        tracing::info!(track = %key, ?source, elapsed_ms = elapsed.as_millis() as u64, "timeline ready");
                        shared.emit_state(&key, PreparationState::Ready, None);
                        (shared.sink)(SchedulerEvent::Ready { key: key.clone(), timeline, source, elapsed });
                    }
                    Err(WorkError::Cancelled) => {
                        shared.emit_state(&key, PreparationState::Cancelled, None);
                        if in_window {
                            job.status = Status::Pending; // preempted: requeue
                            job.cancel = CancellationToken::new();
                            job.cancel_requested = false;
                        } else {
                            jobs.remove(&key);
                        }
                    }
                    Err(WorkError::Retry { after, msg }) => {
                        job.attempt += 1;
                        if job.attempt >= shared.cfg.max_attempts {
                            job.status = Status::Failed;
                            shared.emit_state(&key, PreparationState::Failed, Some(msg));
                            // Still give the renderer a title/ambient timeline.
                            if let Ok(t) = shared.deps.planner.plan(&job.track, None, &shared.cfg.planner) {
                                (shared.sink)(SchedulerEvent::Ready { key: key.clone(), timeline: Arc::new(t), source: ReadySource::Fallback, elapsed });
                            }
                        } else {
                            job.status = Status::Pending;
                            job.not_before = Instant::now() + backoff(&shared.cfg, job.attempt, after);
                            shared.emit_state(&key, PreparationState::Queued, Some(format!("retry {} after error: {msg}", job.attempt)));
                        }
                    }
                    Err(WorkError::Fatal(msg)) => {
                        job.status = Status::Failed;
                        shared.emit_state(&key, PreparationState::Unsupported, Some(msg));
                    }
                }
            },
            _ = async { match wake { Some(t) => tokio::time::sleep_until(t.into()).await, None => std::future::pending().await } } => {}
        }
        dispatch(&shared, &mut jobs, &done_tx);
    }
}

fn dispatch(
    shared: &Arc<Shared>,
    jobs: &mut HashMap<TrackKey, Job>,
    done_tx: &mpsc::UnboundedSender<(TrackKey, WorkResult)>,
) {
    let now = Instant::now();
    let running = jobs
        .values()
        .filter(|j| j.status == Status::Running)
        .count();
    let max = shared.cfg.max_concurrent_jobs.max(1);
    // Current-track urgency: preempt the least important running job.
    let current_waiting = jobs
        .values()
        .any(|j| j.priority == 0 && j.status == Status::Pending && j.not_before <= now);
    if current_waiting && running >= max {
        let already = jobs
            .values()
            .any(|j| j.status == Status::Running && j.cancel_requested);
        if let Some(victim) = jobs
            .values_mut()
            .filter(|j| {
                j.status == Status::Running
                    && j.priority != 0
                    && j.stage.load(Ordering::Relaxed) < STAGE_PLANNING
            })
            .max_by_key(|j| j.priority)
            .filter(|_| !already)
        {
            victim.cancel_requested = true;
            victim.cancel.cancel();
        }
    }
    let mut slots = max.saturating_sub(running);
    while slots > 0 {
        let Some(job) = jobs
            .values_mut()
            .filter(|j| j.status == Status::Pending && j.not_before <= now)
            .min_by_key(|j| j.priority)
        else {
            break;
        };
        job.status = Status::Running;
        job.started = Instant::now();
        job.stage.store(0, Ordering::Relaxed);
        let (track, cancel, stage, tx, sh) = (
            job.track.clone(),
            job.cancel.clone(),
            job.stage.clone(),
            done_tx.clone(),
            shared.clone(),
        );
        tokio::spawn(async move {
            let key = track.key.clone();
            let r = prepare(&sh, track, cancel, stage).await;
            let _ = tx.send((key, r));
        });
        slots -= 1;
    }
}

async fn prepare(
    sh: &Arc<Shared>,
    track: Track,
    cancel: CancellationToken,
    stage: Arc<AtomicU8>,
) -> WorkResult {
    let deps = &sh.deps;
    let revision = deps
        .lyrics
        .revision(&track)
        .await
        .unwrap_or_else(|| "unknown".into());
    let key = cache_key(&track, &revision, &sh.config_hash);
    if let Some(t) = sh.memory_get(&key) {
        return Ok((t, ReadySource::Memory));
    }
    if let Some(cache) = deps.cache.clone() {
        let k = key.clone();
        match tokio::task::spawn_blocking(move || cache.get(&k)).await {
            Ok(Ok(Some(t))) if t.track_key == track.key => {
                let t = Arc::new(t);
                sh.memory_put(key, t.clone());
                return Ok((t, ReadySource::Disk));
            }
            Ok(Err(e)) => tracing::warn!("cache read failed: {e}"),
            _ => {}
        }
    }
    if cancel.is_cancelled() {
        return Err(WorkError::Cancelled);
    }
    stage.store(STAGE_FETCHING, Ordering::Relaxed);
    sh.emit_state(&track.key, PreparationState::FetchingLyrics, None);
    let fetched = tokio::select! {
        _ = cancel.cancelled() => return Err(WorkError::Cancelled),
        r = tokio::time::timeout(sh.cfg.lyrics_timeout, deps.lyrics.lyrics(&track)) => r,
    };
    let (lyrics, ttl) = match fetched {
        Err(_) => {
            return Err(WorkError::Retry {
                after: None,
                msg: "lyrics provider timed out".into(),
            });
        }
        Ok(Ok(l)) => (Some(l), None),
        Ok(Err(LyricsError::RateLimited { retry_after_ms })) => {
            return Err(WorkError::Retry {
                after: retry_after_ms.map(Duration::from_millis),
                msg: "rate limited".into(),
            });
        }
        Ok(Err(e @ LyricsError::Transient(_))) => {
            return Err(WorkError::Retry {
                after: None,
                msg: e.to_string(),
            });
        }
        Ok(Err(e)) => {
            if e != LyricsError::NotFound {
                tracing::info!(track = %track.key, "lyrics unavailable: {e}");
            }
            (None, Some(sh.cfg.missing_ttl))
        }
    };
    if cancel.is_cancelled() {
        return Err(WorkError::Cancelled);
    }
    stage.store(STAGE_PLANNING, Ordering::Relaxed);
    sh.emit_state(&track.key, PreparationState::Planning, None);
    let (planner, cfg, t2) = (deps.planner.clone(), sh.cfg.planner.clone(), track.clone());
    let timeline = tokio::task::spawn_blocking(move || planner.plan(&t2, lyrics.as_ref(), &cfg))
        .await
        .map_err(|e| WorkError::Fatal(e.to_string()))?
        .map_err(|e| WorkError::Fatal(e.to_string()))?;
    let timeline = Arc::new(timeline);
    let persist = ttl.is_some() || deps.lyrics.storage_allowed();
    if let (Some(cache), true) = (deps.cache.clone(), persist) {
        let (k, t) = (key.clone(), timeline.clone());
        match tokio::task::spawn_blocking(move || cache.put(&k, &t, ttl)).await {
            Ok(Err(e)) => tracing::warn!("cache write failed: {e}"),
            Err(e) => tracing::warn!("cache write task failed: {e}"),
            Ok(Ok(())) => {}
        }
    }
    sh.memory_put(key, timeline.clone());
    Ok((timeline, ReadySource::Planned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use spotvisual_core::lyrics::{TimedLyrics, parse_lrc};
    use spotvisual_core::planner::ProceduralPlanner;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Mock {
        delay_ms: HashMap<String, u64>,
        fail_times: Mutex<HashMap<String, u32>>,
        missing: HashSet<String>,
        calls: Mutex<Vec<String>>,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    #[async_trait]
    impl LyricsProvider for Mock {
        async fn revision(&self, _t: &Track) -> Option<String> {
            Some("r1".into())
        }
        async fn lyrics(&self, t: &Track) -> Result<TimedLyrics, LyricsError> {
            let id = t.key.id.clone();
            self.calls.lock().unwrap().push(id.clone());
            let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(n, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(
                *self.delay_ms.get(&id).unwrap_or(&30),
            ))
            .await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if let Some(left) = self
                .fail_times
                .lock()
                .unwrap()
                .get_mut(&id)
                .filter(|n| **n > 0)
            {
                *left -= 1;
                return Err(LyricsError::Transient("boom".into()));
            }
            if self.missing.contains(&id) {
                return Err(LyricsError::NotFound);
            }
            Ok(parse_lrc(
                &format!("[00:01.00]song {id} line one\n[00:03.00]and line two\n"),
                Some(20_000),
            )
            .unwrap()
            .0)
        }
        fn storage_allowed(&self) -> bool {
            true
        }
    }

    fn track(id: &str) -> Track {
        Track {
            key: TrackKey::new("t", id),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: Some(20_000),
            art: None,
            link: None,
        }
    }

    struct Harness {
        handle: SchedulerHandle,
        events: Arc<Mutex<Vec<SchedulerEvent>>>,
        mock: Arc<Mock>,
    }

    fn harness(mock: Mock, cache: Option<Arc<TimelineCache>>, cfg: SchedulerConfig) -> Harness {
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        let mock = Arc::new(mock);
        let handle = spawn_scheduler(
            cfg,
            Deps {
                lyrics: mock.clone(),
                planner: Arc::new(ProceduralPlanner),
                cache,
            },
            Arc::new(move |e| ev.lock().unwrap().push(e)),
        );
        Harness {
            handle,
            events,
            mock,
        }
    }

    impl Harness {
        fn ready(&self) -> Vec<(String, ReadySource)> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    SchedulerEvent::Ready { key, source, .. } => Some((key.id.clone(), *source)),
                    _ => None,
                })
                .collect()
        }
        async fn wait_ready(&self, id: &str) {
            for _ in 0..400 {
                if self.ready().iter().any(|(k, _)| k == id) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("{id} never ready; events: {:?}", self.ready());
        }
        fn calls(&self) -> Vec<String> {
            self.mock.calls.lock().unwrap().clone()
        }
    }

    fn ids(v: &[&str]) -> Vec<Track> {
        v.iter().map(|i| track(i)).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prepares_current_then_upcoming_in_priority_order_with_limit() {
        let h = harness(Mock::default(), None, SchedulerConfig::default());
        h.handle
            .update(Some(track("a")), ids(&["b", "c", "d", "e", "f", "g", "h"]));
        h.wait_ready("f").await;
        let calls = h.calls();
        // Two workers start A and B together (call order between them is racy).
        let mut first_two = calls[..2].to_vec();
        first_two.sort();
        assert_eq!(first_two, ["a", "b"], "current and next first");
        let at = |id: &str| calls.iter().position(|c| c == id).unwrap();
        assert!(at("c") < at("e") && at("c") < at("f") && at("d") < at("f"));
        assert!(
            !calls.contains(&"g".to_string()),
            "outside prefetch depth 5"
        );
        assert!(
            h.mock.max_in_flight.load(Ordering::SeqCst) <= 2,
            "worker limit"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn skip_to_uncached_track_cancels_stale_work() {
        let mut m = Mock::default();
        for id in ["a", "b", "c", "d", "e"] {
            m.delay_ms.insert(id.into(), 150);
        }
        let h = harness(m, None, SchedulerConfig::default());
        h.handle
            .update(Some(track("a")), ids(&["b", "c", "d", "e"]));
        tokio::time::sleep(Duration::from_millis(20)).await;
        // User skips to D: D becomes current, A/B in flight.
        h.handle.update(Some(track("d")), ids(&["e"]));
        let skipped_at = Instant::now();
        h.wait_ready("d").await;
        // Out-of-window in-flight fetches (A/B) were cancelled; C never started.
        assert!(skipped_at.elapsed() < Duration::from_millis(400));
        assert!(!h.calls().contains(&"c".to_string()));
        let cancelled = h
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    SchedulerEvent::State {
                        state: PreparationState::Cancelled,
                        ..
                    }
                )
            })
            .count();
        assert!(cancelled >= 2);
        h.wait_ready("e").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn duplicates_reorder_and_cached_replay_do_not_regenerate() {
        let cache = Arc::new(TimelineCache::in_memory(1 << 24).unwrap());
        let h = harness(
            Mock::default(),
            Some(cache.clone()),
            SchedulerConfig::default(),
        );
        h.handle
            .update(Some(track("a")), ids(&["b", "a", "b", "c"]));
        h.wait_ready("c").await;
        assert_eq!(
            h.calls().iter().filter(|c| *c == "a").count(),
            1,
            "duplicate IDs deduped"
        );
        // Reorder + replay A: served from memory, no new lyrics fetch.
        h.handle.update(Some(track("c")), ids(&["b", "a"]));
        h.handle.update(Some(track("a")), ids(&["c"]));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(h.calls().len(), 3);
        assert!(
            h.ready()
                .iter()
                .any(|(k, s)| k == "a" && *s == ReadySource::Memory)
        );
        // New scheduler (restart) reuses the persistent cache.
        let h2 = harness(Mock::default(), Some(cache), SchedulerConfig::default());
        h2.handle.update(Some(track("a")), vec![]);
        h2.wait_ready("a").await;
        assert_eq!(h2.ready()[0].1, ReadySource::Disk);
        assert!(h2.calls().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn transient_errors_back_off_then_succeed_or_fall_back() {
        let mut m = Mock::default();
        m.fail_times.lock().unwrap().insert("a".into(), 2);
        m.fail_times.lock().unwrap().insert("z".into(), 99);
        m.missing.insert("m".into());
        let cfg = SchedulerConfig {
            base_backoff: Duration::from_millis(10),
            max_attempts: 3,
            ..Default::default()
        };
        let h = harness(m, None, cfg);
        h.handle.update(Some(track("a")), ids(&["z", "m"]));
        h.wait_ready("a").await;
        h.wait_ready("z").await;
        h.wait_ready("m").await;
        let ready = h.ready();
        assert!(ready.contains(&("a".into(), ReadySource::Planned)));
        assert!(
            ready.contains(&("z".into(), ReadySource::Fallback)),
            "retry exhaustion falls back"
        );
        assert_eq!(h.calls().iter().filter(|c| *c == "z").count(), 3);
        let failed = h.events.lock().unwrap().iter().any(|e| matches!(e, SchedulerEvent::State { key, state: PreparationState::Failed, .. } if key.id == "z"));
        assert!(failed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn next_track_ready_before_current_ends() {
        // Controlled workload: 3s "song", lyrics take 80ms; next must be Ready long before.
        let h = harness(Mock::default(), None, SchedulerConfig::default());
        let start = Instant::now();
        h.handle.update(Some(track("a")), ids(&["b", "c"]));
        h.wait_ready("b").await;
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn backoff_grows_and_honors_retry_after() {
        let cfg = SchedulerConfig::default();
        assert!(backoff(&cfg, 1, None) <= Duration::from_millis(1000));
        assert!(backoff(&cfg, 10, None) <= cfg.max_backoff);
        assert!(backoff(&cfg, 1, Some(Duration::from_secs(7))) >= Duration::from_secs(7));
    }
}
