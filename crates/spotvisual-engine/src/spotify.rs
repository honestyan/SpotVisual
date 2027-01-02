//! Official Spotify Web API adapter: playback metadata, plus play/pause/skip on request.
//!
//! * Authorization Code + PKCE (S256), loopback-only listener on 127.0.0.1,
//!   cryptographically random verifier/state, state validation, timeout.
//! * Scopes: `user-read-playback-state`, plus `user-modify-playback-state`
//!   used only for the user's own play/pause/next/previous keys.
//! * Refresh token in the system keyring, or (explicit opt-in) a 0600 file.
//!   Tokens, verifier and callback code are never logged.
//! * GET /v1/me/player and /v1/me/player/queue; PUT pause/play and POST
//!   next/previous on key presses.
//!
//! Synchronizing Spotify playback with lyrics/visuals is gated separately by
//! the app (see README "Spotify policy"); login alone does not enable it.

use crate::local::PlayerCommand;
use crate::provider::{PlaybackError, PlaybackProvider};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Method;
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use spotvisual_core::{PlaybackSnapshot, PlaybackStatus, QueueSnapshot, Track, TrackKey};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Read playback state; modify it only for the user's own play/pause/skip keys.
pub const SCOPE: &str = "user-read-playback-state user-modify-playback-state";
pub const DEFAULT_REDIRECT: &str = "http://127.0.0.1:8888/callback";
const KEYRING_SERVICE: &str = "spotvisual";
pub const KEYRING_USER: &str = "spotify-refresh-token";
/// Refresh this long before expiry.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct SpotifyConfig {
    pub client_id: String,
    pub redirect_uri: String,
    pub accounts_base: String,
    pub api_base: String,
}

impl SpotifyConfig {
    pub fn new(client_id: String, redirect_uri: String) -> Self {
        Self {
            client_id,
            redirect_uri,
            accounts_base: "https://accounts.spotify.com".into(),
            api_base: "https://api.spotify.com".into(),
        }
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("redirect URI must be http://127.0.0.1:<port>/<path> (not localhost): {0}")]
    RedirectUri(String),
    #[error("could not listen on the loopback redirect port: {0}")]
    Listen(std::io::Error),
    #[error("timed out waiting for the browser callback")]
    Timeout,
    #[error("state mismatch in callback (possible CSRF); aborted")]
    StateMismatch,
    #[error("authorization denied: {0}")]
    Denied(String),
    #[error("malformed callback request")]
    BadCallback,
    #[error("token exchange failed: {0}")]
    Exchange(String),
    #[error("token storage failed: {0}")]
    Store(String),
    #[error("random number generator unavailable")]
    Random,
}

// --------------------------------------------------------------------------- PKCE

pub(crate) fn random_b64(bytes: usize) -> Result<String, AuthError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| AuthError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// (verifier, S256 challenge). 64 random bytes -> 86 chars (RFC 7636: 43..=128).
pub fn pkce_pair() -> Result<(String, String), AuthError> {
    let verifier = random_b64(64)?;
    Ok((verifier.clone(), challenge(&verifier)))
}

pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn validate_redirect(uri: &str) -> Result<Url, AuthError> {
    let url = Url::parse(uri).map_err(|_| AuthError::RedirectUri(uri.into()))?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || url.port().is_none() {
        return Err(AuthError::RedirectUri(uri.into()));
    }
    Ok(url)
}

pub fn authorize_url(cfg: &SpotifyConfig, challenge: &str, state: &str) -> Result<Url, AuthError> {
    let mut url = Url::parse(&format!("{}/authorize", cfg.accounts_base))
        .map_err(|e| AuthError::Exchange(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", &cfg.client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &cfg.redirect_uri)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", challenge)
        .append_pair("scope", SCOPE)
        .append_pair("state", state);
    Ok(url)
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("spotvisual/0.1")
        .build()
        .expect("http client")
}

async fn read_callback(
    listener: &TcpListener,
    expected_path: &str,
    state: &str,
) -> Result<String, AuthError> {
    loop {
        let (mut sock, peer) = listener.accept().await.map_err(AuthError::Listen)?;
        if !peer.ip().is_loopback() {
            continue;
        }
        let mut buf = vec![0u8; 8192];
        let mut len = 0;
        // Read until end of the request line (bounded).
        while len < buf.len() {
            let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf[len..]))
                .await
                .map_err(|_| AuthError::BadCallback)?
                .map_err(|_| AuthError::BadCallback)?;
            if n == 0 {
                break;
            }
            len += n;
            if buf[..len].windows(2).any(|w| w == b"\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..len]);
        let target = head
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("GET "))
            .and_then(|l| l.split(' ').next())
            .unwrap_or("");
        let url =
            Url::parse(&format!("http://127.0.0.1{target}")).map_err(|_| AuthError::BadCallback)?;
        if url.path() != expected_path {
            let _ = sock
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue; // e.g. favicon
        }
        let get = |k: &str| {
            url.query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.into_owned())
        };
        let (result, body) = if !get("state").is_some_and(|s| ct_eq(&s, state)) {
            (
                Err(AuthError::StateMismatch),
                "Authorization failed: state mismatch. You can close this window.",
            )
        } else if let Some(err) = get("error") {
            (
                Err(AuthError::Denied(err)),
                "Authorization was denied. You can close this window.",
            )
        } else if let Some(code) = get("code") {
            (
                Ok(code),
                "SpotVisual is authorized (playback state and play/pause/skip). You can close this window.",
            )
        } else {
            (
                Err(AuthError::BadCallback),
                "Malformed callback. You can close this window.",
            )
        };
        let resp = format!(
            "HTTP/1.1 {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            if result.is_ok() {
                "200 OK"
            } else {
                "400 Bad Request"
            },
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        return result;
    }
}

/// Full interactive login. `open_browser` receives the authorization URL (the
/// app opens it in the browser and prints it). Stores the refresh token.
pub async fn authorize(
    cfg: &SpotifyConfig,
    store: &dyn TokenStore,
    open_browser: impl FnOnce(&Url),
    timeout: Duration,
) -> Result<(), AuthError> {
    let redirect = validate_redirect(&cfg.redirect_uri)?;
    let listener = TcpListener::bind(("127.0.0.1", redirect.port().unwrap_or(8888)))
        .await
        .map_err(AuthError::Listen)?;
    authorize_with_listener(cfg, store, open_browser, timeout, listener).await
}

pub async fn authorize_with_listener(
    cfg: &SpotifyConfig,
    store: &dyn TokenStore,
    open_browser: impl FnOnce(&Url),
    timeout: Duration,
    listener: TcpListener,
) -> Result<(), AuthError> {
    let redirect = validate_redirect(&cfg.redirect_uri)?;
    let (verifier, chal) = pkce_pair()?;
    let state = random_b64(24)?;
    open_browser(&authorize_url(cfg, &chal, &state)?);
    let code = tokio::time::timeout(timeout, read_callback(&listener, redirect.path(), &state))
        .await
        .map_err(|_| AuthError::Timeout)??;
    drop(listener);
    let resp = http_client()
        .post(format!("{}/api/token", cfg.accounts_base))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", cfg.redirect_uri.as_str()),
            ("client_id", cfg.client_id.as_str()),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| AuthError::Exchange(e.without_url().to_string()))?;
    if !resp.status().is_success() {
        return Err(AuthError::Exchange(format!("HTTP {}", resp.status())));
    }
    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|_| AuthError::Exchange("invalid token response".into()))?;
    let refresh = tok
        .refresh_token
        .ok_or_else(|| AuthError::Exchange("no refresh token returned".into()))?;
    store.save(&refresh).map_err(AuthError::Store)
}

// --------------------------------------------------------------------------- token storage

pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, refresh_token: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
    fn describe(&self) -> String;
}

/// One secret in the system keyring, by its name there.
pub struct KeyringStore(pub &'static str);

impl TokenStore for KeyringStore {
    fn load(&self) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, self.0).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(t) => Ok(Some(t)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self, t: &str) -> Result<(), String> {
        keyring::Entry::new(KEYRING_SERVICE, self.0)
            .and_then(|e| e.set_password(t))
            .map_err(|e| e.to_string())
    }
    fn delete(&self) -> Result<(), String> {
        match keyring::Entry::new(KEYRING_SERVICE, self.0).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn describe(&self) -> String {
        "system keyring (Secret Service)".into()
    }
}

/// Explicit opt-in fallback: 0600 file in a 0700 directory. On Windows the
/// user profile it is in already keeps other users out.
pub struct FileStore {
    pub path: PathBuf,
}

impl TokenStore for FileStore {
    fn load(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self, t: &str) -> Result<(), String> {
        use std::io::Write;
        #[cfg(unix)]
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        if let Some(dir) = self.path.parent() {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            builder
                .recursive(true)
                .create(dir)
                .map_err(|e| e.to_string())?;
            #[cfg(unix)]
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let tmp = self.path.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        options.mode(0o600);
        let mut f = options
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(t.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
    fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn describe(&self) -> String {
        format!("private file {}", self.path.display())
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(pub std::sync::Mutex<Option<String>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().map_err(|e| e.to_string())?.clone())
    }
    fn save(&self, t: &str) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = Some(t.into());
        Ok(())
    }
    fn delete(&self) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = None;
        Ok(())
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

/// Access-token cache with single-flight refresh and refresh-token rotation.
pub struct TokenManager {
    cfg: SpotifyConfig,
    http: reqwest::Client,
    store: Arc<dyn TokenStore>,
    state: tokio::sync::Mutex<Option<(String, Instant)>>,
    pub refreshes: AtomicU64,
}

impl TokenManager {
    pub fn new(cfg: SpotifyConfig, store: Arc<dyn TokenStore>) -> Self {
        Self {
            cfg,
            http: http_client(),
            store,
            state: tokio::sync::Mutex::new(None),
            refreshes: AtomicU64::new(0),
        }
    }

    pub async fn access_token(&self) -> Result<String, PlaybackError> {
        // Holding the async mutex across the refresh makes it single-flight.
        let mut st = self.state.lock().await;
        if let Some((tok, exp)) = st.as_ref()
            && Instant::now() + EXPIRY_MARGIN < *exp
        {
            return Ok(tok.clone());
        }
        let refresh = self
            .store
            .load()
            .map_err(|e| PlaybackError::Unauthorized(format!("token store: {e}")))?
            .ok_or_else(|| {
                PlaybackError::Unauthorized("not logged in; run `spotvisual auth spotify`".into())
            })?;
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        let resp = self
            .http
            .post(format!("{}/api/token", self.cfg.accounts_base))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh.as_str()),
                ("client_id", self.cfg.client_id.as_str()),
            ])
            .send()
            .await
            .map_err(|e| PlaybackError::Network(e.without_url().to_string()))?;
        match resp.status() {
            s if s.is_success() => {}
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED => {
                return Err(PlaybackError::Unauthorized(
                    "refresh token rejected; run `spotvisual auth spotify` again".into(),
                ));
            }
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(PlaybackError::RateLimited {
                    retry_after: retry_after(&resp),
                });
            }
            s => return Err(PlaybackError::Server(s.as_u16())),
        }
        let tok: TokenResponse = resp
            .json()
            .await
            .map_err(|_| PlaybackError::Parse("token response".into()))?;
        if let Some(rotated) = tok.refresh_token.filter(|r| *r != refresh) {
            self.store
                .save(&rotated)
                .map_err(|e| PlaybackError::Unauthorized(format!("token store: {e}")))?;
        }
        *st = Some((
            tok.access_token.clone(),
            Instant::now() + Duration::from_secs(tok.expires_in),
        ));
        Ok(tok.access_token)
    }

    /// Drop `stale` (after a 401) unless another task already replaced it.
    pub async fn invalidate(&self, stale: &str) {
        let mut st = self.state.lock().await;
        if st.as_ref().is_some_and(|(t, _)| t == stale) {
            *st = None;
        }
    }
}

fn retry_after(resp: &reqwest::Response) -> Duration {
    let secs = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(5);
    Duration::from_secs(secs.clamp(1, 3600))
}

// --------------------------------------------------------------------------- API

#[derive(Deserialize)]
struct Artist {
    name: String,
}
#[derive(Deserialize)]
struct Album {
    name: Option<String>,
    #[serde(default)]
    images: Vec<Image>,
}
#[derive(Deserialize)]
struct Image {
    url: String,
    width: Option<u32>,
}
#[derive(Deserialize)]
struct Show {
    name: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    uri: Option<String>,
    name: Option<String>,
    duration_ms: Option<u64>,
    #[serde(default)]
    artists: Vec<Artist>,
    album: Option<Album>,
    show: Option<Show>,
}

#[derive(Deserialize)]
struct Device {
    id: Option<String>,
}

#[derive(Deserialize)]
struct Player {
    device: Option<Device>,
    progress_ms: Option<u64>,
    #[serde(default)]
    is_playing: bool,
    item: Option<Item>,
}

#[derive(Deserialize)]
struct Queue {
    #[serde(default)]
    queue: Vec<Option<Item>>,
}

fn to_track(item: &Item) -> Option<Track> {
    // Local tracks have null id; their URI is still stable.
    let id = item.id.clone().or_else(|| item.uri.clone())?;
    let (artists, album) = match item.kind.as_deref() {
        Some("episode") => (
            item.show
                .as_ref()
                .and_then(|s| s.name.clone())
                .into_iter()
                .collect(),
            None,
        ),
        _ => (
            item.artists.iter().map(|a| a.name.clone()).collect(),
            item.album.as_ref().and_then(|a| a.name.clone()),
        ),
    };
    let link = item.id.as_ref().map(|id| {
        let kind = item.kind.as_deref().unwrap_or("track");
        format!("https://open.spotify.com/{kind}/{id}")
    });
    Some(Track {
        link,
        key: TrackKey::new("spotify", id),
        title: item.name.clone().unwrap_or_else(|| "Unknown".into()),
        artists,
        album,
        duration_ms: item.duration_ms.filter(|d| *d > 0),
        // The largest one (640 px).
        art: item.album.as_ref().and_then(|a| {
            let largest = a.images.iter().max_by_key(|i| i.width);
            largest.map(|i| i.url.clone())
        }),
    })
}

pub struct SpotifyClient {
    cfg: SpotifyConfig,
    http: reqwest::Client,
    pub tokens: Arc<TokenManager>,
    sequence: AtomicU64,
}

impl SpotifyClient {
    pub fn new(cfg: SpotifyConfig, tokens: Arc<TokenManager>) -> Self {
        Self {
            cfg,
            http: http_client(),
            tokens,
            sequence: AtomicU64::new(0),
        }
    }

    /// Play/pause, seek, next or previous on the active device (needs Premium and
    /// the user-modify-playback-state scope). Other commands are ignored.
    pub async fn control(&self, cmd: &PlayerCommand) -> Result<(), PlaybackError> {
        let (method, path) = match cmd {
            PlayerCommand::Next => (Method::POST, "/v1/me/player/next".to_string()),
            PlayerCommand::Previous => (Method::POST, "/v1/me/player/previous".to_string()),
            PlayerCommand::TogglePause | PlayerCommand::Pause => {
                let playing = self.current().await?.status == PlaybackStatus::Playing;
                match (playing, cmd) {
                    (true, _) => (Method::PUT, "/v1/me/player/pause".to_string()),
                    (false, PlayerCommand::Pause) => return Ok(()),
                    (false, _) => (Method::PUT, "/v1/me/player/play".to_string()),
                }
            }
            PlayerCommand::SeekBy(delta) => {
                let now = self.current().await?;
                let to = (now.position_ms as i64 + delta).max(0);
                (Method::PUT, format!("/v1/me/player/seek?position_ms={to}"))
            }
            _ => return Ok(()),
        };
        self.request(method, &path).await.map(|_| ())
    }

    async fn get(&self, path: &str) -> Result<(Option<Vec<u8>>, Instant, Duration), PlaybackError> {
        self.request(Method::GET, path).await
    }

    /// Request with one refresh-and-retry on 401. `None` for 204 No Content.
    async fn request(
        &self,
        method: Method,
        path: &str,
    ) -> Result<(Option<Vec<u8>>, Instant, Duration), PlaybackError> {
        for attempt in 0..2 {
            let token = self.tokens.access_token().await?;
            let t0 = Instant::now();
            let mut req = self
                .http
                .request(method.clone(), format!("{}{path}", self.cfg.api_base))
                .bearer_auth(&token);
            if method != Method::GET {
                // Spotify rejects bodiless PUT/POST without Content-Length.
                req = req.header(reqwest::header::CONTENT_LENGTH, 0);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| PlaybackError::Network(e.without_url().to_string()))?;
            let rtt = t0.elapsed();
            let mid = t0 + rtt / 2;
            match resp.status() {
                StatusCode::NO_CONTENT => return Ok((None, mid, rtt / 2)),
                s if s.is_success() => {
                    let body = resp
                        .bytes()
                        .await
                        .map_err(|e| PlaybackError::Network(e.without_url().to_string()))?;
                    return Ok((Some(body.to_vec()), mid, rtt / 2));
                }
                StatusCode::UNAUTHORIZED if attempt == 0 => self.tokens.invalidate(&token).await,
                StatusCode::UNAUTHORIZED => {
                    return Err(PlaybackError::Unauthorized("access token rejected".into()));
                }
                StatusCode::FORBIDDEN => {
                    return Err(PlaybackError::Forbidden(
                        "Spotify refused this request (app not allowed for this user, endpoint not enabled, or account tier); check the Developer Dashboard".into(),
                    ));
                }
                StatusCode::TOO_MANY_REQUESTS => {
                    return Err(PlaybackError::RateLimited {
                        retry_after: retry_after(&resp),
                    });
                }
                s => return Err(PlaybackError::Server(s.as_u16())),
            }
        }
        Err(PlaybackError::Unauthorized("access token rejected".into()))
    }
}

#[async_trait]
impl PlaybackProvider for SpotifyClient {
    async fn current(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        let (body, sampled_at, unc) = self.get("/v1/me/player").await?;
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(body) = body.filter(|b| !b.is_empty()) else {
            // No active device.
            return Ok(PlaybackSnapshot {
                track: None,
                status: PlaybackStatus::Stopped,
                position_ms: 0,
                rate: 1.0,
                sampled_at,
                uncertainty_ms: unc.as_millis() as u64,
                source_id: "spotify:none".into(),
                generation: 0,
                sequence: seq,
            });
        };
        let p: Player =
            serde_json::from_slice(&body).map_err(|e| PlaybackError::Parse(e.to_string()))?;
        let track = p.item.as_ref().and_then(to_track);
        Ok(PlaybackSnapshot {
            status: match (&track, p.is_playing) {
                (None, _) => PlaybackStatus::Stopped,
                (Some(_), true) => PlaybackStatus::Playing,
                (Some(_), false) => PlaybackStatus::Paused,
            },
            position_ms: p.progress_ms.unwrap_or(0),
            track,
            rate: 1.0,
            sampled_at,
            uncertainty_ms: unc.as_millis() as u64,
            source_id: format!(
                "spotify:{}",
                p.device.and_then(|d| d.id).unwrap_or_default()
            ),
            generation: 0,
            sequence: seq,
        })
    }

    async fn queue(&self) -> Result<QueueSnapshot, PlaybackError> {
        let (body, _, _) = self.get("/v1/me/player/queue").await?;
        let Some(body) = body.filter(|b| !b.is_empty()) else {
            return Ok(QueueSnapshot::default());
        };
        let q: Queue =
            serde_json::from_slice(&body).map_err(|e| PlaybackError::Parse(e.to_string()))?;
        Ok(QueueSnapshot {
            tracks: q.queue.iter().flatten().filter_map(to_track).collect(),
            generation: 0,
        })
    }

    async fn control(&self, cmd: &PlayerCommand) -> Result<(), PlaybackError> {
        SpotifyClient::control(self, cmd).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn cfg(server: &MockServer) -> SpotifyConfig {
        SpotifyConfig {
            client_id: "test-client".into(),
            redirect_uri: DEFAULT_REDIRECT.into(),
            accounts_base: server.uri(),
            api_base: server.uri(),
        }
    }

    fn token_json(access: &str, refresh: Option<&str>) -> serde_json::Value {
        let mut v = serde_json::json!({"access_token": access, "token_type": "Bearer", "expires_in": 3600, "scope": SCOPE});
        if let Some(r) = refresh {
            v["refresh_token"] = r.into();
        }
        v
    }

    fn client(server: &MockServer, store: Arc<MemoryStore>) -> SpotifyClient {
        let tm = Arc::new(TokenManager::new(cfg(server), store));
        SpotifyClient::new(cfg(server), tm)
    }

    fn logged_in() -> Arc<MemoryStore> {
        Arc::new(MemoryStore(std::sync::Mutex::new(Some("refresh-1".into()))))
    }

    #[test]
    fn pkce_matches_rfc7636_example() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = pkce_pair().unwrap();
        assert!(
            (43..=128).contains(&v.len())
                && v.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        );
        assert_eq!(c, challenge(&v));
        assert_ne!(pkce_pair().unwrap().0, v, "random");
    }

    #[test]
    fn redirect_must_be_loopback_ip() {
        assert!(validate_redirect("http://127.0.0.1:8888/callback").is_ok());
        for bad in [
            "http://localhost:8888/callback",
            "https://127.0.0.1:8888/cb",
            "http://127.0.0.1/callback",
            "http://0.0.0.0:8888/cb",
        ] {
            assert!(validate_redirect(bad).is_err(), "{bad}");
        }
    }

    async fn run_login(
        server: &MockServer,
        tamper_state: bool,
    ) -> (Result<(), AuthError>, Arc<MemoryStore>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut c = cfg(server);
        c.redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let store = Arc::new(MemoryStore::default());
        let (tx, rx) = tokio::sync::oneshot::channel::<Url>();
        let browser = tokio::spawn(async move {
            let url = rx.await.unwrap();
            let get = |k: &str| {
                url.query_pairs()
                    .find(|(n, _)| n == k)
                    .unwrap()
                    .1
                    .into_owned()
            };
            assert_eq!(get("scope"), SCOPE);
            assert_eq!(get("code_challenge_method"), "S256");
            let state = if tamper_state {
                "evil".to_string()
            } else {
                get("state")
            };
            // Unrelated request first (browsers fetch favicons).
            let _ = reqwest::get(format!("http://127.0.0.1:{port}/favicon.ico")).await;
            reqwest::get(format!(
                "http://127.0.0.1:{port}/callback?code=the-code&state={state}"
            ))
            .await
            .unwrap()
            .status()
        });
        let r = authorize_with_listener(
            &c,
            store.as_ref(),
            |u| tx.send(u.clone()).unwrap(),
            Duration::from_secs(5),
            listener,
        )
        .await;
        let status = browser.await.unwrap();
        assert_eq!(status.is_success(), r.is_ok());
        (r, store)
    }

    #[tokio::test]
    async fn login_exchanges_code_and_stores_refresh_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=the-code"))
            .and(body_string_contains("code_verifier="))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc", Some("ref"))))
            .expect(1)
            .mount(&server)
            .await;
        let (r, store) = run_login(&server, false).await;
        r.unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("ref"));
    }

    #[tokio::test]
    async fn login_rejects_state_mismatch() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let (r, store) = run_login(&server, true).await;
        assert!(matches!(r, Err(AuthError::StateMismatch)));
        assert!(store.load().unwrap().is_none());
    }

    #[tokio::test]
    async fn login_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut c = SpotifyConfig::new(
            "id".into(),
            format!(
                "http://127.0.0.1:{}/callback",
                listener.local_addr().unwrap().port()
            ),
        );
        c.accounts_base = "http://127.0.0.1:9".into();
        let r = authorize_with_listener(
            &c,
            &MemoryStore::default(),
            |_| {},
            Duration::from_millis(50),
            listener,
        )
        .await;
        assert!(matches!(r, Err(AuthError::Timeout)));
    }

    #[tokio::test]
    async fn player_parsing_rotation_and_401_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("refresh_token=refresh-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(token_json("acc-1", Some("refresh-2"))),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .and(body_string_contains("refresh_token=refresh-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc-2", None)))
            .expect(1)
            .mount(&server)
            .await;
        // acc-1 is "expired" server-side -> 401 -> refresh (rotated token) -> retry.
        Mock::given(method("GET"))
            .and(path("/v1/me/player"))
            .and(header("authorization", "Bearer acc-1"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let player = serde_json::json!({
            "device": {"id": "dev1"}, "progress_ms": 42000, "is_playing": true,
            "item": {"type": "track", "id": "abc", "uri": "spotify:track:abc", "name": "Song", "duration_ms": 200000,
                     "artists": [{"name": "Artist"}], "album": {"name": "Album"}}
        });
        Mock::given(method("GET"))
            .and(path("/v1/me/player"))
            .and(header("authorization", "Bearer acc-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(player))
            .mount(&server)
            .await;
        let store = logged_in();
        let c = client(&server, store.clone());
        let s = c.current().await.unwrap();
        let t = s.track.unwrap();
        assert_eq!(t.key, TrackKey::new("spotify", "abc"));
        assert_eq!(
            (s.position_ms, s.status, t.duration_ms),
            (42_000, PlaybackStatus::Playing, Some(200_000))
        );
        assert_eq!(
            store.load().unwrap().as_deref(),
            Some("refresh-2"),
            "rotated refresh token persisted"
        );
        // Cached access token reused.
        c.current().await.unwrap();
        assert_eq!(c.tokens.refreshes.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn control_toggles_pause_and_skips() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc", None)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me/player"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "is_playing": true,
                "progress_ms": 9000,
                "item": {"type": "track", "id": "abc", "name": "Song", "duration_ms": 1000,
                    "album": {"name": "A", "images": [
                        {"url": "https://i.scdn.co/image/big", "width": 640},
                        {"url": "https://i.scdn.co/image/small", "width": 64}]}}
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/me/player/seek"))
            .and(query_param("position_ms", "4000"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/v1/me/player/pause"))
            .and(header("content-length", "0"))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/me/player/next"))
            .and(header("content-length", "0"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/me/player/previous"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let c = client(&server, logged_in());
        c.control(&PlayerCommand::TogglePause).await.unwrap();
        c.control(&PlayerCommand::Pause).await.unwrap();
        c.control(&PlayerCommand::SeekBy(-5_000)).await.unwrap();
        let art = c.current().await.unwrap().track.unwrap().art;
        assert_eq!(art.as_deref(), Some("https://i.scdn.co/image/big"));
        c.control(&PlayerCommand::Next).await.unwrap();
        assert!(matches!(
            c.control(&PlayerCommand::Previous).await,
            Err(PlaybackError::Forbidden(_))
        ));
    }

    #[tokio::test]
    async fn empty_player_local_tracks_episodes_and_queue() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc", None)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me/player"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let queue = serde_json::json!({
            "currently_playing": null,
            "queue": [
                {"type": "track", "id": null, "uri": "spotify:local:a:b:c:1", "name": "Local", "duration_ms": 0, "is_local": true, "artists": []},
                {"type": "episode", "id": "ep", "uri": "spotify:episode:ep", "name": "Ep", "duration_ms": 1000, "show": {"name": "Show"}},
                null,
                {"type": "track", "name": "no id or uri"}
            ]
        });
        Mock::given(method("GET"))
            .and(path("/v1/me/player/queue"))
            .respond_with(ResponseTemplate::new(200).set_body_json(queue))
            .mount(&server)
            .await;
        let c = client(&server, logged_in());
        let s = c.current().await.unwrap();
        assert!(s.track.is_none() && s.status == PlaybackStatus::Stopped);
        let q = c.queue().await.unwrap();
        assert_eq!(q.tracks.len(), 2);
        assert_eq!(q.tracks[0].duration_ms, None, "unknown duration");
        assert_eq!(q.tracks[1].artists, vec!["Show".to_string()]);
    }

    #[tokio::test]
    async fn error_statuses_map_to_typed_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc", None)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me/player"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/me/player/queue"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let c = client(&server, logged_in());
        assert_eq!(
            c.current().await.unwrap_err(),
            PlaybackError::RateLimited {
                retry_after: Duration::from_secs(7)
            }
        );
        assert!(matches!(
            c.queue().await.unwrap_err(),
            PlaybackError::Forbidden(_)
        ));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_json("acc", None)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert_eq!(
            client(&server, logged_in()).current().await.unwrap_err(),
            PlaybackError::Server(503)
        );

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(
                ResponseTemplate::new(400).set_body_string(r#"{"error":"invalid_grant"}"#),
            )
            .mount(&server)
            .await;
        assert!(matches!(
            client(&server, logged_in()).current().await.unwrap_err(),
            PlaybackError::Unauthorized(_)
        ));
        assert!(matches!(
            client(&server, Arc::new(MemoryStore::default()))
                .current()
                .await
                .unwrap_err(),
            PlaybackError::Unauthorized(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_requests_refresh_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(token_json("acc", None))
                    .set_delay(Duration::from_millis(50)),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let c = Arc::new(client(&server, logged_in()));
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.current().await.unwrap() })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(c.tokens.refreshes.load(Ordering::Relaxed), 1);
    }

    #[cfg(unix)]
    #[test]
    fn file_store_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let s = FileStore {
            path: dir.path().join("sub/token"),
        };
        assert_eq!(s.load().unwrap(), None);
        s.save("secret").unwrap();
        assert_eq!(s.load().unwrap().as_deref(), Some("secret"));
        assert_eq!(
            std::fs::metadata(&s.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("sub"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        s.delete().unwrap();
        s.delete().unwrap();
        assert_eq!(s.load().unwrap(), None);
    }
}
