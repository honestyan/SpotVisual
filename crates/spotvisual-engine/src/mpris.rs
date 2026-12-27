//! Any Linux media player through MPRIS, the desktop's standard D-Bus media
//! interface (VLC, mpv, browsers, YouTube Music in a browser, ...). Reads what
//! is playing and where; no login, no audio, no upcoming queue.

use crate::local::PlayerCommand;
use crate::lrclib::Lrclib;
use crate::provider::{LyricsProvider, PlaybackError, PlaybackProvider};
use async_trait::async_trait;
use spotvisual_core::hash::fnv1a64;
use spotvisual_core::lyrics::{LyricsError, TimedLyrics};
use spotvisual_core::{PlaybackSnapshot, PlaybackStatus, QueueSnapshot, Track, TrackKey};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::names::InterfaceName;
use zbus::zvariant::{OwnedValue, Value};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// A player that does not answer in time is skipped for this poll.
const TIMEOUT: Duration = Duration::from_millis(500);
/// Longer items are mixes, podcasts or films, not songs with synced lyrics.
const MAX_SONG_MS: u64 = 15 * 60 * 1000;
/// Track namespaces. Spotify's policy also covers its tracks when they arrive
/// through MPRIS, so they are kept apart.
const NS: &str = "mpris";
pub const NS_SPOTIFY: &str = "mpris-spotify";

type Props = HashMap<String, OwnedValue>;

pub struct Mpris {
    conn: zbus::Connection,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Bus name of the player being followed.
    player: Option<String>,
    sequence: u64,
    /// Recent positions reported for `key` while playing.
    key: Option<TrackKey>,
    readings: Vec<(Instant, f64)>,
}

struct Player {
    name: String,
    status: PlaybackStatus,
    props: Props,
    sampled_at: Instant,
    uncertainty: Duration,
}

fn bus_error(e: impl std::fmt::Display) -> PlaybackError {
    PlaybackError::Network(format!("media players (D-Bus): {e}"))
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().trim().to_string()),
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        Value::Value(v) => text(v),
        _ => None,
    }
    .filter(|s| !s.is_empty())
}

fn texts(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(text).collect(),
        Value::Value(v) => texts(v),
        v => text(v).into_iter().collect(), // some players send one string
    }
}

/// Integers come in whatever width the player picked.
fn micros(v: &Value) -> Option<u64> {
    match v {
        Value::I64(n) => u64::try_from(*n).ok(),
        Value::U64(n) => Some(*n),
        Value::I32(n) => u64::try_from(*n).ok(),
        Value::U32(n) => Some(u64::from(*n)),
        Value::F64(n) if *n >= 0.0 => Some(*n as u64),
        Value::Value(v) => micros(v),
        _ => None,
    }
}

fn status(props: &Props) -> PlaybackStatus {
    match props.get("PlaybackStatus").and_then(|v| text(v)).as_deref() {
        Some("Playing") => PlaybackStatus::Playing,
        Some("Paused") => PlaybackStatus::Paused,
        _ => PlaybackStatus::Stopped,
    }
}

/// "org.mpris.MediaPlayer2.chromium.instance123" -> "chromium".
fn app_name(bus_name: &str) -> &str {
    let name = bus_name.strip_prefix(PREFIX).unwrap_or(bus_name);
    name.split_once(".instance").map_or(name, |(n, _)| n)
}

fn is_browser(app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    [
        "chrom",
        "firefox",
        "brave",
        "edge",
        "vivaldi",
        "opera",
        "librewolf",
        "zen",
        "plasma-browser",
    ]
    .iter()
    .any(|b| app.contains(b))
}

/// Video titles carry more than the song: "Artist - Song (Official Video)".
fn clean_video_title(title: &str, artists: Vec<String>) -> (String, Vec<String>) {
    const NOISE: [&str; 10] = [
        "official",
        "video",
        "audio",
        "lyric",
        "visualizer",
        "visualiser",
        "m/v",
        "4k",
        "hd",
        "hq",
    ];
    let mut out = String::new();
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(len) = rest[open..].find(close) else {
            break;
        };
        let end = open + len + close.len_utf8();
        let inner = rest[open..end].to_lowercase();
        let noisy = inner
            .split(|c: char| !(c.is_alphanumeric() || c == '/'))
            .any(|w| NOISE.iter().any(|n| w == *n || w == format!("{n}s")));
        out.push_str(&rest[..if noisy { open } else { end }]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    let mut title = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // "Artist - Song | Album or channel"
    if let Some((song, _)) = title.split_once(" | ")
        && song.contains(" - ")
    {
        title = song.to_string();
    }
    if let Some((artist, song)) = title.split_once(" - ")
        && !artist.trim().is_empty()
        && !song.trim().is_empty()
    {
        return (song.trim().into(), vec![artist.trim().into()]);
    }
    // Channels: "Artist - Topic" (auto-generated) and "ArtistVEVO".
    let artists = artists
        .into_iter()
        .map(|a| {
            let a = a.strip_suffix(" - Topic").unwrap_or(&a);
            a.strip_suffix("VEVO").unwrap_or(a).trim().to_string()
        })
        .filter(|a| !a.is_empty())
        .collect();
    (title, artists)
}

/// Public page of a song on Spotify or YouTube. Other addresses are not for
/// showing to a room: they may be private or point to local files.
fn song_link(v: &str) -> Option<String> {
    let id = |rest: &str| {
        let id: String = rest
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        (id.len() == 22).then(|| format!("https://open.spotify.com/track/{id}"))
    };
    for start in [
        "https://open.spotify.com/track/",
        "spotify:track:",
        "/com/spotify/track/",
    ] {
        if let Some(rest) = v.strip_prefix(start) {
            return id(rest);
        }
    }
    let url = reqwest::Url::parse(v)
        .ok()
        .filter(|u| u.scheme() == "https")?;
    let youtube = ["www.youtube.com", "music.youtube.com"].contains(&url.host_str()?);
    let video = url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned();
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    (youtube && video.len() == 11 && video.chars().all(plain))
        .then(|| format!("https://www.youtube.com/watch?v={video}"))
}

fn to_track(app: &str, props: &Props) -> Option<Track> {
    let Value::Dict(meta) = &**props.get("Metadata")? else {
        return None;
    };
    let get = |k: &str| {
        meta.iter()
            .find(|(key, _)| matches!(key, Value::Str(s) if s.as_str() == k))
            .map(|(_, v)| v)
    };
    let mut title = get("xesam:title").and_then(text)?;
    let mut artists = get("xesam:artist").map(texts).unwrap_or_default();
    let album = get("xesam:album").and_then(text);
    // With an album it is a catalog song (YouTube Music), whose title is
    // right as it is: "Song - 2011 Remaster" names no artist.
    if is_browser(app) && album.is_none() {
        (title, artists) = clean_video_title(&title, artists);
    }
    let art = get("mpris:artUrl").and_then(text);
    let duration_ms = get("mpris:length")
        .and_then(micros)
        .map(|us| us / 1000)
        .filter(|ms| *ms > 0);
    let spotify = app.to_ascii_lowercase().contains("spotify")
        || ["xesam:url", "mpris:trackid"]
            .iter()
            .filter_map(|k| get(k).and_then(text))
            .any(|v| {
                v.starts_with("spotify:") || v.contains("spotify.com") || v.contains("/spotify/")
            });
    // Player track IDs change between runs; the metadata does not.
    let id = fnv1a64(&[
        title.as_bytes(),
        artists.join("\n").as_bytes(),
        album.as_deref().unwrap_or("").as_bytes(),
        &duration_ms.unwrap_or(0).to_le_bytes(),
    ]);
    let link = ["xesam:url", "mpris:trackid"]
        .iter()
        .filter_map(|k| get(k).and_then(text))
        .find_map(|v| song_link(&v));
    Some(Track {
        link,
        key: TrackKey::new(if spotify { NS_SPOTIFY } else { NS }, format!("{id:016x}")),
        title,
        artists,
        album,
        duration_ms,
        art,
    })
}

/// Follow the player that is playing, a music player before a browser tab.
/// Among equals stay with the current one.
fn choose(players: &[(String, PlaybackStatus)], current: Option<&str>) -> Option<usize> {
    let rank = |(name, st): &(String, PlaybackStatus)| {
        let state = match st {
            PlaybackStatus::Playing => 2,
            PlaybackStatus::Paused => 1,
            PlaybackStatus::Stopped => 0,
        };
        (
            state,
            !is_browser(app_name(name)),
            Some(name.as_str()) == current,
        )
    };
    // First of the best, so that the choice is stable.
    let best = players.iter().map(rank).max()?;
    players.iter().position(|p| rank(p) == best)
}

impl Mpris {
    pub async fn connect() -> Result<Self, PlaybackError> {
        let conn = zbus::Connection::session().await.map_err(bus_error)?;
        Ok(Self::with_connection(conn))
    }

    fn with_connection(conn: zbus::Connection) -> Self {
        Self {
            conn,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn read(&self, name: &str) -> Option<Player> {
        let ask = async {
            let proxy = PropertiesProxy::builder(&self.conn)
                .destination(name.to_string())
                .ok()?
                .path(PATH)
                .ok()?
                .build()
                .await
                .ok()?;
            let t0 = Instant::now();
            let props: Props = proxy
                .get_all(InterfaceName::from_static_str_unchecked(PLAYER))
                .await
                .ok()?;
            let rtt = t0.elapsed();
            Some(Player {
                name: name.to_string(),
                status: status(&props),
                props,
                sampled_at: t0 + rtt / 2,
                uncertainty: rtt / 2,
            })
        };
        tokio::time::timeout(TIMEOUT, ask).await.ok().flatten()
    }

    async fn players(&self) -> Result<Vec<Player>, PlaybackError> {
        let dbus = DBusProxy::new(&self.conn).await.map_err(bus_error)?;
        let mut names: Vec<String> = dbus
            .list_names()
            .await
            .map_err(bus_error)?
            .iter()
            .map(|n| n.to_string())
            // playerctld mirrors the other players.
            .filter(|n| n.starts_with(PREFIX) && app_name(n) != "playerctld")
            .collect();
        names.sort();
        let mut out = Vec::new();
        for n in names {
            out.extend(self.read(&n).await);
        }
        Ok(out)
    }

    async fn call(&self, method: &str, arg: Option<i64>) -> Result<(), PlaybackError> {
        let Some(player) = self.state().player.clone() else {
            return Ok(());
        };
        let proxy = zbus::Proxy::new(&self.conn, player, PATH, PLAYER)
            .await
            .map_err(bus_error)?;
        let send = async {
            match arg {
                Some(a) => proxy.call_method(method, &(a,)).await,
                None => proxy.call_method(method, &()).await,
            }
        };
        tokio::time::timeout(TIMEOUT, send)
            .await
            .map_err(bus_error)?
            .map_err(bus_error)?;
        Ok(())
    }
}

impl State {
    /// Many players refresh the position only about once per second, so a
    /// reading can be old but never ahead: trust the most advanced recent one.
    fn position(&mut self, key: &TrackKey, reported: u64, rate: f64, at: Instant) -> u64 {
        const WINDOW: Duration = Duration::from_secs(3);
        /// Further back than any stale reading: a seek.
        const SEEK_MS: f64 = 1_500.0;
        if self.key.as_ref() != Some(key) {
            self.key = Some(key.clone());
            self.readings.clear();
        }
        let now = |(t, pos): &(Instant, f64)| {
            pos + at.saturating_duration_since(*t).as_secs_f64() * 1000.0 * rate
        };
        let reported = reported as f64;
        self.readings
            .retain(|r| at.saturating_duration_since(r.0) <= WINDOW && now(r) - reported < SEEK_MS);
        self.readings.push((at, reported));
        self.readings.iter().map(now).fold(reported, f64::max) as u64
    }
}

#[async_trait]
impl PlaybackProvider for Mpris {
    async fn current(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        let mut players = self.players().await?;
        let list: Vec<_> = players.iter().map(|p| (p.name.clone(), p.status)).collect();
        let mut st = self.state();
        st.sequence += 1;
        let chosen = choose(&list, st.player.as_deref()).map(|i| players.swap_remove(i));
        st.player = chosen.as_ref().map(|p| p.name.clone());
        let mut snap = PlaybackSnapshot {
            track: None,
            status: PlaybackStatus::Stopped,
            position_ms: 0,
            rate: 1.0,
            sampled_at: Instant::now(),
            uncertainty_ms: 0,
            source_id: "mpris:none".into(),
            generation: 0,
            sequence: st.sequence,
        };
        let Some(p) = chosen else {
            return Ok(snap);
        };
        let app = app_name(&p.name);
        let Some(track) = to_track(app, &p.props).filter(|_| p.status != PlaybackStatus::Stopped)
        else {
            return Ok(snap);
        };
        let reported = p.props.get("Position").and_then(|v| micros(v)).unwrap_or(0) / 1000;
        snap.status = p.status;
        if let Some(Value::F64(r)) = p.props.get("Rate").map(|v| &**v)
            && (0.25..=4.0).contains(r)
        {
            snap.rate = *r as f32;
        }
        snap.position_ms = if p.status == PlaybackStatus::Playing {
            st.position(&track.key, reported, f64::from(snap.rate), p.sampled_at)
        } else {
            st.readings.clear();
            reported
        };
        snap.track = Some(track);
        snap.sampled_at = p.sampled_at;
        snap.uncertainty_ms = p.uncertainty.as_millis() as u64;
        snap.source_id = format!("mpris:{app}");
        Ok(snap)
    }

    /// MPRIS has no portable view of what comes next.
    async fn queue(&self) -> Result<QueueSnapshot, PlaybackError> {
        Ok(QueueSnapshot::default())
    }

    async fn control(&self, cmd: &PlayerCommand) -> Result<(), PlaybackError> {
        match cmd {
            PlayerCommand::TogglePause => self.call("PlayPause", None).await,
            PlayerCommand::Pause => self.call("Pause", None).await,
            PlayerCommand::Next => self.call("Next", None).await,
            PlayerCommand::Previous => self.call("Previous", None).await,
            PlayerCommand::SeekBy(ms) => self.call("Seek", Some(ms * 1000)).await,
            _ => Ok(()),
        }
    }
}

/// Lyrics for MPRIS tracks that look like songs: with an artist and of song
/// length, so titles of films and private videos are never looked up online.
/// Spotify tracks need the same permission as in Spotify mode.
pub struct SongsOnly {
    pub inner: Arc<dyn LyricsProvider>,
    pub spotify_authorized: bool,
    /// Lyrics the user picked count for anything that plays.
    pub picked: Option<Arc<Lrclib>>,
}

impl SongsOnly {
    fn allowed(&self, t: &Track) -> bool {
        (self.spotify_authorized || t.key.namespace != NS_SPOTIFY)
            && (self.picked.as_ref().is_some_and(|l| l.has_choice(t))
                || !t.artists.is_empty() && t.duration_ms.is_some_and(|d| d <= MAX_SONG_MS))
    }
}

#[async_trait]
impl LyricsProvider for SongsOnly {
    async fn revision(&self, track: &Track) -> Option<String> {
        if !self.allowed(track) {
            return Some("none".into());
        }
        self.inner.revision(track).await
    }
    async fn lyrics(&self, track: &Track) -> Result<TimedLyrics, LyricsError> {
        if !self.allowed(track) {
            return Err(LyricsError::NotFound);
        }
        self.inner.lyrics(track).await
    }
}

/// A private D-Bus daemon that ends with the value (`None`: not installed).
#[cfg(test)]
pub(crate) struct TestBus {
    pub address: String,
    daemon: std::process::Child,
}

#[cfg(test)]
impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

#[cfg(test)]
pub(crate) fn test_bus() -> Option<TestBus> {
    use std::io::BufRead;
    let mut daemon = std::process::Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let mut address = String::new();
    std::io::BufReader::new(daemon.stdout.take()?)
        .read_line(&mut address)
        .ok()?;
    Some(TestBus {
        address: address.trim().to_string(),
        daemon,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use zbus::zvariant::ObjectPath;

    #[test]
    fn video_titles_are_cleaned() {
        let c = |t: &str, a: &str| {
            let (t, a) = clean_video_title(t, vec![a.into()]);
            (t, a.join(","))
        };
        let is = |t: &str, a: &str| (t.to_string(), a.to_string());
        assert_eq!(
            c(
                "Test Band - Night Drive (Official Video) [4K]",
                "TestBandVEVO"
            ),
            is("Night Drive", "Test Band")
        );
        assert_eq!(
            c("Night Drive", "Test Band - Topic"),
            is("Night Drive", "Test Band")
        );
        assert_eq!(
            c("Test Band - Night Drive | Roads", "Some Label"),
            is("Night Drive", "Test Band")
        );
        assert_eq!(c("Night Drive", "TestVEVO"), is("Night Drive", "Test"));
        // Parts of the real title stay.
        assert_eq!(c("Night Drive (Live)", "X"), is("Night Drive (Live)", "X"));
        assert_eq!(c("Night (Videotape)", "X"), is("Night (Videotape)", "X"));
        assert_eq!(c("Broken (paren", "X"), is("Broken (paren", "X"));
        assert_eq!(c("夜 (Official) の街", "X"), is("夜 の街", "X"));
    }

    #[test]
    fn follows_the_playing_player_and_stays_with_it() {
        use PlaybackStatus::*;
        let p = |v: &[(&str, PlaybackStatus)]| {
            v.iter()
                .map(|(n, s)| (n.to_string(), *s))
                .collect::<Vec<_>>()
        };
        assert_eq!(choose(&[], None), None);
        assert_eq!(
            choose(&p(&[("a", Paused), ("b", Playing)]), Some("a")),
            Some(1)
        );
        assert_eq!(
            choose(&p(&[("a", Playing), ("b", Playing)]), Some("b")),
            Some(1)
        );
        assert_eq!(choose(&p(&[("a", Playing), ("b", Playing)]), None), Some(0));
        assert_eq!(
            choose(&p(&[("a", Paused), ("b", Paused)]), Some("b")),
            Some(1)
        );
        assert_eq!(choose(&p(&[("a", Stopped), ("b", Paused)]), None), Some(1));
        let tab = "org.mpris.MediaPlayer2.chromium.instance1";
        assert_eq!(
            choose(&p(&[(tab, Playing), ("vlc", Playing)]), Some(tab)),
            Some(1)
        );
        assert_eq!(
            choose(&p(&[(tab, Playing), ("vlc", Paused)]), None),
            Some(0)
        );
        assert_eq!(
            app_name("org.mpris.MediaPlayer2.chromium.instance12"),
            "chromium"
        );
        assert_eq!(app_name("org.mpris.MediaPlayer2.vlc"), "vlc");
    }

    #[test]
    fn coarse_positions_become_smooth() {
        let (mut s, k, t) = (State::default(), TrackKey::new(NS, "x"), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        // A player that refreshes once per second, polled every 210 ms.
        let mut worst = 0;
        for ms in (0..20_000).step_by(210) {
            let p = s.position(&k, 60_000 + ms / 1000 * 1000, 1.0, at(ms));
            assert!(p <= 60_000 + ms, "never ahead");
            if ms > 3_000 {
                worst = worst.max(60_000 + ms - p);
            }
        }
        assert!(worst <= 100, "{worst} ms behind");
        // Seeking either way is followed at once.
        assert_eq!(s.position(&k, 10_000, 1.0, at(20_000)), 10_000);
        assert_eq!(s.position(&k, 90_000, 1.0, at(20_200)), 90_000);
        // A short stall is forgotten after the window.
        assert_eq!(s.position(&k, 93_000, 1.0, at(24_000)), 93_000);
        // Another track starts fresh.
        assert_eq!(
            s.position(&TrackKey::new(NS, "y"), 92_500, 1.0, at(24_100)),
            92_500
        );
    }

    struct Fake {
        calls: Arc<AtomicU32>,
        seek: Arc<AtomicI64>,
        url: &'static str,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Fake {
        fn play_pause(&self) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
        fn next(&self) {
            self.calls.fetch_add(10, Ordering::SeqCst);
        }
        fn pause(&self) {
            self.calls.fetch_add(100, Ordering::SeqCst);
        }
        fn seek(&self, offset: i64) {
            self.seek.store(offset, Ordering::SeqCst);
        }
        #[zbus(property)]
        fn playback_status(&self) -> String {
            "Playing".into()
        }
        #[zbus(property)]
        fn position(&self) -> i64 {
            12_345_000
        }
        #[zbus(property)]
        fn rate(&self) -> f64 {
            1.0
        }
        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, Value<'static>> {
            let path = ObjectPath::try_from("/t/1").unwrap();
            HashMap::from([
                ("mpris:trackid".to_string(), Value::from(path)),
                ("mpris:length".to_string(), Value::from(200_000_000_i64)),
                ("xesam:title".to_string(), Value::from("Night Drive")),
                ("xesam:artist".to_string(), Value::from(vec!["Test Band"])),
                ("xesam:url".to_string(), Value::from(self.url)),
                (
                    "mpris:artUrl".to_string(),
                    Value::from("file:///tmp/cover.png"),
                ),
            ])
        }
    }

    /// Real D-Bus round trip on a private bus (skipped without dbus-daemon).
    #[tokio::test(flavor = "multi_thread")]
    async fn reads_and_controls_a_player_over_dbus() {
        let Some(bus) = test_bus() else {
            eprintln!("skipped: no dbus-daemon");
            return;
        };
        let connect = || zbus::connection::Builder::address(bus.address.as_str()).unwrap();
        let mpris = Mpris::with_connection(connect().build().await.unwrap());

        let none = mpris.current().await.unwrap();
        assert!(none.track.is_none() && none.source_id == "mpris:none");
        mpris.control(&PlayerCommand::Next).await.unwrap(); // no player: ignored

        let (calls, seek) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicI64::new(0)));
        let fake = |url| Fake {
            calls: calls.clone(),
            seek: seek.clone(),
            url,
        };
        let player = connect()
            .name("org.mpris.MediaPlayer2.testplayer")
            .unwrap()
            .serve_at(PATH, fake("file:///x.ogg"))
            .unwrap()
            .build()
            .await
            .unwrap();
        let s = mpris.current().await.unwrap();
        let t = s.track.unwrap();
        assert_eq!(
            (t.title.as_str(), t.artist_line()),
            ("Night Drive", "Test Band".into())
        );
        assert_eq!((t.duration_ms, s.position_ms), (Some(200_000), 12_345));
        assert_eq!(
            (s.status, s.source_id.as_str()),
            (PlaybackStatus::Playing, "mpris:testplayer")
        );
        assert_eq!(t.key.namespace, NS);
        mpris.control(&PlayerCommand::TogglePause).await.unwrap();
        mpris.control(&PlayerCommand::Next).await.unwrap();
        mpris.control(&PlayerCommand::SeekBy(-5_000)).await.unwrap();
        mpris.control(&PlayerCommand::Pause).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 111);
        assert_eq!(t.art.as_deref(), Some("file:///tmp/cover.png"));
        assert_eq!(seek.load(Ordering::SeqCst), -5_000_000);
        drop(player);

        // Spotify tracks follow Spotify's policy whatever the player's name.
        let _spotify = connect()
            .name("org.mpris.MediaPlayer2.other")
            .unwrap()
            .serve_at(PATH, fake("spotify:track:x"))
            .unwrap()
            .build()
            .await
            .unwrap();
        let t = loop {
            let s = mpris.current().await.unwrap();
            if s.source_id == "mpris:other" {
                break s.track.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let songs = |spotify_authorized| SongsOnly {
            inner: Arc::new(crate::provider::NoLyrics),
            spotify_authorized,
            picked: None,
        };
        assert!(!songs(false).allowed(&t) && songs(true).allowed(&t));
        let film = Track {
            duration_ms: Some(2 * 3_600_000),
            ..t
        };
        assert!(!songs(true).allowed(&film));
    }
}
