//! Authorized PCM pipeline: a tap that forks decoded samples (from the local
//! player only) into a bounded lock-free ring, and an analyzer computing RMS,
//! peak, spectral bands and onset confidence with a Hann-windowed FFT.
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

const TAP_BATCH: usize = 256;
pub const BANDS: usize = 8;

/// Producer side shared with the audio thread.
pub struct AudioTap {
    producer: Mutex<rtrb::Producer<f32>>,
    sample_rate: AtomicU32,
    dropped: AtomicU64,
}

impl AudioTap {
    fn push(&self, batch: &[f32]) {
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
    features: AudioFeatures,
    /// Samples written by the last `update` (≤ history length).
    fresh: usize,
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
            features: AudioFeatures::default(),
            fresh: 0,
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
        self.fresh = 0;
    }

    pub fn update(&mut self, dt: f32) -> AudioFeatures {
        let n = self.history.len();
        let available = self.consumer.slots();
        // Bounded work: only the newest `n` samples matter.
        if available > n
            && let Ok(c) = self.consumer.read_chunk(available - n)
        {
            c.commit_all();
        }
        let available = self.consumer.slots();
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
        let decay = (-dt.max(0.0) * 4.0).exp();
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
        let mut flux = 0.0;
        let mut bands = [0.0f32; BANDS];
        for k in 1..half {
            let mag = self.scratch[k].norm() / half as f32;
            flux += (mag - self.prev_mag[k]).max(0.0);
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
