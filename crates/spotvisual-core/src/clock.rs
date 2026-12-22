//! Playback clock: estimates position from provider observations using
//! monotonic time. Render position is ALWAYS derived from this, never from an
//! animation timer, so seeks/pauses are reflected exactly.

use crate::model::{PlaybackSnapshot, PlaybackStatus, Track, TrackKey};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockConfig {
    /// Errors below this are ignored (jitter).
    pub deadband_ms: f64,
    /// Errors below this are slewed smoothly instead of jumping.
    pub smooth_threshold_ms: f64,
    /// Duration over which a small error is corrected.
    pub smoothing_ms: f64,
    /// Errors at or above this are a discontinuity (generation bump, visual reset).
    pub snap_threshold_ms: f64,
    /// With no observation for this long the clock freezes and reports stale.
    pub stale_after: Duration,
}

impl Default for ClockConfig {
    fn default() -> Self {
        Self {
            deadband_ms: 15.0,
            smooth_threshold_ms: 100.0,
            smoothing_ms: 250.0,
            snap_threshold_ms: 500.0,
            stale_after: Duration::from_secs(6),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockEvent {
    /// Observation agreed with the estimate (or was out of order and ignored).
    Steady,
    /// Small drift being slewed.
    Smoothing,
    /// Moderate drift corrected immediately, no visual reset needed.
    Corrected,
    /// Track/seek/device/repeat/large drift: transient visuals must reset.
    Discontinuity,
}

#[derive(Debug, Clone)]
pub struct PlaybackClock {
    cfg: ClockConfig,
    track: Option<Track>,
    source_id: String,
    provider_generation: u64,
    last_sequence: Option<u64>,
    playing: bool,
    rate: f64,
    anchor_pos_ms: f64,
    anchor_at: Option<Instant>,
    /// Pending correction: (total error, start instant).
    slew: Option<(f64, Instant)>,
    last_observed_at: Option<Instant>,
    /// Local generation, bumps on every discontinuity.
    generation: u64,
}

impl PlaybackClock {
    pub fn new(cfg: ClockConfig) -> Self {
        Self {
            cfg,
            track: None,
            source_id: String::new(),
            provider_generation: 0,
            last_sequence: None,
            playing: false,
            rate: 1.0,
            anchor_pos_ms: 0.0,
            anchor_at: None,
            slew: None,
            last_observed_at: None,
            generation: 0,
        }
    }

    pub fn track(&self) -> Option<&Track> {
        self.track.as_ref()
    }
    pub fn track_key(&self) -> Option<&TrackKey> {
        self.track.as_ref().map(|t| &t.key)
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_stale(&self, now: Instant) -> bool {
        self.last_observed_at
            .is_none_or(|t| now.saturating_duration_since(t) > self.cfg.stale_after)
    }

    fn raw_position(&self, now: Instant) -> f64 {
        let Some(at) = self.anchor_at else {
            return self.anchor_pos_ms;
        };
        if !self.playing {
            return self.anchor_pos_ms;
        }
        // Never advance past the stale horizon: a vanished provider must not
        // make the last track play on forever.
        let horizon = self
            .last_observed_at
            .map_or(at, |t| t + self.cfg.stale_after);
        let until = now.min(horizon.max(at));
        self.anchor_pos_ms + until.saturating_duration_since(at).as_secs_f64() * 1000.0 * self.rate
    }

    fn slew_offset(&self, now: Instant) -> f64 {
        match self.slew {
            Some((err, start)) => {
                let t = now.saturating_duration_since(start).as_secs_f64() * 1000.0
                    / self.cfg.smoothing_ms;
                // Remaining part of the error still to be applied.
                -err * (1.0 - t.clamp(0.0, 1.0))
            }
            None => 0.0,
        }
    }

    /// Estimated playback position in ms, clamped to the track duration.
    pub fn position_ms(&self, now: Instant) -> Option<u64> {
        self.track.as_ref()?;
        let pos = (self.raw_position(now) + self.slew_offset(now)).max(0.0);
        let pos = match self.track.as_ref().and_then(|t| t.duration_ms) {
            Some(d) => pos.min(d as f64),
            None => pos,
        };
        Some(pos as u64)
    }

    /// Lyrics position for a display with a visual offset. Positive offset shows
    /// lyrics earlier, i.e. evaluates the timeline further ahead.
    pub fn lyric_position_ms(&self, now: Instant, offset_ms: i64) -> Option<u64> {
        self.position_ms(now)
            .map(|p| (p as i64 + offset_ms).max(0) as u64)
    }

    fn reanchor(&mut self, pos_ms: f64, at: Instant) {
        self.anchor_pos_ms = pos_ms;
        self.anchor_at = Some(at);
        self.slew = None;
    }

    /// Feed an observation. `now` is the current monotonic time.
    pub fn observe(&mut self, snap: &PlaybackSnapshot, now: Instant) -> ClockEvent {
        if self.last_sequence.is_some_and(|s| snap.sequence <= s)
            && snap.source_id == self.source_id
        {
            return ClockEvent::Steady; // stale/out-of-order
        }
        self.last_sequence = Some(snap.sequence);
        self.last_observed_at = Some(now);

        // Position at the observation, projected to now.
        let playing = snap.status == PlaybackStatus::Playing;
        let rate = f64::from(snap.rate).clamp(0.0, 4.0);
        let elapsed = now.saturating_duration_since(snap.sampled_at).as_secs_f64() * 1000.0;
        let observed_now = snap.position_ms as f64 + if playing { elapsed * rate } else { 0.0 };

        let key_changed =
            self.track.as_ref().map(|t| &t.key) != snap.track.as_ref().map(|t| &t.key);
        let discontinuous = key_changed
            || snap.source_id != self.source_id
            || snap.generation != self.provider_generation
            || self.anchor_at.is_none();

        self.track = snap.track.clone();
        self.source_id = snap.source_id.clone();
        self.provider_generation = snap.generation;

        if discontinuous {
            self.playing = playing;
            self.rate = rate;
            self.reanchor(observed_now, now);
            self.generation += 1;
            return ClockEvent::Discontinuity;
        }

        let estimate = self.raw_position(now) + self.slew_offset(now);
        let err = observed_now - estimate;
        let status_changed = playing != self.playing || (rate - self.rate).abs() > 1e-6;
        self.playing = playing;
        self.rate = rate;

        let abs = err.abs();
        if abs >= self.cfg.snap_threshold_ms {
            self.reanchor(observed_now, now);
            self.generation += 1;
            ClockEvent::Discontinuity
        } else if status_changed || abs >= self.cfg.smooth_threshold_ms {
            // Pause/resume/rate change: re-anchor at the observed position.
            self.reanchor(observed_now, now);
            ClockEvent::Corrected
        } else if abs > self.cfg.deadband_ms {
            // Anchor to truth but render the old estimate, converging over smoothing_ms.
            self.reanchor(observed_now, now);
            self.slew = Some((err, now));
            ClockEvent::Smoothing
        } else {
            ClockEvent::Steady
        }
    }

    /// Provider disappeared: freeze position and drop the track.
    pub fn disconnect(&mut self) {
        self.track = None;
        self.playing = false;
        self.anchor_at = None;
        self.slew = None;
        self.last_observed_at = None;
        self.generation += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TrackKey;

    fn track(id: &str, dur: u64) -> Track {
        Track {
            key: TrackKey::new("test", id),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: Some(dur),
            art: None,
            link: None,
        }
    }

    struct H {
        t0: Instant,
        seq: u64,
        clock: PlaybackClock,
    }
    impl H {
        fn new() -> Self {
            Self {
                t0: Instant::now(),
                seq: 0,
                clock: PlaybackClock::new(ClockConfig::default()),
            }
        }
        fn at(&self, ms: u64) -> Instant {
            self.t0 + Duration::from_millis(ms)
        }
        fn obs(
            &mut self,
            at_ms: u64,
            id: &str,
            status: PlaybackStatus,
            pos: u64,
            generation: u64,
        ) -> ClockEvent {
            self.seq += 1;
            let snap = PlaybackSnapshot {
                track: Some(track(id, 60_000)),
                status,
                position_ms: pos,
                rate: 1.0,
                sampled_at: self.at(at_ms),
                uncertainty_ms: 0,
                source_id: "dev".into(),
                generation,
                sequence: self.seq,
            };
            let now = self.at(at_ms);
            self.clock.observe(&snap, now)
        }
        fn pos(&self, at_ms: u64) -> u64 {
            self.clock.position_ms(self.at(at_ms)).unwrap()
        }
    }

    use PlaybackStatus::*;

    #[test]
    fn advances_while_playing_and_freezes_when_paused() {
        let mut h = H::new();
        assert_eq!(h.obs(0, "a", Playing, 1000, 0), ClockEvent::Discontinuity);
        assert_eq!(h.pos(500), 1500);
        assert_eq!(h.obs(1000, "a", Paused, 2000, 0), ClockEvent::Corrected);
        assert_eq!(h.pos(3000), 2000);
        assert_eq!(h.obs(3000, "a", Playing, 2000, 0), ClockEvent::Corrected);
        assert_eq!(h.pos(3250), 2250);
    }

    #[test]
    fn seeks_forward_and_back_are_discontinuities() {
        let mut h = H::new();
        h.obs(0, "a", Playing, 0, 0);
        let g = h.clock.generation();
        assert_eq!(
            h.obs(1000, "a", Playing, 30_000, 0),
            ClockEvent::Discontinuity
        );
        assert_eq!(h.pos(1000), 30_000);
        assert_eq!(
            h.obs(2000, "a", Playing, 5_000, 0),
            ClockEvent::Discontinuity
        );
        assert_eq!(h.pos(2100), 5_100);
        assert_eq!(h.clock.generation(), g + 2);
    }

    #[test]
    fn small_drift_is_smoothed_moderate_is_corrected() {
        let mut h = H::new();
        h.obs(0, "a", Playing, 0, 0);
        // 50 ms ahead: slewed, rendered position continuous at the observation.
        assert_eq!(h.obs(1000, "a", Playing, 1050, 0), ClockEvent::Smoothing);
        assert_eq!(h.pos(1000), 1000);
        assert_eq!(h.pos(1125), 1150); // half corrected
        assert_eq!(h.pos(1250), 1300); // fully corrected
        // Clock is now anchored at the corrected timeline (1050 @ 1000ms).
        assert_eq!(h.obs(2000, "a", Playing, 2055, 0), ClockEvent::Steady);
        assert_eq!(h.obs(3000, "a", Playing, 3250, 0), ClockEvent::Corrected);
        assert_eq!(h.pos(3000), 3250);
    }

    #[test]
    fn repeat_restart_and_device_change_reset() {
        let mut h = H::new();
        h.obs(0, "a", Playing, 59_000, 0);
        // Same track, provider generation bumped (repeat-one restart).
        assert_eq!(h.obs(1000, "a", Playing, 0, 1), ClockEvent::Discontinuity);
        assert_eq!(h.pos(1000), 0);
        h.seq += 1;
        let snap = PlaybackSnapshot {
            track: Some(track("a", 60_000)),
            status: Playing,
            position_ms: 10,
            rate: 1.0,
            sampled_at: h.at(1100),
            uncertainty_ms: 0,
            source_id: "other-device".into(),
            generation: 1,
            sequence: 1,
        };
        assert_eq!(
            h.clock.observe(&snap, h.at(1100)),
            ClockEvent::Discontinuity
        );
    }

    #[test]
    fn stale_and_out_of_order_observations() {
        let mut h = H::new();
        h.obs(0, "a", Playing, 0, 0);
        h.seq = 0; // replay an already-seen sequence number
        assert_eq!(h.obs(100, "a", Playing, 40_000, 0), ClockEvent::Steady);
        assert_eq!(h.pos(100), 100);
        // No observations: stops advancing at the stale horizon (6s).
        assert!(h.clock.is_stale(h.at(7000)));
        assert_eq!(h.pos(20_000), 6000);
        h.clock.disconnect();
        assert_eq!(h.clock.position_ms(h.at(20_000)), None);
    }

    #[test]
    fn clamps_to_duration_and_offset_sign() {
        let mut h = H::new();
        h.obs(0, "a", Playing, 59_900, 0);
        assert_eq!(h.pos(1000), 60_000);
        let mut h = H::new();
        h.obs(0, "a", Playing, 1000, 0);
        // Positive offset = lyrics earlier = evaluate further ahead.
        assert_eq!(h.clock.lyric_position_ms(h.at(0), 200), Some(1200));
        assert_eq!(h.clock.lyric_position_ms(h.at(0), -2000), Some(0));
    }

    #[test]
    fn remote_sample_time_is_projected() {
        let mut h = H::new();
        // Observation sampled 300ms before it was processed.
        h.seq += 1;
        let snap = PlaybackSnapshot {
            track: Some(track("a", 60_000)),
            status: Playing,
            position_ms: 5000,
            rate: 1.0,
            sampled_at: h.at(0),
            uncertainty_ms: 40,
            source_id: "dev".into(),
            generation: 0,
            sequence: h.seq,
        };
        h.clock.observe(&snap, h.at(300));
        assert_eq!(h.pos(300), 5300);
    }
}
