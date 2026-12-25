//! Album covers and their colours. Covers are kept in memory only.

use spotvisual_core::Track;
use spotvisual_core::timeline::Palette;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Spotify's image servers: the only ones contacted. Players can report any
/// address as their cover.
const SPOTIFY_IMAGES: &str = "https://i.scdn.co/";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 6_000;
/// Large enough for the screen; bigger covers are scaled down.
const SHOWN_SIDE: u32 = 800;
/// Enough pixels for the main colours.
const SAMPLE_SIDE: u32 = 64;

/// Whether a cover comes from Spotify, which wants it shown whole and as it is.
pub fn is_spotifys(art: &str) -> bool {
    art.starts_with(SPOTIFY_IMAGES)
}

/// A decoded album cover.
#[derive(Clone)]
pub struct Cover {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Palettes in its colours.
    pub palettes: Option<Vec<Palette>>,
}

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cover({}x{})", self.width, self.height)
    }
}

/// Cover image next to an audio file, if there is one.
pub fn beside(audio: &Path) -> Option<PathBuf> {
    let dir = audio.parent()?;
    ["cover", "folder", "front"]
        .iter()
        .flat_map(|n| ["jpg", "jpeg", "png"].map(|e| dir.join(format!("{n}.{e}"))))
        .find(|p| p.is_file())
}

fn local_path(art: &str) -> Option<PathBuf> {
    if let Some(p) = Some(Path::new(art)).filter(|p| p.is_absolute()) {
        return Some(p.to_path_buf());
    }
    reqwest::Url::parse(art)
        .ok()
        .filter(|u| u.scheme() == "file")?
        .to_file_path()
        .ok()
}

fn read_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= MAX_BYTES)
        .then(|| std::fs::read(path).ok())
        .flatten()
}

fn decode(bytes: &[u8]) -> Option<Cover> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut full = reader.decode().ok()?;
    let small = full.thumbnail(SAMPLE_SIDE, SAMPLE_SIDE);
    let pixels: Vec<[u8; 3]> = small.to_rgb8().pixels().map(|p| p.0).collect();
    if full.width().max(full.height()) > SHOWN_SIDE {
        full = full.thumbnail(SHOWN_SIDE, SHOWN_SIDE);
    }
    Some(Cover {
        width: full.width(),
        height: full.height(),
        rgba: full.into_rgba8().into_raw(),
        palettes: spotvisual_core::cover::palettes(&pixels),
    })
}

pub struct Covers {
    http: reqwest::Client,
    images: String,
}

impl Default for Covers {
    fn default() -> Self {
        Self::new(SPOTIFY_IMAGES)
    }
}

impl Covers {
    fn new(images: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("SpotVisual/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client"),
            images: images.into(),
        }
    }

    async fn download(&self, url: &str) -> Option<Vec<u8>> {
        let mut resp = self.http.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            out.extend_from_slice(&chunk);
            if out.len() as u64 > MAX_BYTES {
                return None;
            }
        }
        Some(out)
    }

    /// The track's cover, or `None` without a readable one.
    pub async fn load(&self, track: &Track) -> Option<Cover> {
        let art = track.art.as_deref()?;
        let bytes = if art.starts_with(&self.images) {
            self.download(art).await?
        } else {
            let path = local_path(art)?;
            tokio::task::spawn_blocking(move || read_file(&path))
                .await
                .ok()??
        };
        tokio::task::spawn_blocking(move || decode(&bytes))
            .await
            .ok()?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::TrackKey;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn track(art: String) -> Track {
        Track {
            key: TrackKey::new("t", "1"),
            title: "T".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            art: Some(art),
            link: None,
        }
    }

    fn png() -> Vec<u8> {
        let img = image::RgbImage::from_fn(90, 90, |x, _| {
            image::Rgb(if x < 60 {
                [16, 48, 192]
            } else {
                [240, 128, 32]
            })
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[tokio::test]
    async fn reads_files_and_only_spotifys_servers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cover.png");
        std::fs::write(&file, png()).unwrap();
        assert_eq!(beside(&dir.path().join("song.flac")), Some(file.clone()));
        let covers = Covers::default();
        let url = reqwest::Url::from_file_path(&file).unwrap().to_string();
        let from_file = covers.load(&track(url)).await.unwrap();
        assert_eq!((from_file.width, from_file.height), (90, 90));
        assert_eq!(from_file.rgba.len(), 90 * 90 * 4);
        let from_file = from_file.palettes;
        assert_eq!(from_file.as_ref().unwrap()[0].background.0, [16, 48, 192]);

        let server = MockServer::start().await;
        Mock::given(path("/image/a"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png()))
            .expect(1)
            .mount(&server)
            .await;
        let url = format!("{}/image/a", server.uri());
        assert!(covers.load(&track(url.clone())).await.is_none());
        let spotify = Covers::new(&format!("{}/", server.uri()));
        let loaded = spotify.load(&track(url)).await.unwrap();
        assert_eq!(loaded.palettes, from_file);
        std::fs::write(&file, b"not an image").unwrap();
        let broken = track(file.display().to_string());
        assert!(covers.load(&broken).await.is_none());
    }
}
