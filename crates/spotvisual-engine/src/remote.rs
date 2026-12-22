//! Phone remote: a small web page on the local network with playback and style
//! buttons. Off unless the user turns it on. The address holds a random token
//! that changes with every start of the app; without it there is no answer but
//! "not found". Plain HTTP: people who can read the network traffic can read
//! the song title and press the buttons, but nothing else is reachable.

use crate::spotify::{ct_eq, random_b64};
use serde::Serialize;
use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const PAGE: &str = include_str!("remote.html");
const MAX_HEAD: usize = 4_096;
const MAX_CONNECTIONS: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCommand {
    PlayPause,
    Next,
    Previous,
    Back,
    Forward,
    Style,
    Colours,
    Party,
    SleepTimer,
}

impl RemoteCommand {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "play" => Self::PlayPause,
            "next" => Self::Next,
            "previous" => Self::Previous,
            "back" => Self::Back,
            "forward" => Self::Forward,
            "style" => Self::Style,
            "colours" => Self::Colours,
            "party" => Self::Party,
            "sleep" => Self::SleepTimer,
            _ => return None,
        })
    }
}

/// What the page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemoteState {
    pub title: String,
    pub artists: String,
    pub next: String,
    pub playing: bool,
    pub style: String,
    pub colours: String,
    pub party: bool,
    pub sleep: String,
}

/// The renderer's end of a running remote.
pub struct Remote {
    /// Address with the token, for the QR code.
    pub url: String,
    pub commands: Receiver<RemoteCommand>,
    pub state: Arc<Mutex<RemoteState>>,
}

/// This computer's address on the local network.
fn lan_address() -> io::Result<Ipv4Addr> {
    // Connecting a UDP socket sends nothing; it only picks the interface.
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
    match s.local_addr()?.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => Ok(ip),
        _ => Err(io::Error::other(
            "this computer is not on a private network",
        )),
    }
}

/// Serve the remote on the local network until `cancel`. Uses `port`, or a
/// free one when it is taken.
pub async fn start(port: u16, cancel: CancellationToken) -> io::Result<Remote> {
    serve(lan_address()?, port, cancel).await
}

async fn serve(ip: Ipv4Addr, port: u16, cancel: CancellationToken) -> io::Result<Remote> {
    static TOKEN: OnceLock<String> = OnceLock::new();
    let token = match TOKEN.get() {
        Some(t) => t,
        None => {
            let t = random_b64(12).map_err(io::Error::other)?;
            TOKEN.get_or_init(|| t)
        }
    };
    let listener = match TcpListener::bind((ip, port)).await {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => TcpListener::bind((ip, 0)).await?,
        other => other?,
    };
    let url = format!("http://{}/{token}/", listener.local_addr()?);
    let state = Arc::new(Mutex::new(RemoteState::default()));
    let (tx, commands) = std::sync::mpsc::channel();
    let shown = state.clone();
    tokio::spawn(async move {
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        loop {
            let sock = tokio::select! {
                () = cancel.cancelled() => break,
                r = listener.accept() => match r {
                    Ok((s, _)) => s,
                    Err(e) => {
                        tracing::warn!("phone remote: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue; // too many at once: drop this one
            };
            let (tx, shown) = (tx.clone(), shown.clone());
            tokio::spawn(async move {
                let _ = tokio::time::timeout(TIMEOUT, answer(sock, token, &tx, &shown)).await;
                drop(slot);
            });
        }
    });
    Ok(Remote {
        url,
        commands,
        state,
    })
}

async fn answer(
    mut sock: TcpStream,
    token: &str,
    commands: &Sender<RemoteCommand>,
    state: &Mutex<RemoteState>,
) -> io::Result<()> {
    let mut buf = vec![0u8; MAX_HEAD];
    let mut len = 0;
    while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
        if len == buf.len() {
            return Ok(()); // no browser sends this much
        }
        match sock.read(&mut buf[len..]).await? {
            0 => return Ok(()),
            n => len += n,
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let (status, kind, body) = respond(&head, token, commands, state);
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; \
         script-src 'unsafe-inline'; connect-src 'self'\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(reply.as_bytes()).await?;
    sock.shutdown().await
}

fn respond(
    head: &str,
    token: &str,
    commands: &Sender<RemoteCommand>,
    state: &Mutex<RemoteState>,
) -> (&'static str, &'static str, String) {
    let not_found = ("404 Not Found", "text/plain", "Not found".to_string());
    let mut words = head.lines().next().unwrap_or("").split(' ');
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    if !ct_eq(parts.next().unwrap_or(""), token) {
        return not_found;
    }
    match (method, parts.next().unwrap_or("")) {
        ("GET", "") => ("200 OK", "text/html", PAGE.into()),
        ("GET", "state") => {
            let s = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let json = serde_json::to_string(&s).unwrap_or_default();
            ("200 OK", "application/json", json)
        }
        ("POST", action) => match action.strip_prefix("do/").and_then(RemoteCommand::parse) {
            Some(c) => {
                let _ = commands.send(c);
                ("200 OK", "text/plain", "ok".into())
            }
            None => not_found,
        },
        _ => not_found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(url: &reqwest::Url, method: &str, path: &str) -> (u16, String) {
        let r = reqwest::Client::new()
            .request(method.parse().unwrap(), url.join(path).unwrap())
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    #[tokio::test]
    async fn only_the_address_with_the_token_answers() {
        let cancel = CancellationToken::new();
        let r = serve(Ipv4Addr::LOCALHOST, 0, cancel.clone()).await.unwrap();
        let url = reqwest::Url::parse(&r.url).unwrap();
        assert!(url.path().len() >= 18, "{url}");

        let (status, page) = ask(&url, "GET", "").await;
        assert_eq!(status, 200);
        assert!(page.contains("SpotVisual"));
        r.state.lock().unwrap().title = "<b>Song</b>".into();
        let (_, json) = ask(&url, "GET", "state").await;
        assert!(json.contains("<b>Song</b>"), "{json}");

        assert_eq!(ask(&url, "POST", "do/next").await.0, 200);
        assert_eq!(r.commands.try_recv(), Ok(RemoteCommand::Next));
        // A link or an image on another page can only send a GET.
        for (method, path) in [
            ("GET", "do/next"),
            ("POST", "do/quit"),
            ("GET", "/"),
            ("POST", "/do/next"),
            ("POST", "/AAAAAAAAAAAAAAAA/do/next"),
        ] {
            assert_eq!(ask(&url, method, path).await.0, 404, "{method} {path}");
        }
        assert!(r.commands.try_recv().is_err());

        // A taken port is not a reason to fail.
        let port = url.port().unwrap();
        let other = serve(Ipv4Addr::LOCALHOST, port, cancel.clone())
            .await
            .unwrap();
        assert_ne!(other.url, r.url);
        cancel.cancel();
    }

    #[tokio::test]
    async fn oversized_requests_are_dropped() {
        let cancel = CancellationToken::new();
        let r = serve(Ipv4Addr::LOCALHOST, 0, cancel.clone()).await.unwrap();
        let url = reqwest::Url::parse(&r.url).unwrap();
        let addr = ("127.0.0.1", url.port().unwrap());
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _ = s.write_all(&vec![b'a'; MAX_HEAD * 2]).await;
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        assert!(out.is_empty());
        cancel.cancel();
    }
}
