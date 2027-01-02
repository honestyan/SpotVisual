//! Offline export for the demo and user-authorized local files.

use crate::{
    Config, Layout, Mode, ViewArgs, render_cfg, runtime, song_looks, song_offsets, tapped_words,
};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use spotvisual_core::planner::{ProceduralPlanner, TimelinePlanner};
use spotvisual_engine::audio::{Analyzer, AudioFeatures, AudioTap, DemoSynth, session_ring};
use spotvisual_engine::cover::Covers;
use spotvisual_engine::demo::demo_tracks;
use spotvisual_engine::local::{AudioSpec, LocalLyrics, load_playlist};
use spotvisual_engine::provider::LyricsProvider;
use spotvisual_render::export::{Scene, frames};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tempfile::{NamedTempFile, TempPath};
use tokio_util::sync::CancellationToken;

const RATE: u32 = DemoSynth::RATE;
const DEFAULT_SIZE: (u32, u32) = (1080, 1920);
pub(crate) const DEFAULT_FPS: u32 = 30;

#[derive(Args)]
pub(crate) struct ExportArgs {
    /// A playlist JSON or music folder. Without one, export a demo song.
    #[arg(long)]
    playlist: Option<PathBuf>,
    /// 1-based song number, in playlist order.
    #[arg(long, default_value_t = 1)]
    track: usize,
    /// Even pixel dimensions, WIDTHxHEIGHT.
    #[arg(long, default_value = "1080x1920", value_parser = parse_size)]
    size: (u32, u32),
    /// New MP4 output file. An existing file is never replaced.
    #[arg(long)]
    out: PathBuf,
    /// Start position in seconds (decimals allowed).
    #[arg(long, default_value_t = 0.0)]
    from: f64,
    /// End position in seconds (default: end of the song).
    #[arg(long)]
    to: Option<f64>,
    /// Video frames per second.
    #[arg(long, default_value_t = DEFAULT_FPS, value_parser = clap::value_parser!(u32).range(1..=120))]
    fps: u32,
}

impl ExportArgs {
    pub(crate) fn home(playlist: Option<PathBuf>, out: PathBuf) -> Self {
        Self {
            playlist,
            track: 1,
            size: DEFAULT_SIZE,
            out,
            from: 0.0,
            to: None,
            fps: DEFAULT_FPS,
        }
    }
}

fn parse_size(arg: &str) -> Result<(u32, u32), String> {
    arg.split_once('x')
        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .filter(|&(w, h)| {
            (2..=8192).contains(&w) && (2..=8192).contains(&h) && w % 2 == 0 && h % 2 == 0
        })
        .ok_or_else(|| "expected even WIDTHxHEIGHT, 2..=8192 pixels per side".into())
}

pub(crate) fn cli(cfg: &Config, args: ExportArgs) -> Result<()> {
    let fps = u64::from(args.fps);
    run(cfg, &args, &CancellationToken::new(), |done, total| {
        if done == 0 || done == total || done % (5 * fps) == 0 {
            eprintln!("Exporting video: {done}/{total} frames");
        }
    })?;
    println!("Saved {}", args.out.display());
    Ok(())
}

pub(crate) fn run(
    cfg: &Config,
    args: &ExportArgs,
    cancel: &CancellationToken,
    mut progress: impl FnMut(u64, u64),
) -> Result<()> {
    match fs::symlink_metadata(&args.out) {
        Ok(_) => bail!("output already exists: {}", args.out.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("checking output {}", args.out.display())),
    }
    let tracks = match &args.playlist {
        Some(path) => load_playlist(path)?,
        None => demo_tracks(Duration::from_secs(36)),
    };
    let n = tracks.len();
    let song = args
        .track
        .checked_sub(1)
        .and_then(|i| tracks.into_iter().nth(i))
        .with_context(|| format!("--track must be in 1..={n}"))?;
    let track = &song.track;
    let end = Duration::from_millis(track.duration_ms.context("song duration is unknown")?);
    let time = |s| Duration::try_from_secs_f64(s).ok();
    let (from, to) = time(args.from)
        .zip(args.to.map_or(Some(end), time))
        .filter(|(from, to)| from < to && *to <= end)
        .with_context(|| {
            format!(
                "need 0 <= --from < --to <= {:.3} seconds",
                end.as_secs_f64()
            )
        })?;
    let span = to - from;
    let count = (span.as_nanos() * u128::from(args.fps)).div_ceil(1_000_000_000) as u64;
    progress(0, count);

    let parent = args
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let output = tempfile::Builder::new()
        .prefix(".spotvisual-")
        .suffix(".mp4")
        .tempfile_in(parent)
        .context("creating temporary video beside output")?
        .into_temp_path();
    let source = AudioInput::new(&song.audio, from, to, cancel)?;
    let mut command = ffmpeg();
    command
        .args(["-f", "rawvideo", "-pixel_format", "rgba", "-video_size"])
        .arg(format!("{}x{}", args.size.0, args.size.1))
        .arg("-framerate")
        .arg(args.fps.to_string())
        .args(["-i", "pipe:0"]);
    if let Some(source) = &source {
        source.input(&mut command, span);
        command.args([
            "-map", "0:v:0", "-map", "1:a:0", "-c:a", "aac", "-b:a", "192k",
        ]);
    } else {
        command.args(["-map", "0:v:0", "-an"]);
    }
    command
        .args([
            "-filter_threads",
            "2",
            "-c:v",
            "libx264",
            "-threads:v",
            "4",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            "-y",
        ])
        .arg(&output)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    let mut encoder = Process::spawn(&mut command)?;
    let mut video = encoder.child.stdin.take().expect("piped ffmpeg input");
    let mut analysis = source
        .as_ref()
        .map(|s| Analysis::new(s, span, args.fps, cfg.audio.fft_size))
        .transpose()?;

    let view = ViewArgs {
        mode: Some(Mode::Lyrics),
        layout: Some(Layout::Single),
        ..Default::default()
    };
    let (config, _) = render_cfg(cfg, &view, "export", None);
    let rt = runtime()?;
    let provider = LocalLyrics::new(std::slice::from_ref(&song));
    let (lyrics, cover) = rt.block_on(async {
        tokio::join!(provider.lyrics(track), async {
            Covers::default().load(track).await
        })
    });
    let lyrics = match lyrics {
        Ok(l) => Some(l),
        Err(spotvisual_core::lyrics::LyricsError::NotFound) => None,
        Err(e) => return Err(e).context("reading export lyrics"),
    };
    let key = track.key.to_string();
    let scene = Scene {
        timeline: ProceduralPlanner.plan(track, lyrics.as_ref(), &config.style)?,
        cover,
        look: song_looks()
            .and_then(|mut s| s.saved.remove(&key))
            .flatten(),
        taps: tapped_words().and_then(|mut s| s.saved.remove(&key)),
        song_offset_ms: song_offsets()
            .and_then(|mut s| s.saved.remove(&key))
            .unwrap_or_default(),
        config,
    };
    drop(rt);

    let captured = frames(
        scene,
        args.size,
        args.fps,
        count,
        |i| {
            check_cancel(cancel)?;
            let position = (from.as_nanos() + u128::from(i) * 1_000_000_000 / u128::from(args.fps))
                / 1_000_000;
            let features = match &mut analysis {
                Some(a) => a.step(i, args.fps)?,
                None => AudioFeatures::default(),
            };
            Ok((position as u64, features))
        },
        |i, pixels| {
            check_cancel(cancel)?;
            video.write_all(pixels)?;
            progress(i + 1, count);
            Ok(())
        },
    );
    drop(video);
    // If FFmpeg closed its input first, prefer its error over "Broken pipe".
    if captured
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    {
        encoder.finish("encoding MP4")?;
    }
    captured.context("rendering export frames")?;
    if let Some(a) = analysis {
        a.finish()?;
    }
    encoder.finish("encoding MP4")?;
    check_cancel(cancel)?;
    output
        .persist_noclobber(&args.out)
        .with_context(|| format!("saving {} without overwriting", args.out.display()))?;
    Ok(())
}

fn check_cancel(cancel: &CancellationToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        Err(io::Error::other("export cancelled"))
    } else {
        Ok(())
    }
}

fn command(name: &str) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn ffmpeg() -> Command {
    let mut command = command("ffmpeg");
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    command
}

/// Both FFmpeg processes are reaped on error. A file keeps error diagnostics
/// available without either PCM pipe waiting for a second pipe to be drained.
struct Process {
    child: Child,
    errors: File,
}

impl Process {
    fn spawn(command: &mut Command) -> Result<Self> {
        let errors = tempfile::tempfile()?;
        let child = command.stderr(errors.try_clone()?).spawn().map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                anyhow::anyhow!("FFmpeg not found: install ffmpeg with libx264 and put it on PATH")
            } else {
                anyhow::Error::new(e).context("starting FFmpeg")
            }
        })?;
        Ok(Self { child, errors })
    }

    fn finish(&mut self, task: &str) -> Result<()> {
        let status = self.child.wait().context("waiting for FFmpeg")?;
        if !status.success() {
            self.errors.rewind()?;
            let mut bytes = Vec::new();
            (&mut self.errors).take(4096).read_to_end(&mut bytes)?;
            bail!(
                "FFmpeg failed while {task} ({status}): {}",
                String::from_utf8_lossy(&bytes).trim()
            );
        }
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct AudioInput {
    path: PathBuf,
    seek: Duration,
    _wav: Option<TempPath>,
}

impl AudioInput {
    fn new(
        spec: &AudioSpec,
        from: Duration,
        to: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<Self>> {
        Ok(match spec {
            AudioSpec::None => None,
            AudioSpec::File(path) => {
                let path = path
                    .canonicalize()
                    .with_context(|| format!("opening audio {}", path.display()))?;
                ensure!(
                    path.is_file(),
                    "audio is not a local file: {}",
                    path.display()
                );
                Some(Self {
                    path,
                    seek: from,
                    _wav: None,
                })
            }
            AudioSpec::Synth { bpm, root_hz, seed } => {
                let synth = DemoSynth::new(to, *bpm, *root_hz, *seed);
                let mut wav = NamedTempFile::new().context("creating temporary demo audio")?;
                write_wav(wav.as_file_mut(), synth, from, to, cancel)?;
                let wav = wav.into_temp_path();
                Some(Self {
                    path: wav.to_path_buf(),
                    seek: Duration::ZERO,
                    _wav: Some(wav),
                })
            }
        })
    }

    fn input(&self, command: &mut Command, span: Duration) {
        command
            .args(["-protocol_whitelist", "file", "-ss"])
            .arg(format!("{:.6}", self.seek.as_secs_f64()))
            .arg("-t")
            .arg(format!("{:.6}", span.as_secs_f64()))
            .arg("-i")
            .arg(&self.path);
    }
}

fn write_wav(
    file: &mut File,
    synth: DemoSynth,
    from: Duration,
    to: Duration,
    cancel: &CancellationToken,
) -> Result<()> {
    let at = |t: Duration| (t.as_nanos() * u128::from(RATE) / 1_000_000_000) as u64;
    let first = at(from);
    let last = at(to).max(first + 1);
    let size = u32::try_from(4 * (last - first)).context("demo WAV too big")?;
    let mut out = BufWriter::new(file);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + size).to_le_bytes())?;
    // 16-bit PCM, stereo, 4 bytes per sample pair.
    out.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0")?;
    out.write_all(&RATE.to_le_bytes())?;
    out.write_all(&(4 * RATE).to_le_bytes())?;
    out.write_all(b"\x04\0\x10\0data")?;
    out.write_all(&size.to_le_bytes())?;
    for i in first..last {
        if (i - first) % u64::from(RATE) == 0 {
            check_cancel(cancel)?;
        }
        for s in synth.frame_at(i) {
            out.write_all(&((s * f32::from(i16::MAX)).round() as i16).to_le_bytes())?;
        }
    }
    out.flush()?;
    Ok(())
}

struct Analysis {
    decoder: Process,
    pcm: ChildStdout,
    tap: Arc<AudioTap>,
    analyzer: Analyzer,
    bytes: Vec<u8>,
    samples: Vec<f32>,
    eof: bool,
}

impl Analysis {
    fn new(input: &AudioInput, span: Duration, fps: u32, fft_size: usize) -> Result<Self> {
        let mut command = ffmpeg();
        input.input(&mut command, span);
        command
            .args(["-map", "0:a:0", "-ac", "1", "-ar"])
            .arg(RATE.to_string())
            .args(["-f", "f32le", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut decoder = Process::spawn(&mut command)?;
        let pcm = decoder.child.stdout.take().expect("piped ffmpeg output");
        let (tap, analyzer) = session_ring(fft_size, 0);
        let max = RATE.div_ceil(fps) as usize;
        Ok(Self {
            decoder,
            pcm,
            tap,
            analyzer,
            bytes: vec![0; 4 * max],
            samples: Vec::with_capacity(max),
            eof: false,
        })
    }

    fn step(&mut self, frame: u64, fps: u32) -> io::Result<AudioFeatures> {
        let at = |frame| u128::from(frame) * u128::from(RATE) / u128::from(fps);
        let len = (at(frame + 1) - at(frame)) as usize;
        let bytes = &mut self.bytes[..4 * len];
        let mut read = 0;
        while !self.eof && read < bytes.len() {
            match self.pcm.read(&mut bytes[read..]) {
                Ok(0) => {
                    self.decoder
                        .finish("decoding audio")
                        .map_err(io::Error::other)?;
                    self.eof = true;
                }
                Ok(n) => read += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        self.samples.clear();
        self.samples.extend(
            bytes[..read]
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes),
        );
        self.samples.resize(len, 0.0);
        self.tap.push(&self.samples);
        Ok(self.analyzer.update(1.0 / fps as f32))
    }

    fn finish(mut self) -> Result<()> {
        if self.eof {
            return Ok(());
        }
        io::copy(&mut self.pcm, &mut io::sink())?;
        self.decoder.finish("decoding audio")
    }
}

pub(crate) async fn choose_output(cancel: &CancellationToken) -> Result<Option<PathBuf>> {
    let (name, args): (_, &[&str]) = if cfg!(windows) {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
            Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.SaveFileDialog; \
            $d.Title = 'Export SpotVisual video'; $d.Filter = 'Video (MP4)|*.mp4'; \
            $d.FileName = 'spotvisual.mp4'; $d.OverwritePrompt = $false; \
            if ($d.ShowDialog() -eq 'OK') { $d.FileName }";
        ("powershell", &["-NoProfile", "-STA", "-Command", script])
    } else if cfg!(target_os = "macos") {
        (
            "osascript",
            &[
                "-e",
                "POSIX path of (choose file name with prompt \"Export SpotVisual video\" default name \"spotvisual.mp4\")",
            ],
        )
    } else {
        (
            "zenity",
            &[
                "--file-selection",
                "--save",
                "--title=Export SpotVisual video",
                "--filename=spotvisual.mp4",
                "--file-filter=Video (MP4) | *.mp4",
            ],
        )
    };
    let mut cmd = tokio::process::Command::from(command(name));
    cmd.args(args).kill_on_drop(true);
    let output = tokio::select! {
        _ = cancel.cancelled() => return Ok(None),
        output = cmd.output() => output.with_context(|| format!("opening the save dialog ({name})"))?,
    };
    let error = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        if (name == "zenity" && output.status.code() == Some(1) && error.trim().is_empty())
            || (name == "osascript" && error.contains("(-128)"))
        {
            return Ok(None);
        }
        bail!("save dialog failed: {}", error.trim());
    }
    let path = String::from_utf8(output.stdout).context("save dialog returned a non-UTF-8 path")?;
    let path = path.trim_end_matches(['\r', '\n']);
    if path.is_empty() {
        return Ok(None);
    }
    let mut path = PathBuf::from(path);
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        path.add_extension("mp4");
    }
    Ok(Some(path))
}
