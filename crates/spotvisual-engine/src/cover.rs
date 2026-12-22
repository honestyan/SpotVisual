//! Album cover colours. The cover is read into memory, reduced to a few
//! palettes and dropped: it is never shown or stored.

use spotvisual_core::Track;
use spotvisual_core::timeline::Palette;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Spotify's image servers: the only ones contacted. Players can report any
/// address as their cover.
const SPOTIFY_IMAGES: &str = "https://i.scdn.co/";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 6_000;
/// Enough pixels for the main colours.
const SAMPLE_SIDE: u32 = 64;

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

fn colours(bytes: &[u8]) -> Option<Vec<Palette>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let small = reader.decode().ok()?.thumbnail(SAMPLE_SIDE, SAMPLE_SIDE);
    let pixels: Vec<[u8; 3]> = small.to_rgb8().pixels().map(|p| p.0).collect();
    spotvisual_core::cover::palettes(&pixels)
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

    /// Palettes in the colours of the track's cover, or `None` without one.
    pub async fn palettes(&self, track: &Track) -> Option<Vec<Palette>> {
        let art = track.art.as_deref()?;
        let bytes = if art.starts_with(&self.images) {
            self.download(art).await?
        } else {
            let path = local_path(art)?;
            tokio::task::spawn_blocking(move || read_file(&path))
                .await
                .ok()??
        };
        tokio::task::spawn_blocking(move || colours(&bytes))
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
        let url = format!("file://{}", file.display());
        let from_file = covers.palettes(&track(url)).await.unwrap();
        assert_eq!(from_file[0].background.0, [16, 48, 192]);

        let server = MockServer::start().await;
        Mock::given(path("/image/a"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png()))
            .expect(1)
            .mount(&server)
            .await;
        let url = format!("{}/image/a", server.uri());
        assert!(covers.palettes(&track(url.clone())).await.is_none());
        let spotify = Covers::new(&format!("{}/", server.uri()));
        assert_eq!(spotify.palettes(&track(url)).await, Some(from_file));
        std::fs::write(&file, b"not an image").unwrap();
        let broken = track(file.display().to_string());
        assert!(covers.palettes(&broken).await.is_none());
    }
}
