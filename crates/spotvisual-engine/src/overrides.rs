//! User lyrics files that take precedence over an online provider.
//!
//! A file named after the track ("Artist - Title.lrc") or its provider ID
//! ("<id>.lrc"), as `.lrc` or `.json`, in the override directory replaces
//! whatever the inner provider would return. A `.second.lrc` with the same
//! stem adds text to those lyrics, or to the inner provider's lyrics if used alone.

use crate::provider::LyricsProvider;
use async_trait::async_trait;
use spotvisual_core::Track;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics, parse_by_extension};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncReadExt;

/// Larger files are ignored: lyrics are a few kilobytes.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub(crate) const SECOND: &str = "second.lrc";

pub struct WithOverrides {
    dir: PathBuf,
    inner: Arc<dyn LyricsProvider>,
}

/// File-name-safe: no path separators or control characters.
fn file_stem(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

impl WithOverrides {
    pub fn new(dir: PathBuf, inner: Arc<dyn LyricsProvider>) -> Self {
        Self { dir, inner }
    }

    /// The override file for `track`, if the user has one.
    pub fn find(&self, track: &Track) -> Option<PathBuf> {
        self.find_with(track, &["lrc", "json"])
    }

    fn find_with(&self, track: &Track, extensions: &[&str]) -> Option<PathBuf> {
        let named = track
            .artists
            .first()
            .into_iter()
            .map(|artist| file_stem(&format!("{artist} - {}", track.title)));
        std::iter::once(file_stem(&track.key.id))
            .chain(named)
            .filter(|s| !s.is_empty() && !s.starts_with('.'))
            .flat_map(|s| {
                extensions
                    .iter()
                    .map(move |ext| self.dir.join(format!("{s}.{ext}")))
            })
            .find(|p| p.is_file())
    }

    fn second(&self, track: &Track, primary: Option<&Path>) -> Option<PathBuf> {
        match primary {
            Some(p) => Some(p.with_extension(SECOND)),
            None => self.find_with(track, &[SECOND]),
        }
    }
}

fn read(path: &Path, duration_ms: Option<u64>) -> Result<TimedLyrics, LyricsError> {
    let meta = std::fs::metadata(path).map_err(|e| LyricsError::Parse(e.to_string()))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(LyricsError::Unsupported(
            "lyrics file larger than 1 MiB".into(),
        ));
    }
    let src = std::fs::read_to_string(path).map_err(|e| LyricsError::Parse(e.to_string()))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut lyrics = parse_by_extension(ext, &src, duration_ms)?;
    lyrics.format = format!("user-{ext}");
    Ok(lyrics)
}

pub(crate) async fn stamp(path: &Path) -> Option<String> {
    let m = tokio::fs::metadata(path).await.ok()?;
    if !m.is_file() {
        return None;
    }
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{}-{mtime}", m.len()))
}

pub(crate) async fn second_revision(base: Option<String>, second: Option<&Path>) -> Option<String> {
    if let Some(path) = second
        && let Some(second) = stamp(path).await
    {
        return Some(format!(
            "{}:second:{second}",
            base.as_deref().unwrap_or("unknown")
        ));
    }
    base
}

pub(crate) async fn add_second(lyrics: &mut TimedLyrics, path: &Path, duration_ms: Option<u64>) {
    if lyrics.lines.is_empty() {
        return;
    }
    match read_second(path, duration_ms).await {
        Ok(second) => lyrics.add_second(&second),
        Err(LyricsError::NotFound) => (),
        Err(e) => tracing::warn!(path = %path.display(), "ignoring second lyrics: {e}"),
    }
}

async fn read_second(path: &Path, duration_ms: Option<u64>) -> Result<TimedLyrics, LyricsError> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => LyricsError::NotFound,
            _ => LyricsError::Parse(e.to_string()),
        })?;
    if !meta.is_file() {
        return Err(LyricsError::NotFound);
    }
    let too_large = || LyricsError::Unsupported("second lyrics file larger than 1 MiB".into());
    if meta.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    tokio::fs::File::open(path)
        .await
        .map_err(|e| LyricsError::Parse(e.to_string()))?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| LyricsError::Parse(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large());
    }
    let text = std::str::from_utf8(&bytes).map_err(|e| LyricsError::Parse(e.to_string()))?;
    parse_by_extension("lrc", text, duration_ms)
}

#[async_trait]
impl LyricsProvider for WithOverrides {
    async fn revision(&self, track: &Track) -> Option<String> {
        let primary = self.find(track);
        let base = match &primary {
            Some(p) => stamp(p).await.map(|s| format!("user:{s}")),
            None => self.inner.revision(track).await,
        };
        let second = self.second(track, primary.as_deref());
        second_revision(base, second.as_deref()).await
    }

    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        let primary = self.find(track);
        let mut lyrics = match &primary {
            Some(p) => read(p, track.duration_ms),
            None => self.inner.lyrics(track).await,
        }?;
        if let Some(path) = self.second(track, primary.as_deref()) {
            add_second(&mut lyrics, &path, track.duration_ms).await;
        }
        Ok(lyrics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{AudioSpec, LocalLyrics, LyricsSpec, PlayerTrack};
    use crate::provider::NoLyrics;
    use spotvisual_core::TrackKey;

    fn track(title: &str) -> Track {
        Track {
            key: TrackKey::new("spotify", "abc123"),
            title: title.into(),
            artists: vec!["Test Band".into()],
            album: None,
            duration_ms: Some(20_000),
            art: None,
            link: None,
        }
    }

    #[tokio::test]
    async fn user_file_wins_and_its_edits_change_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let p = WithOverrides::new(dir.path().into(), Arc::new(NoLyrics));
        let t = track("Night/Drive");
        assert!(p.lyrics(&t).await.is_err(), "no file: inner provider");
        // '/' in the title becomes '_'.
        let file = dir.path().join("Test Band - Night_Drive.lrc");
        std::fs::write(&file, "[00:01.00]alpha beta\n").unwrap();
        std::fs::write(
            dir.path().join("Test Band - Night_Drive.second.lrc"),
            "[00:02.00]delta",
        )
        .unwrap();
        let l = p.lyrics(&t).await.unwrap();
        assert_eq!((l.lines.len(), l.format.as_str()), (1, "user-lrc"));
        assert_eq!(l.lines[0].second, "delta");
        let r1 = p.revision(&t).await.unwrap();
        std::fs::write(&file, "[00:01.00]alpha beta\n[00:03.00]gamma\n").unwrap();
        assert_ne!(p.revision(&t).await.unwrap(), r1);
        // The provider ID also works, and wins over the name.
        std::fs::write(
            dir.path().join("abc123.json"),
            "{\"version\":1,\"instrumental\":true}",
        )
        .unwrap();
        assert!(p.lyrics(&t).await.unwrap().instrumental);
    }

    #[tokio::test]
    async fn named_second_only_override_keeps_inner_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        let t = track("Night/Drive");
        let inner = LocalLyrics::new(&[PlayerTrack {
            track: t.clone(),
            audio: AudioSpec::None,
            lyrics: LyricsSpec::Embedded {
                ext: "lrc",
                content: "[00:01]original words",
            },
        }]);
        let base = inner.lyrics(&t).await.unwrap();
        let p = WithOverrides::new(dir.path().into(), Arc::new(inner));
        let base_revision = p.revision(&t).await;
        let file = dir.path().join("Test Band - Night_Drive.second.lrc");
        std::fs::write(&file, "[00:01.20]another line").unwrap();
        let lyrics = p.lyrics(&t).await.unwrap();
        assert_eq!(lyrics.lines[0].text, "original words");
        assert_eq!(lyrics.lines[0].second, "another line");
        assert_eq!(
            lyrics.fingerprint, base.fingerprint,
            "primary taps still apply"
        );
        let revision = p.revision(&t).await;
        assert_ne!(revision, base_revision);
        std::fs::write(&file, "[00:01.20]edited second line").unwrap();
        assert_ne!(p.revision(&t).await, revision);
        std::fs::remove_file(file).unwrap();
        assert_eq!(p.revision(&t).await, base_revision);
    }

    #[tokio::test]
    async fn local_file_loads_sidecar_and_ignores_invalid_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Song.lrc");
        std::fs::write(&path, "[00:04]original words").unwrap();
        let t = track("Song");
        let p = LocalLyrics::new(&[PlayerTrack {
            track: t.clone(),
            audio: AudioSpec::None,
            lyrics: LyricsSpec::File(path),
        }]);
        let base_revision = p.revision(&t).await;
        let second = dir.path().join("Song.second.lrc");
        std::fs::write(&second, "[00:04.80]translation").unwrap();
        assert_eq!(p.lyrics(&t).await.unwrap().lines[0].second, "translation");
        let second_revision = p.revision(&t).await;
        assert_ne!(second_revision, base_revision);
        std::fs::write(&second, "not timed").unwrap();
        assert_ne!(p.revision(&t).await, second_revision);
        let l = p.lyrics(&t).await.unwrap();
        assert_eq!(l.lines[0].text, "original words");
        assert!(l.lines[0].second.is_empty());
    }

    #[test]
    fn stems_cannot_escape_the_directory() {
        assert_eq!(file_stem("../etc/passwd"), ".._etc_passwd");
        let p = WithOverrides::new("/x".into(), Arc::new(NoLyrics));
        let mut t = track("t");
        t.key.id = "..".into();
        t.artists.clear();
        assert!(p.find(&t).is_none());
    }
}
