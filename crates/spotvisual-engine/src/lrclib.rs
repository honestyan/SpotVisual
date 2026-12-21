//! LRCLIB (https://lrclib.net) synced-lyrics lookup by track metadata.
//! Only wired in when the user marks synchronized visuals as authorized:
//! lyrics are third-party copyrighted text, fetched on demand and never stored.

use crate::provider::LyricsProvider;
use async_trait::async_trait;
use serde::Deserialize;
use spotvisual_core::Track;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics, parse_lrc};
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://lrclib.net";

pub struct Lrclib {
    http: reqwest::Client,
    base: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: u64,
    #[serde(default)]
    instrumental: bool,
    synced_lyrics: Option<String>,
    duration: Option<f64>,
}

impl Lrclib {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(concat!("SpotVisual/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client"),
            base: base.into(),
        }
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

fn into_lyrics(r: Record, duration_ms: Option<u64>) -> Result<TimedLyrics, LyricsError> {
    if r.instrumental {
        return Ok(TimedLyrics::instrumental(format!("lrclib-{}", r.id)));
    }
    let src = r.synced_lyrics.ok_or(LyricsError::NotFound)?;
    let (mut lyrics, _) = parse_lrc(&src, duration_ms)?;
    lyrics.format = "lrclib".into();
    Ok(lyrics)
}

#[async_trait]
impl LyricsProvider for Lrclib {
    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        let artist = track.artists.first().ok_or(LyricsError::NotFound)?;
        let mut q = vec![
            ("track_name", track.title.clone()),
            ("artist_name", artist.clone()),
        ];
        // Exact signature match first (LRCLIB matches duration within ±2 s).
        if let (Some(album), Some(ms)) = (&track.album, track.duration_ms) {
            let mut exact = q.clone();
            exact.push(("album_name", album.clone()));
            exact.push(("duration", (ms / 1000).to_string()));
            if let Some(r) = self.fetch::<Record>("/api/get", &exact).await?
                && (r.instrumental || r.synced_lyrics.is_some())
            {
                return into_lyrics(r, track.duration_ms);
            }
        }
        // Album names differ between catalogs (deluxe, remaster...): search by
        // title/artist and keep a synced record whose length fits the track.
        q.truncate(2);
        let hits: Vec<Record> = self.fetch("/api/search", &q).await?.unwrap_or_default();
        let fits = |r: &Record| match (track.duration_ms, r.duration) {
            (Some(ms), Some(d)) => (ms as f64 / 1000.0 - d).abs() <= 3.0,
            _ => true,
        };
        let r = hits
            .into_iter()
            .find(|r| r.synced_lyrics.is_some() && fits(r))
            .ok_or(LyricsError::NotFound)?;
        into_lyrics(r, track.duration_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::TrackKey;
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
        }
    }

    // Original placeholder text, not real song lyrics.
    const LRC: &str = "[00:01.00]alpha beta\n[00:04.00]gamma delta\n";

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
