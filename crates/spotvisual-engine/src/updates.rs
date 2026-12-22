//! Asks GitHub for the newest release. Sends nothing about the user or the
//! installed version.

use serde::Deserialize;
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://api.github.com";
const LATEST: &str = "/repos/honestyan/SpotVisual/releases/latest";
pub const RELEASES_URL: &str = "https://github.com/honestyan/SpotVisual/releases/latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

fn parts(version: &str) -> Option<[u64; 3]> {
    let mut it = version
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok());
    let v = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(v)
}

/// The newest release if it is newer than `current`.
pub async fn newer_than(current: &str, base: &str) -> Result<Option<String>, reqwest::Error> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("SpotVisual")
        .build()?;
    let release: Release = http
        .get(format!("{base}{LATEST}"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    // Unusual tags (pre-releases) are ignored.
    let newer = matches!((parts(&release.tag_name), parts(current)), (Some(n), Some(c)) if n > c);
    Ok(newer.then(|| release.tag_name.trim_start_matches('v').to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn only_a_newer_release_is_reported() {
        let server = MockServer::start().await;
        Mock::given(path(LATEST))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"tag_name": "v0.10.0"})),
            )
            .mount(&server)
            .await;
        let ask = |current: &'static str| {
            let base = server.uri();
            async move { newer_than(current, &base).await.unwrap() }
        };
        assert_eq!(ask("0.9.3").await.as_deref(), Some("0.10.0"));
        assert_eq!(ask("0.10.0").await, None);
        assert_eq!(ask("1.0.0").await, None);
        assert_eq!(ask("dev").await, None);
        assert_eq!(parts("v1.2.3-rc1"), None);
        assert!(newer_than("0.1.0", "http://127.0.0.1:1").await.is_err());
    }
}
