//! Local/demo player: owns the queue and the clock, plays authorized audio
//! (local files or synthesized demo PCM) through rodio, and forks PCM into the
//! visualization tap. Also hosts the local lyrics provider.

use crate::audio::{AudioTap, DemoSynth, TapSource};
use crate::overrides::{SECOND, add_second, second_revision, stamp};
use crate::provider::{LyricsProvider, PlaybackError, PlaybackProvider};
use async_trait::async_trait;
use serde::Deserialize;
use spotvisual_core::hash::fingerprint;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics, parse_by_extension};
use spotvisual_core::{PlaybackSnapshot, PlaybackStatus, QueueSnapshot, Track, TrackKey};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

const UNKNOWN_DURATION_MS: u64 = 180_000;
const QUEUE_PREVIEW: usize = 10;

#[derive(Debug, Clone)]
pub enum AudioSpec {
    None,
    Synth { bpm: f32, root_hz: f32, seed: u32 },
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub enum LyricsSpec {
    None,
    Embedded {
        ext: &'static str,
        content: &'static str,
    },
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct PlayerTrack {
    pub track: Track,
    pub audio: AudioSpec,
    pub lyrics: LyricsSpec,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    TogglePause,
    /// Pause if playing (sleep timer).
    Pause,
    Seek(u64),
    SeekBy(i64),
    Next,
    Previous,
    /// Queue reorder: move the next track to the end of the upcoming queue.
    RotateUpcoming,
    /// Queue reorder: swap the next two upcoming tracks.
    SwapNext,
    /// Use the next lyrics match for the current track (online lyrics only).
    NextLyricsMatch,
    /// Look for lyrics of this track by text; answered by
    /// `EngineEvent::LyricsFound`.
    SearchLyrics(Track, String),
    /// Use the lyrics with this LRCLIB id for the track from now on.
    UseLyrics(TrackKey, u64),
    PublishLyrics(crate::lrclib::Submission),
    Shutdown,
}

#[derive(Debug, Error)]
pub enum PlaylistError {
    #[error("cannot read playlist {0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("invalid playlist: {0}")]
    Invalid(String),
}

#[derive(Deserialize)]
struct PlaylistDoc {
    tracks: Vec<PlaylistEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaylistEntry {
    id: Option<String>,
    title: String,
    #[serde(default)]
    artists: Vec<String>,
    album: Option<String>,
    duration_ms: Option<u64>,
    audio: Option<PathBuf>,
    lyrics: Option<PathBuf>,
}

fn probe_duration(path: &Path) -> Option<u64> {
    use rodio::Source;
    let file = std::fs::File::open(path).ok()?;
    let d = rodio::Decoder::try_from(file).ok()?.total_duration()?;
    Some(d.as_millis() as u64)
}

fn scan_folder(root: &Path) -> Result<PlaylistDoc, PlaylistError> {
    let root = root
        .canonicalize()
        .map_err(|e| PlaylistError::Io(root.into(), e))?;
    let mut pending = vec![root];
    let mut tracks = Vec::new();
    while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| PlaylistError::Io(dir.clone(), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| PlaylistError::Io(dir.clone(), e))?;
            if entry.file_name().as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|e| PlaylistError::Io(entry.path(), e))?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        ["flac", "mp3", "ogg", "wav"]
                            .iter()
                            .any(|e| ext.eq_ignore_ascii_case(e))
                    })
                && let Some(track) = folder_entry(path)
            {
                tracks.push(track);
                if tracks.len() > 10_000 {
                    return Err(PlaylistError::Invalid("folder exceeds 10000 tracks".into()));
                }
            }
        }
    }
    tracks.sort_unstable_by(|(a, x), (b, y)| {
        let (x, y) = (x.audio.as_deref().unwrap(), y.audio.as_deref().unwrap());
        (x.parent(), a, x).cmp(&(y.parent(), b, y))
    });
    Ok(PlaylistDoc {
        tracks: tracks.into_iter().map(|(_, t)| t).collect(),
    })
}

fn folder_entry(path: PathBuf) -> Option<((u32, u32), PlaylistEntry)> {
    use symphonia::core::{
        io::MediaSourceStream,
        meta::{MetadataRevision, StandardTagKey as Key, Value},
        probe::Hint,
    };
    let file = std::fs::File::open(&path).ok()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut audio = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            stream,
            &Default::default(),
            &Default::default(),
        )
        .inspect_err(|e| tracing::warn!("{} skipped: {e}", path.display()))
        .ok()?;
    let params = &audio.format.default_track()?.codec_params;
    let duration_ms = params
        .time_base
        .zip(params.n_frames)
        .map(|(tb, frames)| {
            let time = tb.calc_time(frames);
            time.seconds
                .saturating_mul(1000)
                .saturating_add((time.frac * 1000.0).round() as u64)
        })
        .filter(|&ms| ms > 0);
    let mut tags = Vec::new();
    let mut collect = |revision: Option<&MetadataRevision>| {
        for tag in revision.into_iter().flat_map(|r| r.tags()) {
            let Some(key) = tag.std_key.filter(|key| {
                matches!(
                    key,
                    Key::Album | Key::Artist | Key::TrackTitle | Key::DiscNumber | Key::TrackNumber
                )
            }) else {
                continue;
            };
            let value = match &tag.value {
                Value::String(value) => value
                    .trim_matches(|c: char| c.is_whitespace() || c == '\0')
                    .to_owned(),
                Value::UnsignedInt(n) => n.to_string(),
                Value::SignedInt(n) => n.to_string(),
                _ => continue,
            };
            if !value.is_empty() {
                tags.push((key, value));
            }
        }
    };
    collect(audio.format.metadata().skip_to_latest());
    collect(audio.metadata.get().as_ref().and_then(|m| m.current()));
    let tag = |key| {
        tags.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    };
    let number = |key| {
        tag(key)
            .and_then(|s| s.split('/').next()?.trim().parse().ok())
            .unwrap_or(0)
    };
    let stem = path.file_stem()?.to_string_lossy();
    let (artist, title) = stem.split_once(" - ").unwrap_or(("", &stem));
    let artists = tag(Key::Artist).or_else(|| {
        (!artist.is_empty() && !artist.bytes().all(|b| b.is_ascii_digit())).then_some(artist)
    });
    let lyrics = ["lrc", "json"]
        .into_iter()
        .map(|ext| path.with_extension(ext))
        .find(|p| p.is_file());
    Some((
        (number(Key::DiscNumber), number(Key::TrackNumber)),
        PlaylistEntry {
            id: None,
            title: tag(Key::TrackTitle).unwrap_or(title).to_owned(),
            artists: artists.into_iter().map(str::to_owned).collect(),
            album: tag(Key::Album).map(str::to_owned),
            duration_ms,
            audio: Some(path),
            lyrics,
        },
    ))
}

/// Load a music folder or a local playlist JSON with paths relative to the file.
pub fn load_playlist(path: &Path) -> Result<Vec<PlayerTrack>, PlaylistError> {
    let doc = if path.is_dir() {
        scan_folder(path)?
    } else {
        let src = std::fs::read_to_string(path).map_err(|e| PlaylistError::Io(path.into(), e))?;
        serde_json::from_str(&src).map_err(|e| PlaylistError::Invalid(e.to_string()))?
    };
    if doc.tracks.is_empty() || doc.tracks.len() > 10_000 {
        let why = if path.is_dir() {
            "folder contains no playable FLAC, MP3, Ogg Vorbis or WAV tracks"
        } else {
            "playlist needs 1..=10000 tracks"
        };
        return Err(PlaylistError::Invalid(why.into()));
    }
    let base = path.parent().unwrap_or(Path::new("."));
    let resolve = |p: &PathBuf| {
        if p.is_absolute() {
            p.clone()
        } else {
            base.join(p)
        }
    };
    doc.tracks
        .into_iter()
        .map(|e| {
            let audio = e.audio.as_ref().map(resolve);
            let art = audio.as_deref().and_then(crate::cover::beside);
            let id = match (&e.id, &audio) {
                (Some(id), _) => id.clone(),
                (None, Some(a)) => {
                    // Local file fingerprint: canonical path + size.
                    let canon = a.canonicalize().unwrap_or_else(|_| a.clone());
                    let size = std::fs::metadata(a).map(|m| m.len()).unwrap_or(0);
                    fingerprint(&[canon.to_string_lossy().as_bytes(), &size.to_le_bytes()])
                }
                (None, None) => {
                    fingerprint(&[e.title.as_bytes(), e.artists.join("\u{1f}").as_bytes()])
                }
            };
            let duration_ms = e
                .duration_ms
                .or_else(|| audio.as_deref().and_then(probe_duration));
            Ok(PlayerTrack {
                track: Track {
                    key: TrackKey::new("local", id),
                    title: e.title,
                    artists: e.artists,
                    album: e.album,
                    duration_ms,
                    link: None,
                    art: art
                        .and_then(|p| p.canonicalize().ok())
                        .map(|p| p.to_string_lossy().into_owned()),
                },
                audio: audio.map_or(AudioSpec::None, AudioSpec::File),
                lyrics: e
                    .lyrics
                    .as_ref()
                    .map(resolve)
                    .map_or(LyricsSpec::None, LyricsSpec::File),
            })
        })
        .collect()
}

struct State {
    tracks: Vec<PlayerTrack>,
    /// Playback order (indices into `tracks`); `order[cursor]` is current.
    order: Vec<usize>,
    cursor: usize,
    playing: bool,
    anchor_pos_ms: u64,
    anchor_at: Instant,
    generation: u64,
    queue_generation: u64,
}

impl State {
    fn current(&self) -> &PlayerTrack {
        &self.tracks[self.order[self.cursor]]
    }
    fn duration(&self) -> u64 {
        self.current()
            .track
            .duration_ms
            .unwrap_or(UNKNOWN_DURATION_MS)
    }
    fn position(&self, now: Instant) -> u64 {
        let p = if self.playing {
            self.anchor_pos_ms + now.saturating_duration_since(self.anchor_at).as_millis() as u64
        } else {
            self.anchor_pos_ms
        };
        p.min(self.duration())
    }
    fn set_position(&mut self, pos: u64, now: Instant) {
        self.anchor_pos_ms = pos.min(self.duration());
        self.anchor_at = now;
    }
    fn upcoming(&self) -> Vec<Track> {
        // Repeat-all: the queue wraps around the playlist.
        (1..self.order.len().min(QUEUE_PREVIEW + 1))
            .map(|i| {
                self.tracks[self.order[(self.cursor + i) % self.order.len()]]
                    .track
                    .clone()
            })
            .collect()
    }
}

struct Shared {
    state: Mutex<State>,
    sequence: AtomicU64,
}

/// Handle to the player thread. Cloneable; implements `PlaybackProvider`.
#[derive(Clone)]
pub struct LocalPlayer {
    shared: Arc<Shared>,
    commands: Sender<PlayerCommand>,
}

struct AudioOut {
    _sink: rodio::MixerDeviceSink,
    player: rodio::Player,
}

impl LocalPlayer {
    /// Start the player thread. `audio_out=false` runs silently (clock only).
    pub fn spawn(tracks: Vec<PlayerTrack>, audio_out: bool, tap: Option<Arc<AudioTap>>) -> Self {
        assert!(!tracks.is_empty(), "player needs at least one track");
        let now = Instant::now();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                order: (0..tracks.len()).collect(),
                tracks,
                cursor: 0,
                playing: true,
                anchor_pos_ms: 0,
                anchor_at: now,
                generation: 0,
                queue_generation: 0,
            }),
            sequence: AtomicU64::new(0),
        });
        let (tx, rx) = channel();
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("spotvisual-player".into())
            .spawn(move || player_thread(thread_shared, rx, audio_out, tap))
            .expect("spawn player thread");
        Self {
            shared,
            commands: tx,
        }
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.commands.send(cmd);
    }

    pub fn commands(&self) -> Sender<PlayerCommand> {
        self.commands.clone()
    }

    pub fn tracks(&self) -> Vec<PlayerTrack> {
        self.shared
            .state
            .lock()
            .expect("player state")
            .tracks
            .clone()
    }
}

fn open_audio() -> Option<AudioOut> {
    match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(mut sink) => {
            sink.log_on_drop(false);
            let player = rodio::Player::connect_new(sink.mixer());
            Some(AudioOut {
                _sink: sink,
                player,
            })
        }
        Err(e) => {
            tracing::warn!(
                "no audio output device ({e}); continuing silently with the internal clock"
            );
            None
        }
    }
}

fn load_source(spec: &AudioSpec, duration_ms: u64) -> Option<Box<dyn rodio::Source + Send>> {
    match spec {
        AudioSpec::None => None,
        AudioSpec::Synth { bpm, root_hz, seed } => Some(Box::new(DemoSynth::new(
            Duration::from_millis(duration_ms),
            *bpm,
            *root_hz,
            *seed,
        ))),
        AudioSpec::File(path) => {
            let file = std::fs::File::open(path)
                .map_err(|e| tracing::warn!("cannot open audio {}: {e}", path.display()))
                .ok()?;
            match rodio::Decoder::try_from(file) {
                Ok(d) => Some(Box::new(d)),
                Err(e) => {
                    tracing::warn!("cannot decode audio {}: {e}", path.display());
                    None
                }
            }
        }
    }
}

/// (Re)start audio for the current track at the current position.
fn start_audio(out: &Option<AudioOut>, st: &State, tap: &Option<Arc<AudioTap>>) {
    let Some(out) = out else { return };
    out.player.clear();
    let cur = st.current();
    let Some(src) = load_source(&cur.audio, st.duration()) else {
        return;
    };
    match tap {
        Some(tap) => out.player.append(TapSource::new(src, tap.clone())),
        None => out.player.append(src),
    }
    let pos = st.position(Instant::now());
    if pos > 0 {
        let _ = out.player.try_seek(Duration::from_millis(pos));
    }
    if st.playing {
        out.player.play()
    } else {
        out.player.pause()
    }
}

fn player_thread(
    shared: Arc<Shared>,
    rx: Receiver<PlayerCommand>,
    audio_out: bool,
    tap: Option<Arc<AudioTap>>,
) {
    let out = if audio_out { open_audio() } else { None };
    {
        let st = shared.state.lock().expect("player state");
        start_audio(&out, &st, &tap);
    }
    let mut last_resync = Instant::now();
    loop {
        let cmd = rx.recv_timeout(Duration::from_millis(25));
        let now = Instant::now();
        let mut st = shared.state.lock().expect("player state");
        let mut restart = false;
        match cmd {
            Ok(PlayerCommand::Shutdown) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(o) = &out {
                    o.player.stop();
                }
                return;
            }
            Ok(PlayerCommand::Pause) if !st.playing => {}
            Ok(PlayerCommand::TogglePause | PlayerCommand::Pause) => {
                let pos = st.position(now);
                st.playing = !st.playing;
                st.set_position(pos, now);
                if let Some(o) = &out {
                    if st.playing {
                        o.player.play()
                    } else {
                        o.player.pause()
                    }
                }
            }
            Ok(PlayerCommand::Seek(ms)) => {
                st.set_position(ms, now);
                st.generation += 1;
                if let Some(o) = &out {
                    let _ = o.player.try_seek(Duration::from_millis(st.anchor_pos_ms));
                }
            }
            Ok(PlayerCommand::SeekBy(delta)) => {
                let target = (st.position(now) as i64 + delta).max(0) as u64;
                st.set_position(target, now);
                st.generation += 1;
                if let Some(o) = &out {
                    let _ = o.player.try_seek(Duration::from_millis(st.anchor_pos_ms));
                }
            }
            Ok(PlayerCommand::Next) => {
                st.cursor = (st.cursor + 1) % st.order.len();
                st.set_position(0, now);
                st.generation += 1;
                restart = true;
            }
            Ok(PlayerCommand::Previous) => {
                if st.position(now) > 3_000 {
                    st.set_position(0, now); // restart current
                } else {
                    st.cursor = (st.cursor + st.order.len() - 1) % st.order.len();
                    st.set_position(0, now);
                }
                st.generation += 1;
                restart = true;
            }
            Ok(c @ (PlayerCommand::RotateUpcoming | PlayerCommand::SwapNext))
                if st.order.len() > 2 =>
            {
                // Work on the order relative to the current track (index 0).
                let cursor = st.cursor;
                st.order.rotate_left(cursor);
                st.cursor = 0;
                if c == PlayerCommand::RotateUpcoming {
                    st.order[1..].rotate_left(1);
                } else {
                    st.order.swap(1, 2);
                }
                st.queue_generation += 1;
            }
            Ok(
                PlayerCommand::RotateUpcoming
                | PlayerCommand::SwapNext
                | PlayerCommand::NextLyricsMatch
                | PlayerCommand::SearchLyrics(..)
                | PlayerCommand::UseLyrics(..)
                | PlayerCommand::PublishLyrics(..),
            ) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Auto-advance at end of track (repeat-all).
        let ended = st.playing
            && (st.position(now) >= st.duration()
                || (st.current().track.duration_ms.is_none()
                    && out.as_ref().is_some_and(|o| o.player.empty())));
        if ended {
            st.cursor = (st.cursor + 1) % st.order.len();
            st.set_position(0, now);
            st.generation += 1;
            restart = true;
        }
        if restart {
            start_audio(&out, &st, &tap);
        } else if let Some(o) = &out {
            // Audio device clock is the truth while audio plays: resync drift.
            if st.playing
                && !o.player.empty()
                && now.duration_since(last_resync) > Duration::from_secs(2)
            {
                last_resync = now;
                let audio_pos = o.player.get_pos().as_millis() as u64;
                if audio_pos.abs_diff(st.position(now)) > 80 {
                    st.set_position(audio_pos, now);
                }
            }
        }
    }
}

#[async_trait]
impl PlaybackProvider for LocalPlayer {
    async fn current(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        let now = Instant::now();
        let st = self
            .shared
            .state
            .lock()
            .map_err(|_| PlaybackError::Disconnected)?;
        Ok(PlaybackSnapshot {
            track: Some(st.current().track.clone()),
            status: if st.playing {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            },
            position_ms: st.position(now),
            rate: 1.0,
            sampled_at: now,
            uncertainty_ms: 0,
            source_id: "local".into(),
            generation: st.generation,
            sequence: self.shared.sequence.fetch_add(1, Ordering::Relaxed) + 1,
        })
    }

    async fn queue(&self) -> Result<QueueSnapshot, PlaybackError> {
        let st = self
            .shared
            .state
            .lock()
            .map_err(|_| PlaybackError::Disconnected)?;
        Ok(QueueSnapshot {
            tracks: st.upcoming(),
            generation: st.queue_generation,
        })
    }
}

/// Lyrics for local/demo tracks: user-supplied files or embedded original fixtures.
pub struct LocalLyrics {
    specs: HashMap<TrackKey, (LyricsSpec, Option<u64>)>,
}

impl LocalLyrics {
    pub fn new(tracks: &[PlayerTrack]) -> Self {
        Self {
            specs: tracks
                .iter()
                .map(|t| (t.track.key.clone(), (t.lyrics.clone(), t.track.duration_ms)))
                .collect(),
        }
    }
}

#[async_trait]
impl LyricsProvider for LocalLyrics {
    async fn revision(&self, track: &Track) -> Option<String> {
        match &self.specs.get(&track.key)?.0 {
            LyricsSpec::None => Some("none".into()),
            LyricsSpec::Embedded { content, .. } => Some(fingerprint(&[content.as_bytes()])),
            LyricsSpec::File(p) => {
                let base = stamp(p).await?;
                second_revision(Some(base), Some(&p.with_extension(SECOND))).await
            }
        }
    }

    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        let (spec, duration) = self.specs.get(&track.key).ok_or(LyricsError::NotFound)?;
        match spec {
            LyricsSpec::None => Err(LyricsError::NotFound),
            LyricsSpec::Embedded { ext, content } => parse_by_extension(ext, content, *duration),
            LyricsSpec::File(path) => {
                // Bounded read: lyrics files are small; refuse anything huge.
                let meta = tokio::fs::metadata(path)
                    .await
                    .map_err(|_| LyricsError::NotFound)?;
                if meta.len() > 2 * 1024 * 1024 {
                    return Err(LyricsError::Unsupported(
                        "lyrics file larger than 2 MiB".into(),
                    ));
                }
                let src = tokio::fs::read_to_string(path)
                    .await
                    .map_err(|e| LyricsError::Parse(e.to_string()))?;
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                let mut lyrics = parse_by_extension(ext, &src, *duration)?;
                add_second(&mut lyrics, &path.with_extension(SECOND), *duration).await;
                Ok(lyrics)
            }
        }
    }

    fn storage_allowed(&self) -> bool {
        // User-supplied local lyrics; the user controls their storage.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::demo_tracks;

    fn snapshot(p: &LocalPlayer) -> PlaybackSnapshot {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(p.current())
            .unwrap()
    }
    fn queue(p: &LocalPlayer) -> QueueSnapshot {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(p.queue())
            .unwrap()
    }
    fn settle() {
        std::thread::sleep(Duration::from_millis(80));
    }

    #[test]
    fn pause_seek_skip_and_reorder() {
        let p = LocalPlayer::spawn(demo_tracks(Duration::from_secs(30)), false, None);
        let ids = |q: &QueueSnapshot| {
            q.tracks
                .iter()
                .map(|t| t.key.id.clone())
                .collect::<Vec<_>>()
        };
        let first = snapshot(&p);
        assert_eq!(first.status, PlaybackStatus::Playing);
        p.send(PlayerCommand::TogglePause);
        settle();
        let a = snapshot(&p);
        settle();
        let b = snapshot(&p);
        assert_eq!(a.status, PlaybackStatus::Paused);
        assert_eq!(a.position_ms, b.position_ms, "paused clock frozen");
        p.send(PlayerCommand::Seek(12_000));
        settle();
        let s = snapshot(&p);
        assert_eq!(s.position_ms, 12_000);
        assert!(s.generation > first.generation);
        p.send(PlayerCommand::SeekBy(-5_000));
        settle();
        assert_eq!(snapshot(&p).position_ms, 7_000);

        let q0 = ids(&queue(&p));
        p.send(PlayerCommand::SwapNext);
        settle();
        let q1 = ids(&queue(&p));
        assert_eq!(
            (q1[0].as_str(), q1[1].as_str()),
            (q0[1].as_str(), q0[0].as_str())
        );
        p.send(PlayerCommand::RotateUpcoming);
        settle();
        let q2 = ids(&queue(&p));
        assert_eq!(q2[0], q1[1]);
        assert_eq!(q2.last(), Some(&q1[0]));
        assert_eq!(
            snapshot(&p).track.unwrap().key,
            first.track.clone().unwrap().key,
            "current unchanged"
        );

        p.send(PlayerCommand::Next);
        settle();
        let n = snapshot(&p);
        assert_eq!(n.track.unwrap().key.id, q2[0]);
        assert_eq!(n.status, PlaybackStatus::Paused, "skip keeps pause state");
        p.send(PlayerCommand::Shutdown);
    }

    #[test]
    fn auto_advances_and_wraps() {
        let p = LocalPlayer::spawn(demo_tracks(Duration::from_millis(150)), false, None);
        let k0 = snapshot(&p).track.unwrap().key;
        std::thread::sleep(Duration::from_millis(400));
        assert_ne!(snapshot(&p).track.unwrap().key, k0);
        p.send(PlayerCommand::Shutdown);
    }

    #[test]
    fn folder_loads_playable_tracks_and_matches_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_playlist(dir.path()).is_err());
        let sub = dir.path().join("album");
        std::fs::create_dir(&sub).unwrap();
        // One second of silence, mono 8 kHz PCM.
        let mut wav = b"RIFF\xa4\x3e\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x80\x3e\0\0".to_vec();
        wav.resize(16_044, 0);
        std::fs::write(sub.join("Band - Song.WAV"), &wav).unwrap();
        let mut tagged = wav.clone();
        tagged.splice(
            36..36,
            *b"LIST\x24\0\0\0INFOINAM\x08\0\0\0Tagged\0\0IART\x08\0\0\0Artist\0\0",
        );
        let size = (tagged.len() as u32 - 8).to_le_bytes();
        tagged[4..8].copy_from_slice(&size);
        std::fs::write(sub.join("a.wav"), tagged).unwrap();
        std::fs::write(sub.join("Band - Song.lrc"), "[00:00.10]original line\n").unwrap();
        std::fs::write(sub.join("broken.mp3"), b"not audio").unwrap();
        std::fs::write(sub.join(".hidden.wav"), &wav).unwrap();
        let tracks = load_playlist(dir.path()).unwrap();
        let [item, tagged] = tracks.as_slice() else {
            panic!("expected two playable tracks")
        };
        assert_eq!(tagged.track.title, "Tagged");
        assert_eq!(tagged.track.artists, ["Artist"]);
        assert_eq!(item.track.title, "Song");
        assert_eq!(item.track.artists, ["Band"]);
        assert_eq!(item.track.duration_ms, Some(1000));
        assert!(
            matches!(&item.lyrics, LyricsSpec::File(p) if p == &sub.join("Band - Song.lrc").canonicalize().unwrap())
        );
    }

    #[test]
    fn playlist_parsing_resolves_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.lrc"), "[00:01.00]hello local\n").unwrap();
        let pl = dir.path().join("p.json");
        std::fs::write(
            &pl,
            r#"{"tracks":[{"title":"A","artists":["B"],"lyrics":"a.lrc","duration_ms":5000}]}"#,
        )
        .unwrap();
        let tracks = load_playlist(&pl).unwrap();
        assert_eq!(tracks[0].track.key.namespace, "local");
        let lyr = LocalLyrics::new(&tracks);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let l = rt.block_on(lyr.lyrics(&tracks[0].track)).unwrap();
        assert_eq!(l.lines[0].text, "hello local");
        assert!(rt.block_on(lyr.revision(&tracks[0].track)).is_some());
        std::fs::write(&pl, r#"{"tracks":[]}"#).unwrap();
        assert!(load_playlist(&pl).is_err());
        std::fs::write(&pl, r#"{"tracks":[{"title":"A","bogus":1}]}"#).unwrap();
        assert!(load_playlist(&pl).is_err());
    }
}
