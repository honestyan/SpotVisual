//! PCM pipeline: a tap that puts samples (from the local player, or from what
//! this computer plays when the user turns that on) into a bounded lock-free
//! ring, and an analyzer computing RMS, peak, spectral bands, onset confidence
//! and the kick of the bass with a Hann-windowed FFT. Samples are only
//! analyzed: nothing is recorded or stored.
//!
//! Audio-thread rules: the tap never blocks (try_lock, drop on contention or
//! full ring), never allocates after construction, never touches disk/network/GL.

use rodio::{ChannelCount, Sample, SampleRate, Source};
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use spotvisual_core::compose::AudioLevels;
use std::f32::consts::PI;
use std::num::NonZero;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const TAP_BATCH: usize = 256;
pub const BANDS: usize = 8;
/// The ring holds this many samples: the longest delay and some room.
const RING: usize = 65_536;
/// Longest wait between a sound and the visuals that answer it.
pub const MAX_DELAY_MS: u32 = 1_000;
/// Kick drum and bass.
const LOW_HZ: std::ops::Range<f32> = 30.0..160.0;

/// Producer side shared with the audio thread.
pub struct AudioTap {
    producer: Mutex<rtrb::Producer<f32>>,
    sample_rate: AtomicU32,
    dropped: AtomicU64,
}

impl AudioTap {
    /// Queue mono PCM. Without an attached live source, the ring uses 44.1 kHz.
    pub fn push(&self, batch: &[f32]) {
        let Ok(mut p) = self.producer.try_lock() else {
            self.dropped
                .fetch_add(batch.len() as u64, Ordering::Relaxed);
            return;
        };
        let n = batch.len().min(p.slots());
        if let Ok(chunk) = p.write_chunk_uninit(n) {
            chunk.fill_from_iter(batch[..n].iter().copied());
        }
        if n < batch.len() {
            self.dropped
                .fetch_add((batch.len() - n) as u64, Ordering::Relaxed);
        }
    }
    pub fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The ring for a session. Visuals answer `delay_ms` after each sample.
pub fn session_ring(fft_size: usize, delay_ms: u32) -> (Arc<AudioTap>, Analyzer) {
    let (tap, mut analyzer) = audio_ring(RING, fft_size);
    analyzer.set_delay_ms(delay_ms);
    (tap, analyzer)
}

/// The usual delay of the current output: Bluetooth plays sound later than
/// the system hands it over, and does not say by how much.
pub async fn usual_delay_ms() -> u32 {
    let asked = Command::new("pactl")
        .arg("get-default-sink")
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(1), asked).await {
        Ok(Ok(out)) if out.stdout.starts_with(b"bluez") => 150,
        _ => 0,
    }
}

/// Feed what this computer plays into `tap` until dropped. Returns only when
/// the helper `parec` (PulseAudio and PipeWire) cannot be started.
pub async fn capture_system(tap: Arc<AudioTap>) -> std::io::Error {
    let rate = tap.sample_rate.load(Ordering::Relaxed);
    loop {
        let child = Command::new("parec")
            .args(["--device=@DEFAULT_MONITOR@", "--format=float32le"])
            .args(["--channels=1", "--latency-msec=20"])
            .arg(format!("--rate={rate}"))
            .arg("--client-name=SpotVisual")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return e,
        };
        if let Some(sound) = child.stdout.take() {
            feed(sound, &tap).await;
        }
        // The sound server went away or restarts.
        tracing::warn!("system sound ended; trying again");
        drop(child);
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Little-endian 32-bit float samples until the end of `sound`.
async fn feed(mut sound: impl tokio::io::AsyncRead + Unpin, tap: &AudioTap) {
    let mut bytes = [0u8; TAP_BATCH * 4];
    let mut len = 0;
    while let Ok(n @ 1..) = sound.read(&mut bytes[len..]).await {
        len += n;
        let whole = len / 4 * 4;
        let mut batch = [0.0; TAP_BATCH];
        for (s, b) in batch.iter_mut().zip(bytes[..whole].as_chunks().0) {
            *s = f32::from_le_bytes(*b);
        }
        tap.push(&batch[..whole / 4]);
        bytes.copy_within(whole..len, 0);
        len -= whole;
    }
}

/// Bounded ring: `capacity` mono samples.
pub fn audio_ring(capacity: usize, fft_size: usize) -> (Arc<AudioTap>, Analyzer) {
    let (producer, consumer) = rtrb::RingBuffer::new(capacity);
    let tap = Arc::new(AudioTap {
        producer: Mutex::new(producer),
        sample_rate: AtomicU32::new(44_100),
        dropped: AtomicU64::new(0),
    });
    (tap.clone(), Analyzer::new(consumer, tap, fft_size))
}

/// Wraps a rodio source, passing samples through unchanged while forking a mono
/// downmix into the tap.
pub struct TapSource<S> {
    inner: S,
    tap: Arc<AudioTap>,
    batch: [f32; TAP_BATCH],
    batch_len: usize,
    frame_sum: f32,
    channel: u16,
}

impl<S: Source> TapSource<S> {
    pub fn new(inner: S, tap: Arc<AudioTap>) -> Self {
        tap.sample_rate
            .store(inner.sample_rate().get(), Ordering::Relaxed);
        Self {
            inner,
            tap,
            batch: [0.0; TAP_BATCH],
            batch_len: 0,
            frame_sum: 0.0,
            channel: 0,
        }
    }
}

impl<S: Source> Iterator for TapSource<S> {
    type Item = Sample;
    fn next(&mut self) -> Option<Sample> {
        let s = self.inner.next()?;
        let channels = self.inner.channels().get();
        self.frame_sum += s;
        self.channel += 1;
        if self.channel >= channels {
            self.batch[self.batch_len] = self.frame_sum / f32::from(channels);
            self.batch_len += 1;
            self.frame_sum = 0.0;
            self.channel = 0;
            if self.batch_len == TAP_BATCH {
                self.tap.push(&self.batch);
                self.batch_len = 0;
            }
        }
        Some(s)
    }
}

impl<S: Source> Source for TapSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.batch_len = 0;
        self.frame_sum = 0.0;
        self.channel = 0;
        self.inner.try_seek(pos)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioFeatures {
    pub rms: f32,
    pub peak: f32,
    pub onset: f32,
    /// 1 at each kick of the bass, falling to 0 within a quarter second.
    pub beat: f32,
    pub bands: [f32; BANDS],
}

impl AudioFeatures {
    pub fn levels(&self) -> AudioLevels {
        AudioLevels {
            rms: self.rms.clamp(0.0, 1.0),
            onset: self.onset.clamp(0.0, 1.0),
        }
    }
}

/// Consumer side, polled once per frame on the render thread (non-blocking).
pub struct Analyzer {
    consumer: rtrb::Consumer<f32>,
    tap: Arc<AudioTap>,
    history: Vec<f32>,
    write: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    scratch: Vec<Complex<f32>>,
    prev_mag: Vec<f32>,
    flux_avg: f32,
    low_avg: f32,
    /// Samples that wait in the ring so that visuals match late speakers.
    delay: usize,
    features: AudioFeatures,
    /// Samples written by the last `update` (≤ history length).
    fresh: usize,
    /// The sound of the whole computer: it goes on when the song changes.
    pub live: bool,
}

impl Analyzer {
    fn new(consumer: rtrb::Consumer<f32>, tap: Arc<AudioTap>, fft_size: usize) -> Self {
        let n = if fft_size >= 2048 { 2048 } else { 1024 };
        let window = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / (n - 1) as f32).cos())
            .collect();
        Self {
            consumer,
            tap,
            history: vec![0.0; n],
            write: 0,
            fft: FftPlanner::new().plan_fft_forward(n),
            window,
            scratch: vec![Complex::default(); n],
            prev_mag: vec![0.0; n / 2],
            flux_avg: 0.0,
            low_avg: 0.0,
            delay: 0,
            features: AudioFeatures::default(),
            fresh: 0,
            live: false,
        }
    }

    /// Mono samples consumed by the last `update`, oldest first. Bounded by
    /// the FFT size; older samples in a burst were already dropped.
    pub fn fresh_samples(&self) -> impl Iterator<Item = f32> + '_ {
        let n = self.history.len();
        (n - self.fresh..n).map(move |i| self.history[(self.write + i) % n])
    }

    pub fn tap(&self) -> &Arc<AudioTap> {
        &self.tap
    }

    fn sample_rate(&self) -> u32 {
        self.tap.sample_rate.load(Ordering::Relaxed).max(1)
    }

    pub fn set_delay_ms(&mut self, ms: u32) {
        let ms = u64::from(ms.min(MAX_DELAY_MS));
        self.delay = (ms * u64::from(self.sample_rate()) / 1000) as usize;
    }

    pub fn delay_ms(&self) -> u32 {
        (self.delay as f32 * 1000.0 / self.sample_rate() as f32).round() as u32
    }

    /// Drop all buffered audio (pause/seek/track change).
    pub fn flush(&mut self) {
        let n = self.consumer.slots();
        if let Ok(chunk) = self.consumer.read_chunk(n) {
            chunk.commit_all();
        }
        self.history.iter_mut().for_each(|s| *s = 0.0);
        self.prev_mag.iter_mut().for_each(|s| *s = 0.0);
        self.features = AudioFeatures::default();
        self.flux_avg = 0.0;
        self.low_avg = 0.0;
        self.fresh = 0;
    }

    pub fn update(&mut self, dt: f32) -> AudioFeatures {
        let n = self.history.len();
        let available = self.consumer.slots().saturating_sub(self.delay);
        // Bounded work: only the newest `n` samples matter.
        if available > n
            && let Ok(c) = self.consumer.read_chunk(available - n)
        {
            c.commit_all();
        }
        let available = self.consumer.slots().saturating_sub(self.delay);
        self.fresh = available.min(n);
        let mut sum_sq = 0.0;
        let mut peak: f32 = 0.0;
        if let Ok(chunk) = self.consumer.read_chunk(available) {
            let (a, b) = chunk.as_slices();
            for &s in a.iter().chain(b) {
                let s = if s.is_finite() {
                    s.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                self.history[self.write] = s;
                self.write = (self.write + 1) % n;
                sum_sq += s * s;
                peak = peak.max(s.abs());
            }
            chunk.commit_all();
        }
        let dt = dt.max(0.0);
        let decay = (-dt * 4.0).exp();
        self.features.beat *= (-dt * 9.0).exp();
        if available == 0 {
            // Silence/pause: decay to calm visuals.
            self.features.rms *= decay;
            self.features.peak *= decay;
            self.features.onset *= decay;
            self.features.bands.iter_mut().for_each(|b| *b *= decay);
            return self.features;
        }
        let rms = (sum_sq / available as f32).sqrt();
        for (i, c) in self.scratch.iter_mut().enumerate() {
            *c = Complex::new(self.history[(self.write + i) % n] * self.window[i], 0.0);
        }
        self.fft.process(&mut self.scratch);
        let half = n / 2;
        let hz = self.sample_rate() as f32 / n as f32;
        let mut flux = 0.0;
        let mut low = 0.0;
        let mut bands = [0.0f32; BANDS];
        for k in 1..half {
            let mag = self.scratch[k].norm() / half as f32;
            let rise = (mag - self.prev_mag[k]).max(0.0);
            flux += rise;
            if LOW_HZ.contains(&(k as f32 * hz)) {
                low += rise;
            }
            self.prev_mag[k] = mag;
            // Log-spaced bands over bins 1..half.
            let band = (((k as f32).ln() / (half as f32).ln()) * BANDS as f32).floor() as usize;
            bands[band.min(BANDS - 1)] += mag;
        }
        let onset = if self.flux_avg > 1e-6 {
            ((flux / self.flux_avg) - 1.4).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.flux_avg = self.flux_avg * 0.9 + flux * 0.1;
        // A kick stands out from the last second of bass. Near silence has none,
        // and neither has the trace of bass in the click of a high sound.
        let kick = if low > (0.02 * flux).max(2e-3) && self.low_avg > 0.0 {
            (low / self.low_avg / 2.0 - 1.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.low_avg += (low - self.low_avg) * (1.0 - (-dt).exp());
        let f = &mut self.features;
        // Fast attack, slow release.
        let smooth = |old: f32, new: f32| {
            if new > old {
                old + (new - old) * 0.6
            } else {
                old * decay.max(0.85) + new * (1.0 - decay.max(0.85))
            }
        };
        f.rms = smooth(f.rms, (rms * 2.5).min(1.0));
        f.peak = smooth(f.peak, peak);
        f.onset = smooth(f.onset, onset);
        f.beat = f.beat.max(kick);
        for (b, v) in f.bands.iter_mut().zip(bands) {
            *b = smooth(*b, (v * 4.0).min(1.0));
        }
        self.features
    }
}

/// Original synthesized rhythmic demo audio: kick, off-beat hats, bass line and
/// a soft pad. Deterministic and sample-accurately seekable.
#[derive(Clone)]
pub struct DemoSynth {
    rate: u32,
    frame: u64,
    total_frames: u64,
    channel: u16,
    current: [f32; 2],
    bpm: f32,
    root_hz: f32,
    seed: u32,
}

impl DemoSynth {
    pub const RATE: u32 = 44_100;

    pub fn new(duration: Duration, bpm: f32, root_hz: f32, seed: u32) -> Self {
        let total_frames = (duration.as_secs_f64() * f64::from(Self::RATE)) as u64;
        Self {
            rate: Self::RATE,
            frame: 0,
            total_frames,
            channel: 0,
            current: [0.0; 2],
            bpm,
            root_hz,
            seed,
        }
    }

    fn noise(&self, f: u64) -> f32 {
        let mut x = (f as u32) ^ self.seed.wrapping_mul(0x9E37_79B9);
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Stereo sample pair for frame `f`.
    pub fn frame_at(&self, f: u64) -> [f32; 2] {
        let t = f as f32 / self.rate as f32;
        let beat = 60.0 / self.bpm;
        let tb = t % beat;
        let beat_idx = (t / beat) as u32;
        // Kick: pitch-swept sine, closed-form phase.
        let phase = 2.0 * PI * (48.0 * tb + 140.0 * (1.0 - (-28.0 * tb).exp()) / 28.0);
        let kick = phase.sin() * (-tb * 9.0).exp() * 0.55;
        // Hat on the off-beat eighth.
        let th = (t + beat / 2.0) % beat;
        let hat = self.noise(f) * (-th * 70.0).exp() * 0.12;
        // Bass: 4-beat pattern.
        const STEPS: [f32; 8] = [0.0, 0.0, 3.0, 5.0, 0.0, 7.0, 5.0, 3.0];
        let note = self.root_hz * 2f32.powf(STEPS[(beat_idx % 8) as usize] / 12.0);
        let bass = (3.0 * (2.0 * PI * note * t).sin()).tanh() * 0.13 * (1.0 - tb / beat).max(0.0);
        // Pad: slow chord.
        let pad = [1.0, 1.26, 1.5]
            .iter()
            .map(|m| (2.0 * PI * self.root_hz * 4.0 * m * t).sin())
            .sum::<f32>()
            * 0.018
            * (0.6 + 0.4 * (2.0 * PI * t / (beat * 16.0)).sin());
        let mono = kick + bass + pad;
        [
            (mono + hat * 0.6).clamp(-1.0, 1.0),
            (mono + hat).clamp(-1.0, 1.0),
        ]
    }
}

impl Iterator for DemoSynth {
    type Item = Sample;
    fn next(&mut self) -> Option<Sample> {
        if self.frame >= self.total_frames {
            return None;
        }
        if self.channel == 0 {
            self.current = self.frame_at(self.frame);
        }
        let s = self.current[self.channel as usize];
        self.channel += 1;
        if self.channel == 2 {
            self.channel = 0;
            self.frame += 1;
        }
        Some(s as Sample)
    }
}

impl Source for DemoSynth {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        NonZero::new(2).expect("nonzero")
    }
    fn sample_rate(&self) -> SampleRate {
        NonZero::new(self.rate).expect("nonzero")
    }
    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f64(
            self.total_frames as f64 / f64::from(self.rate),
        ))
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.frame = ((pos.as_secs_f64() * f64::from(self.rate)) as u64).min(self.total_frames);
        self.channel = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synth_is_deterministic_bounded_and_seekable() {
        let a = DemoSynth::new(Duration::from_secs(2), 120.0, 55.0, 1);
        let samples: Vec<f32> = a.clone().collect();
        assert_eq!(samples.len(), 2 * 2 * 44_100);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(samples.iter().any(|s| s.abs() > 0.2), "audible");
        let mut b = a.clone();
        b.try_seek(Duration::from_secs(1)).unwrap();
        assert_eq!(b.next(), Some(samples[2 * 44_100]));
    }

    #[test]
    fn tap_passes_samples_through_and_ring_is_bounded() {
        let (tap, mut an) = audio_ring(1024, 1024);
        let src = DemoSynth::new(Duration::from_millis(500), 120.0, 55.0, 1);
        let direct: Vec<f32> = src.clone().collect();
        let tapped: Vec<f32> = TapSource::new(src, tap.clone()).collect();
        assert_eq!(direct, tapped, "tap must not alter audio");
        // 22050 mono frames into a 1024 ring: the excess is dropped, not queued.
        assert!(tap.dropped_samples() >= 22_050 - 1024 - TAP_BATCH as u64);
        let f = an.update(1.0 / 60.0);
        assert!(f.rms > 0.0 && f.rms <= 1.0 && f.bands.iter().all(|b| b.is_finite()));
    }

    /// Beats in `seconds` of `sound`, as times in seconds.
    fn beats(sound: impl Fn(f32) -> f32, delay_ms: u32, seconds: u32) -> Vec<f32> {
        let (tap, mut an) = session_ring(2048, delay_ms);
        let (mut at, mut last) = (Vec::new(), 0.0);
        for frame in 0..seconds * 60 {
            let hop: Vec<f32> = (0..735)
                .map(|i| sound((frame * 735 + i) as f32 / 44_100.0))
                .collect();
            tap.push(&hop);
            let beat = an.update(1.0 / 60.0).beat;
            if beat > 0.4 && last <= 0.4 {
                at.push(frame as f32 / 60.0);
            }
            last = beat;
        }
        at
    }

    #[test]
    fn beats_follow_the_kick_and_wait_for_late_speakers() {
        let synth = DemoSynth::new(Duration::from_secs(8), 120.0, 55.0, 1);
        let song = |t: f32| synth.frame_at((t * 44_100.0).round() as u64)[0];
        let on_time = beats(song, 0, 8);
        // Two per second; the first ones teach the average.
        let late: Vec<f32> = on_time.iter().copied().filter(|t| *t > 1.9).collect();
        assert_eq!(late.len(), 12, "{on_time:?}");
        assert!(late.iter().all(|t| t % 0.5 < 0.07), "{late:?}");
        let delayed = beats(song, 200, 8);
        let shifted = delayed.iter().filter(|t| **t > 2.1);
        for (a, b) in late.iter().zip(shifted) {
            assert!((b - a - 0.2).abs() < 0.03, "{a} {b}");
        }
        // Steady bass, and hiss without bass, have no beat.
        let bass = beats(|t| 0.5 * (2.0 * PI * 80.0 * t).sin(), 0, 4);
        assert!(bass.iter().all(|t| *t < 0.5), "{bass:?}");
        let tone = |t: f32| 0.3 * (2.0 * PI * 4_000.0 * t).sin();
        let ticks = beats(|t| if t % 0.5 < 0.1 { tone(t) } else { 0.0 }, 0, 4);
        assert!(ticks.is_empty(), "{ticks:?}");
    }

    #[tokio::test]
    async fn system_sound_arrives_as_samples_whatever_the_chunks() {
        let (tap, mut an) = audio_ring(4096, 1024);
        let bytes: Vec<u8> = (0..700)
            .flat_map(|i| (i as f32 / 700.0).to_le_bytes())
            .collect();
        let (a, b) = bytes.split_at(1_027); // in the middle of a sample
        feed(a.chain(b), &tap).await;
        an.update(0.016);
        let got: Vec<f32> = an.fresh_samples().collect();
        let sent: Vec<f32> = (0..700).map(|i| i as f32 / 700.0).collect();
        assert_eq!(got, sent);
    }

    #[test]
    fn silence_decays_and_flush_clears() {
        let (tap, mut an) = audio_ring(4096, 1024);
        let src = DemoSynth::new(Duration::from_millis(50), 120.0, 55.0, 1);
        let _: Vec<_> = TapSource::new(src, tap).collect();
        let loud = an.update(1.0 / 60.0);
        assert!(loud.rms > 0.0);
        // 2205 mono frames buffered; only the newest FFT-size window is fresh.
        let fresh: Vec<f32> = an.fresh_samples().collect();
        assert_eq!(fresh.len(), 1024);
        assert!(fresh.iter().any(|s| s.abs() > 0.0));
        let mut f = loud;
        for _ in 0..120 {
            f = an.update(1.0 / 60.0);
        }
        assert_eq!(an.fresh_samples().count(), 0, "nothing new during silence");
        assert!(f.rms < loud.rms * 0.01, "silence decays");
        an.flush();
        assert_eq!(an.update(0.016), AudioFeatures::default());
    }
}
