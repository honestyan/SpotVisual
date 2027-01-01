//! LRCLIB (https://lrclib.net) synced-lyrics lookup by track metadata.
//! Only wired in when the user marks synchronized visuals as authorized:
//! lyrics are third-party copyrighted text, fetched on demand and never stored.

use crate::provider::LyricsProvider;
use async_trait::async_trait;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use spotvisual_core::lyrics::{
    LyricsError, TimedLine, TimedLyrics, TimingAccuracy, is_spaceless, parse_lrc,
};
use spotvisual_core::{Track, TrackKey};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://lrclib.net";
/// Most answers to one text search.
pub const MAX_HITS: usize = 8;

/// Synced lyrics found by text, for the user to pick.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricsHit {
    pub id: u64,
    pub title: String,
    pub artist: String,
    /// Length of the song they were made for.
    pub secs: Option<f64>,
    /// Every word has its own time.
    pub words: bool,
}

pub struct Lrclib {
    http: reqwest::Client,
    base: String,
    /// User-picked upload per track: file and track key -> LRCLIB id.
    choices: Option<(PathBuf, Mutex<HashMap<String, u64>>)>,
    /// Upload last used per track, the starting point for `next_match`.
    used: Mutex<HashMap<TrackKey, u64>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: u64,
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    instrumental: bool,
    synced_lyrics: Option<String>,
    duration: Option<f64>,
    /// YAML document with per-word timing, when LRCLIB has word sync.
    lyricsfile: Option<String>,
}

#[derive(Deserialize)]
struct WordDoc {
    #[serde(default)]
    lines: Vec<WordLine>,
}

#[derive(Deserialize)]
struct WordLine {
    #[serde(default)]
    text: String,
    start_ms: u64,
    end_ms: Option<u64>,
    #[serde(default)]
    words: Vec<Word>,
}

#[derive(Deserialize)]
struct Word {
    text: String,
    start_ms: u64,
}

fn stamp(ms: u64) -> String {
    format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

/// Turn LRCLIB's word-timed `lyricsfile` into enhanced LRC so `parse_lrc`
/// applies the same validation, bounds and line-end rules. Fragments of one
/// word (no whitespace between them) keep the first fragment's time, except
/// in scripts without spaces, where every fragment is timed.
fn word_lrc(yaml: &str) -> Option<String> {
    let doc: WordDoc = serde_yaml_ng::from_str(yaml).ok()?;
    if !doc.lines.iter().any(|l| !l.words.is_empty()) {
        return None;
    }
    let clean = |t: &str| t.replace(['<', '>', '[', ']'], "");
    let mut out = String::new();
    for l in &doc.lines {
        out.push_str(&format!("[{}]", stamp(l.start_ms)));
        if l.words.is_empty() {
            out.push_str(&clean(&l.text));
        }
        let mut joined = true;
        for w in &l.words {
            if joined || w.text.starts_with(is_spaceless) {
                out.push_str(&format!("<{}>", stamp(w.start_ms)));
            }
            out.push_str(&clean(&w.text));
            joined = w.text.ends_with(char::is_whitespace);
        }
        out.push('\n');
        // Blank marker ends the line when the singer stops, not at the next line.
        if let Some(end) = l.end_ms {
            out.push_str(&format!("[{}]\n", stamp(end)));
        }
    }
    Some(out)
}

/// Submission assembled before preview. Only primary lyrics are shared.
#[derive(Debug, Clone, PartialEq)]
pub struct Submission {
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    lines: Vec<TimedLine>,
}

impl Submission {
    pub fn new(track: &Track, mut lines: Vec<TimedLine>) -> Result<Self, String> {
        let artist = track.artist_line();
        let (album, duration_ms) = (
            track.album.as_deref().unwrap_or(""),
            track.duration_ms.unwrap_or(0),
        );
        if track.title.trim().is_empty()
            || artist.trim().is_empty()
            || album.trim().is_empty()
            || !(1_000..=3_600_000).contains(&duration_ms)
        {
            return Err(
                "Publishing requires a title, artist, album and duration from 1 to 3600 seconds."
                    .into(),
            );
        }
        if lines.is_empty()
            || lines.iter().any(|l| {
                l.text.trim().is_empty() || l.end_ms > duration_ms || l.start_ms >= l.end_ms
            })
        {
            return Err(
                "No valid synced lyrics to publish. Check the taps against the track duration."
                    .into(),
            );
        }
        for line in &mut lines {
            line.second.clear();
        }
        Ok(Self {
            title: track.title.clone(),
            artist,
            album: album.into(),
            duration_ms,
            lines,
        })
    }

    pub fn label(&self) -> String {
        format!(
            "{} — {}\n{} · {:.3} s",
            self.title,
            self.artist,
            self.album,
            self.duration_ms as f64 / 1000.0
        )
    }

    pub fn lines(&self) -> &[TimedLine] {
        &self.lines
    }

    fn body(&self) -> Result<serde_json::Value, String> {
        use serde_json::json;
        let lines: Vec<_> = self
            .lines
            .iter()
            .map(|line| {
                let mut l =
                    json!({"text": line.text, "start_ms": line.start_ms, "end_ms": line.end_ms});
                if !line.words.is_empty()
                    && line
                        .words
                        .iter()
                        .all(|w| w.accuracy == TimingAccuracy::Exact)
                {
                    let mut words = Vec::with_capacity(line.words.len());
                    for (i, word) in line.words.iter().enumerate() {
                        let space = line.words.get(i + 1).is_some_and(|next| !next.glued);
                        let text = if space {
                            format!("{} ", word.text)
                        } else {
                            word.text.clone()
                        };
                        words.push(
                            json!({"text": text, "start_ms": word.start_ms, "end_ms": word.end_ms}),
                        );
                    }
                    l["words"] = json!(words);
                }
                l
            })
            .collect();
        let lyricsfile = serde_yaml_ng::to_string(&json!({
            "version": "1.0", "metadata": {"title": self.title, "artist": self.artist,
                "album": self.album, "duration_ms": self.duration_ms}, "lines": lines,
        }))
        .map_err(|e| e.to_string())?;
        Ok(
            json!({"trackName": self.title, "artistName": self.artist, "albumName": self.album,
            "duration": self.duration_ms as f64 / 1000.0, "lyricsfile": lyricsfile}),
        )
    }
}

#[derive(Deserialize)]
struct Challenge {
    prefix: String,
    target: String,
}

impl Challenge {
    fn token(
        self,
        deadline: std::time::Instant,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        let mut target = [0; 32];
        if self.target.len() != 64 || !self.target.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return Err("LRCLIB returned an invalid challenge target.".into());
        }
        for (i, byte) in target.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&self.target[2 * i..2 * i + 2], 16)
                .map_err(|e| e.to_string())?;
        }
        let prefix = Sha256::new_with_prefix(self.prefix.as_bytes());
        // ponytail: one worker per confirmed submission; parallelize only if LRCLIB raises the difficulty.
        for nonce in 0u64.. {
            if nonce % 1024 == 0 && (cancel.is_cancelled() || std::time::Instant::now() >= deadline)
            {
                return Err("LRCLIB publish challenge expired or was cancelled.".into());
            }
            let mut hash = prefix.clone();
            let mut digits = [0; 20];
            let mut i = digits.len();
            let mut n = nonce;
            loop {
                i -= 1;
                digits[i] = b'0' + (n % 10) as u8;
                n /= 10;
                if n == 0 {
                    break;
                }
            }
            hash.update(&digits[i..]);
            if hash.finalize()[..] <= target[..] {
                return Ok(format!("{}:{nonce}", self.prefix));
            }
        }
        Err("LRCLIB publish challenge expired.".into())
    }
}

impl Lrclib {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(concat!(
                    "SpotVisual/",
                    env!("CARGO_PKG_VERSION"),
                    " (",
                    env!("CARGO_PKG_REPOSITORY"),
                    ")"
                ))
                .build()
                .expect("http client"),
            base: base.into(),
            choices: None,
            used: Mutex::new(HashMap::new()),
        }
    }

    pub async fn publish(
        &self,
        submission: Submission,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), String> {
        let body = submission.body()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(280);
        let request = async {
            let challenge = self
                .http
                .post(format!("{}/api/request-challenge", self.base))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| e.to_string())?
                .json::<Challenge>()
                .await
                .map_err(|e| e.to_string())?;
            let worker_cancel = cancel.clone();
            let token =
                tokio::task::spawn_blocking(move || challenge.token(deadline, worker_cancel))
                    .await
                    .map_err(|e| e.to_string())??;
            let response = self
                .http
                .post(format!("{}/api/publish", self.base))
                .header("X-Publish-Token", token)
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if response.status() != reqwest::StatusCode::CREATED {
                return Err(format!(
                    "LRCLIB rejected the upload (HTTP {}).",
                    response.status().as_u16()
                ));
            }
            Ok(())
        };
        cancel
            .run_until_cancelled(request)
            .await
            .unwrap_or_else(|| Err("LRCLIB upload cancelled.".into()))
    }

    async fn fetch<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Option<T>, LyricsError> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .send()
            .await
            .map_err(|e| LyricsError::Transient(e.to_string()))?;
        match resp.status().as_u16() {
            200 => resp
                .json()
                .await
                .map(Some)
                .map_err(|e| LyricsError::Parse(e.to_string())),
            404 => Ok(None),
            429 => Err(LyricsError::RateLimited {
                retry_after_ms: None,
            }),
            s => Err(LyricsError::Transient(format!("lrclib status {s}"))),
        }
    }
}

/// Letters and digits in lower case, words separated by one space, without
/// "(feat. ...)" and the like.
fn plain(name: &str) -> String {
    let words: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<_> = words.split_whitespace().collect();
    let guest = |w: &&str| ["feat", "ft", "featuring"].contains(w);
    let end = words.iter().skip(1).position(guest);
    words[..end.map_or(words.len(), |i| i + 1)].join(" ")
}

/// The upload names the song of this track; "Song - Artist" counts too.
fn same_song(r: &Record, track: &Track) -> bool {
    let (song, artist) = (plain(&r.track_name), plain(&r.artist_name));
    let within = |name: &str, all: &str| {
        !name.is_empty() && all.replace(' ', "").contains(&name.replace(' ', ""))
    };
    let title = plain(&track.title);
    let artists: Vec<_> = track.artists.iter().map(|a| plain(a)).collect();
    if song.is_empty() {
        return false;
    }
    (song == title
        && artists
            .iter()
            .any(|a| within(&artist, a) || within(a, &artist)))
        || (artists.contains(&song) && within(&artist, &title))
}

/// How much longer (+) or shorter (-) than the upload the track is, in seconds.
fn extra_secs(r: &Record, track: &Track) -> f64 {
    match (track.duration_ms, r.duration) {
        (Some(ms), Some(d)) => ms as f64 / 1000.0 - d,
        _ => 0.0,
    }
}

fn into_lyrics(r: Record, duration_ms: Option<u64>) -> Result<TimedLyrics, LyricsError> {
    // A longer video must not stretch the last line to its end.
    let song = r.duration.map(|d| (d * 1000.0) as u64 + 3_000);
    let duration_ms = duration_ms.map(|v| v.min(song.unwrap_or(v)));
    if r.instrumental {
        return Ok(TimedLyrics::instrumental(format!("lrclib-{}", r.id)));
    }
    if let Some(src) = r.lyricsfile.as_deref().and_then(word_lrc)
        && let Ok((mut lyrics, _)) = parse_lrc(&src, duration_ms)
    {
        lyrics.format = "lrclib-words".into();
        return Ok(lyrics);
    }
    let src = r.synced_lyrics.ok_or(LyricsError::NotFound)?;
    let (mut lyrics, _) = parse_lrc(&src, duration_ms)?;
    lyrics.format = "lrclib".into();
    Ok(lyrics)
}

fn has_words(r: &Record) -> bool {
    r.lyricsfile
        .as_deref()
        .is_some_and(|y| word_lrc(y).is_some())
}

impl Lrclib {
    /// Remember the user's match choices (L key) in this JSON file.
    pub fn with_choices(mut self, path: PathBuf) -> Self {
        let saved = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        self.choices = Some((path, Mutex::new(saved)));
        self
    }

    fn choice(&self, track: &Track) -> Option<u64> {
        let (_, map) = self.choices.as_ref()?;
        map.lock().ok()?.get(&track.key.to_string()).copied()
    }

    fn set_choice(&self, key: &TrackKey, id: Option<u64>) {
        let Some((path, map)) = self.choices.as_ref() else {
            return;
        };
        let Ok(mut map) = map.lock() else { return };
        match id {
            Some(id) => map.insert(key.to_string(), id),
            None => map.remove(&key.to_string()),
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, serde_json::to_vec_pretty(&*map)?)
        };
        if let Err(e) = write() {
            tracing::warn!("could not save the lyrics match choice: {e}");
        }
    }

    /// Synced uploads whose length fits the track, word-synced first. When
    /// there are none, uploads of the same song under slightly other names;
    /// for a video (no album) also of another length, closest first, because
    /// videos have intros and credits.
    async fn search(&self, track: &Track) -> Result<Vec<Record>, LyricsError> {
        let artist = track.artists.first().ok_or(LyricsError::NotFound)?;
        let q = [
            ("track_name", track.title.clone()),
            ("artist_name", artist.clone()),
        ];
        let hits: Vec<Record> = self.fetch("/api/search", &q).await?.unwrap_or_default();
        let fits = |r: &Record| extra_secs(r, track).abs() <= 3.0;
        let synced = hits.into_iter().filter(|r| r.synced_lyrics.is_some());
        let (mut hits, others): (Vec<Record>, Vec<Record>) = synced.partition(fits);
        if hits.is_empty() {
            let q = [("q", format!("{} {}", plain(artist), plain(&track.title)))];
            let more: Vec<Record> = self.fetch("/api/search", &q).await?.unwrap_or_default();
            hits = others;
            for r in more {
                if r.synced_lyrics.is_some() && !hits.iter().any(|h| h.id == r.id) {
                    hits.push(r);
                }
            }
            let video = track.album.is_none();
            hits.retain(|r| {
                let long = video && (-20.0..=180.0).contains(&extra_secs(r, track));
                (fits(r) || long) && same_song(r, track)
            });
        }
        // Stable: keeps LRCLIB's order among equals.
        hits.sort_by_cached_key(|r| {
            let far = (extra_secs(r, track).abs() / 5.0) as u64;
            (far, !has_words(r))
        });
        Ok(hits)
    }

    /// Synced lyrics for `text` as the user typed it, whatever song it names;
    /// those of the length of `track` first.
    pub async fn find(&self, text: &str, track: &Track) -> Result<Vec<LyricsHit>, LyricsError> {
        let q = [("q", text.to_string())];
        let mut hits: Vec<Record> = self.fetch("/api/search", &q).await?.unwrap_or_default();
        hits.retain(|r| r.synced_lyrics.is_some());
        hits.sort_by_cached_key(|r| ((extra_secs(r, track).abs() / 5.0) as u64, !has_words(r)));
        let hit = |r: Record| LyricsHit {
            id: r.id,
            words: has_words(&r),
            title: r.track_name,
            artist: r.artist_name,
            secs: r.duration,
        };
        Ok(hits.into_iter().take(MAX_HITS).map(hit).collect())
    }

    /// Use this upload for the track from now on. The caller re-prepares it.
    pub fn choose(&self, key: &TrackKey, id: u64) {
        self.set_choice(key, Some(id));
    }

    /// The user picked lyrics for this track.
    pub fn has_choice(&self, track: &Track) -> bool {
        self.choice(track).is_some()
    }

    fn finish(&self, track: &Track, r: Record) -> Result<TimedLyrics, LyricsError> {
        if let Ok(mut used) = self.used.lock() {
            used.insert(track.key.clone(), r.id);
        }
        into_lyrics(r, track.duration_ms)
    }

    /// Switch the track to the next fitting upload and remember the choice.
    /// Returns (position, count) of the new match. The caller re-prepares
    /// the track; `revision` changes, so the old timeline is not reused.
    pub async fn next_match(&self, track: &Track) -> Result<(usize, usize), LyricsError> {
        let hits = self.search(track).await?;
        if hits.is_empty() {
            return Err(LyricsError::NotFound);
        }
        let current = self
            .used
            .lock()
            .ok()
            .and_then(|u| u.get(&track.key).copied());
        let i = current
            .and_then(|id| hits.iter().position(|r| r.id == id))
            .map_or(0, |p| (p + 1) % hits.len());
        self.set_choice(&track.key, Some(hits[i].id));
        Ok((i + 1, hits.len()))
    }
}

#[async_trait]
impl LyricsProvider for Lrclib {
    async fn revision(&self, track: &Track) -> Option<String> {
        Some(match self.choice(track) {
            Some(id) => format!("lrclib:{id}"),
            None => "lrclib:auto".into(),
        })
    }

    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        // The user's pick (L key) wins while LRCLIB still has it.
        if let Some(id) = self.choice(track) {
            match self.fetch::<Record>(&format!("/api/get/{id}"), &[]).await? {
                Some(r) => return self.finish(track, r),
                None => self.set_choice(&track.key, None),
            }
        }
        let artist = track.artists.first().ok_or(LyricsError::NotFound)?;
        // Exact signature match first (LRCLIB matches duration within ±2 s).
        // Without word timing, keep it as the fallback and look for a
        // duplicate upload that has word timing.
        let mut exact_hit = None;
        if let (Some(album), Some(ms)) = (&track.album, track.duration_ms) {
            let exact = [
                ("track_name", track.title.clone()),
                ("artist_name", artist.clone()),
                ("album_name", album.clone()),
                ("duration", (ms / 1000).to_string()),
            ];
            if let Some(r) = self.fetch::<Record>("/api/get", &exact).await?
                && (r.instrumental || r.synced_lyrics.is_some())
            {
                if r.instrumental || has_words(&r) {
                    return self.finish(track, r);
                }
                exact_hit = Some(r);
            }
        }
        // Album names differ between catalogs (deluxe, remaster...): search by
        // title/artist and keep a synced record whose length fits the track.
        let hits = match self.search(track).await {
            Ok(h) => h,
            Err(e) => match exact_hit {
                Some(r) => return self.finish(track, r),
                None => return Err(e),
            },
        };
        let mut hits = hits.into_iter();
        let r = match hits.next() {
            Some(r) if has_words(&r) => r,
            first => exact_hit.or(first).ok_or(LyricsError::NotFound)?,
        };
        self.finish(track, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn track() -> Track {
        Track {
            key: TrackKey::new("spotify", "x"),
            title: "Night Drive".into(),
            artists: vec!["Test Band".into(), "Guest".into()],
            album: Some("Roads (Deluxe)".into()),
            duration_ms: Some(30_400),
            art: None,
            link: None,
        }
    }

    // Original placeholder text, not real song lyrics.
    const LRC: &str = "[00:01.00]alpha beta\n[00:04.00]gamma delta\n";

    // Placeholder words; "gam" + "ma" are fragments of one word.
    const WORDS: &str = "version: '1.0'\nlines:\n- text: alpha beta\n  start_ms: 1000\n  end_ms: 2500\n  words:\n  - text: 'alpha '\n    start_ms: 1000\n  - text: beta\n    start_ms: 1600\n- text: gamma delta\n  start_ms: 4000\n  end_ms: 6000\n  words:\n  - text: gam\n    start_ms: 4000\n  - text: 'ma '\n    start_ms: 4300\n  - text: delta\n    start_ms: 5000\n";

    #[tokio::test]
    async fn confirmed_upload_sends_word_timing_and_reports_rejection() {
        let server = MockServer::start().await;
        let track = track();
        assert!(Submission::new(&track, vec![]).is_err());
        let (lyrics, _) = parse_lrc(&word_lrc(WORDS).unwrap(), track.duration_ms).unwrap();
        let draft = Submission::new(&track, lyrics.lines).unwrap();
        Mock::given(method("POST"))
            .and(path("/api/request-challenge"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "prefix": "fixture", "target": "f".repeat(64),
            })))
            .expect(2)
            .mount(&server)
            .await;
        let accepted = Mock::given(method("POST"))
            .and(path("/api/publish"))
            .and(wiremock::matchers::header("X-Publish-Token", "fixture:0"))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let client = Lrclib::new(server.uri());
        client
            .publish(draft.clone(), Default::default())
            .await
            .unwrap();
        drop(accepted);
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = requests[1].body_json().unwrap();
        assert_eq!(body["trackName"], track.title);
        assert_eq!(body["duration"], 30.4);
        let synced = word_lrc(body["lyricsfile"].as_str().unwrap()).unwrap();
        let decoded = parse_lrc(&synced, track.duration_ms).unwrap().0;
        assert_eq!(decoded.lines[0].words[1].start_ms, 1600);
        assert_eq!(decoded.lines[0].text, "alpha beta");
        Mock::given(path("/api/publish"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        assert!(
            client
                .publish(draft, Default::default())
                .await
                .unwrap_err()
                .contains("400")
        );
    }

    #[test]
    fn lyricsfile_gives_exact_word_times() {
        let r = Record {
            id: 5,
            track_name: "Night Drive".into(),
            artist_name: "Test Band".into(),
            instrumental: false,
            synced_lyrics: Some(LRC.into()),
            duration: Some(30.0),
            lyricsfile: Some(WORDS.into()),
        };
        let l = into_lyrics(r, Some(30_400)).unwrap();
        assert_eq!(l.format, "lrclib-words");
        assert!(!l.has_estimated_words());
        let w: Vec<_> = l.lines.iter().flat_map(|l| &l.words).collect();
        let got: Vec<_> = w.iter().map(|w| (w.text.as_str(), w.start_ms)).collect();
        assert_eq!(
            got,
            [
                ("alpha", 1000),
                ("beta", 1600),
                ("gamma", 4000),
                ("delta", 5000)
            ]
        );
        // Line ends when singing stops, not when the next line starts.
        assert_eq!(l.lines[0].end_ms, 2500);
    }

    #[tokio::test]
    async fn prefers_word_synced_upload_over_exact_line_sync() {
        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 7, "syncedLyrics": LRC, "duration": 30.0
            })))
            .mount(&server)
            .await;
        Mock::given(path("/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": 8, "syncedLyrics": LRC, "duration": 30.0, "lyricsfile": WORDS}
            ])))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri()).lyrics(&track()).await.unwrap();
        assert_eq!(l.format, "lrclib-words");

        // No word-synced upload: the exact line-synced match still wins.
        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 7, "syncedLyrics": LRC, "duration": 30.0
            })))
            .mount(&server)
            .await;
        Mock::given(path("/api/search"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri()).lyrics(&track()).await.unwrap();
        assert_eq!(l.format, "lrclib");
    }

    #[tokio::test]
    async fn next_match_cycles_and_is_remembered() {
        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(path("/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": 1, "syncedLyrics": LRC, "duration": 30.0},
                {"id": 2, "syncedLyrics": "[00:02.00]other take", "duration": 30.0},
                {"id": 3, "syncedLyrics": LRC, "duration": 99.0}
            ])))
            .mount(&server)
            .await;
        Mock::given(path("/api/get/2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 2, "syncedLyrics": "[00:02.00]other take", "duration": 30.0
            })))
            .mount(&server)
            .await;
        let file = std::env::temp_dir().join(format!("sv-choices-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let l = Lrclib::new(server.uri()).with_choices(file.clone());
        let t = track();
        assert_eq!(
            l.lyrics(&t).await.unwrap().lines.len(),
            2,
            "auto: first fit"
        );
        let r_auto = l.revision(&t).await;
        assert_eq!(l.next_match(&t).await.unwrap(), (2, 2), "id 3 does not fit");
        assert_ne!(l.revision(&t).await, r_auto);
        assert_eq!(l.lyrics(&t).await.unwrap().lines.len(), 1, "picked id 2");
        // A new session remembers the pick.
        let again = Lrclib::new(server.uri()).with_choices(file.clone());
        assert_eq!(again.lyrics(&t).await.unwrap().lines.len(), 1);
        assert_eq!(again.next_match(&t).await.unwrap(), (1, 2), "wraps around");
        std::fs::remove_file(&file).unwrap();
    }

    #[tokio::test]
    async fn exact_match_parses_synced_lyrics() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/get"))
            .and(query_param("artist_name", "Test Band"))
            .and(query_param("duration", "30"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 7, "instrumental": false, "syncedLyrics": LRC, "duration": 30.0
            })))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri()).lyrics(&track()).await.unwrap();
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.format, "lrclib");
    }

    #[tokio::test]
    async fn falls_back_to_search_and_skips_wrong_length() {
        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(path("/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"id": 1, "syncedLyrics": "[00:01.00]wrong one", "duration": 200.0},
                {"id": 2, "syncedLyrics": null, "duration": 30.0},
                {"id": 3, "syncedLyrics": LRC, "duration": 31.0}
            ])))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri()).lyrics(&track()).await.unwrap();
        assert_eq!(l.lines.len(), 2);
    }

    #[tokio::test]
    async fn a_video_gets_the_song_of_the_nearest_length() {
        let server = MockServer::start().await;
        let song = |id: u32, title: &str, artist: &str, secs: f64| {
            serde_json::json!({"id": id, "trackName": title, "artistName": artist,
                "syncedLyrics": LRC, "duration": secs})
        };
        Mock::given(path("/api/search"))
            .and(query_param("track_name", "Night Drive (feat. Guest)"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&server)
            .await;
        Mock::given(path("/api/search"))
            .and(query_param("q", "test band night drive"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                song(1, "Night Drive Home", "Test Band", 95.0),
                song(2, "Night Drive", "Other People", 95.0),
                song(3, "Night Drive", "Test Band", 30.0),
                song(4, "Night Drive", "Test Band & Guest", 70.0),
                song(5, "Night Drive", "Test Band", 400.0),
            ])))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri());
        let mut t = track();
        t.title = "Night Drive (feat. Guest)".into();
        t.album = None;
        t.duration_ms = Some(95_000);
        let ids = |v: Vec<Record>| v.iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(l.search(&t).await.unwrap()), [4, 3]);
        let found = l.lyrics(&t).await.unwrap();
        assert!(found.lines.last().unwrap().end_ms <= 73_000);
        // A song from an album must have the length of the song.
        t.album = Some("Roads".into());
        assert!(l.search(&t).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn text_search_finds_lyrics_to_choose() {
        let server = MockServer::start().await;
        let song = |id: u32, lyrics: Option<&str>, secs: f64| {
            serde_json::json!({"id": id, "trackName": "Other Name", "artistName": "Someone",
                "syncedLyrics": lyrics, "duration": secs})
        };
        Mock::given(path("/api/search"))
            .and(query_param("q", "other name"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                song(1, Some(LRC), 90.0),
                song(2, None, 30.0),
                song(3, Some("[00:02.00]picked"), 31.0),
            ])))
            .mount(&server)
            .await;
        Mock::given(path("/api/get/3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(song(
                3,
                Some("[00:02.00]picked"),
                31.0,
            )))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let l = Lrclib::new(server.uri()).with_choices(dir.path().join("choices.json"));
        let mut t = track();
        t.artists.clear(); // a player that names no artist
        let hits = l.find("other name", &t).await.unwrap();
        let ids: Vec<_> = hits.iter().map(|h| h.id).collect();
        assert_eq!(ids, [3, 1], "synced ones, the right length first");
        assert!(!l.has_choice(&t));
        l.choose(&t.key, 3);
        assert!(l.has_choice(&t));
        assert_eq!(l.lyrics(&t).await.unwrap().lines.len(), 1);
    }

    #[test]
    fn names_of_the_same_song() {
        let same = |song: &str, artist: &str, title: &str, by: &str| {
            let r: Record = serde_json::from_value(
                serde_json::json!({"id": 1, "trackName": song, "artistName": artist}),
            )
            .unwrap();
            let mut t = track();
            (t.title, t.artists) = (title.into(), vec![by.into()]);
            same_song(&r, &t)
        };
        assert!(same("Night Drive", "Test Band", "night drive", "TestBand"));
        assert!(same("Night Drive", "Test Band", "Test Band", "Night Drive"));
        assert!(same("夜の街", "東", "夜の街", "東"));
        assert!(!same("Night", "Test Band", "Night Drive", "Test Band"));
        assert!(!same("Night Drive", "", "Night Drive", "Test Band"));
        assert!(!same("!!!", "Test Band", "???", "Test Band"));
    }

    #[tokio::test]
    async fn instrumental_and_errors() {
        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 9, "instrumental": true, "syncedLyrics": null
            })))
            .mount(&server)
            .await;
        let l = Lrclib::new(server.uri()).lyrics(&track()).await.unwrap();
        assert!(l.instrumental);

        let server = MockServer::start().await;
        Mock::given(path("/api/get"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let e = Lrclib::new(server.uri())
            .lyrics(&track())
            .await
            .unwrap_err();
        assert!(e.is_retryable());
    }
}
