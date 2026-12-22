//! User lyrics files that take precedence over an online provider.
//!
//! A file named after the track ("Artist - Title.lrc") or its provider ID
//! ("<id>.lrc"), as `.lrc` or `.json`, in the override directory replaces
//! whatever the inner provider would return. The user supplies these files.

use crate::provider::LyricsProvider;
use async_trait::async_trait;
use spotvisual_core::Track;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics, parse_by_extension};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Larger files are ignored: lyrics are a few kilobytes.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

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
        let mut stems = vec![file_stem(&track.key.id)];
        if let Some(artist) = track.artists.first() {
            stems.push(file_stem(&format!("{artist} - {}", track.title)));
        }
        stems
            .iter()
            .filter(|s| !s.is_empty() && !s.starts_with('.'))
            .flat_map(|s| ["lrc", "json"].map(|ext| self.dir.join(format!("{s}.{ext}"))))
            .find(|p| p.is_file())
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

#[async_trait]
impl LyricsProvider for WithOverrides {
    async fn revision(&self, track: &Track) -> Option<String> {
        match self.find(track) {
            Some(p) => {
                let m = std::fs::metadata(&p).ok()?;
                let mtime = m
                    .modified()
                    .ok()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?;
                Some(format!("user:{}:{}", m.len(), mtime.as_millis()))
            }
            None => self.inner.revision(track).await,
        }
    }

    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        match self.find(track) {
            Some(p) => read(&p, track.duration_ms),
            None => self.inner.lyrics(track).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let dir = std::env::temp_dir().join(format!("sv-overrides-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = WithOverrides::new(dir.clone(), Arc::new(NoLyrics));
        let t = track("Night/Drive");
        assert!(p.lyrics(&t).await.is_err(), "no file: inner provider");
        // Placeholder text, not real lyrics. '/' in the title becomes '_'.
        let file = dir.join("Test Band - Night_Drive.lrc");
        std::fs::write(&file, "[00:01.00]alpha beta\n").unwrap();
        let l = p.lyrics(&t).await.unwrap();
        assert_eq!((l.lines.len(), l.format.as_str()), (1, "user-lrc"));
        let r1 = p.revision(&t).await.unwrap();
        std::fs::write(&file, "[00:01.00]alpha beta\n[00:03.00]gamma\n").unwrap();
        assert_ne!(p.revision(&t).await.unwrap(), r1);
        // The provider ID also works, and wins over the name.
        std::fs::write(
            dir.join("abc123.json"),
            "{\"version\":1,\"instrumental\":true}",
        )
        .unwrap();
        assert!(p.lyrics(&t).await.unwrap().instrumental);
        std::fs::remove_dir_all(&dir).unwrap();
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
