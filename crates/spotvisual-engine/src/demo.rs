//! Offline demo content: original lyrics (from `tests/fixtures`) and original
//! synthesized rhythmic PCM. No network, credentials or copyrighted material.

use crate::local::{AudioSpec, LyricsSpec, PlayerTrack};
use spotvisual_core::{Track, TrackKey};
use std::time::Duration;

struct DemoSong {
    id: &'static str,
    title: &'static str,
    bpm: f32,
    root_hz: f32,
    lyrics: Option<(&'static str, &'static str)>,
}

const SONGS: [DemoSong; 4] = [
    DemoSong {
        id: "city-lights",
        title: "City Lights",
        bpm: 112.0,
        root_hz: 55.0,
        lyrics: Some((
            "lrc",
            include_str!("../../../tests/fixtures/city-lights.lrc"),
        )),
    },
    DemoSong {
        id: "paper-planes",
        title: "Paper Planes",
        bpm: 96.0,
        root_hz: 49.0,
        lyrics: Some((
            "json",
            include_str!("../../../tests/fixtures/paper-planes.json"),
        )),
    },
    DemoSong {
        id: "static-bloom",
        title: "Static Bloom",
        bpm: 124.0,
        root_hz: 58.27,
        lyrics: Some((
            "lrc",
            include_str!("../../../tests/fixtures/static-bloom.lrc"),
        )),
    },
    DemoSong {
        id: "night-drive",
        title: "Night Drive (Instrumental)",
        bpm: 100.0,
        root_hz: 43.65,
        lyrics: Some((
            "json",
            include_str!("../../../tests/fixtures/night-drive.json"),
        )),
    },
];

/// Demo playlist; every track lasts `track_len` (configurable for quick demos).
pub fn demo_tracks(track_len: Duration) -> Vec<PlayerTrack> {
    SONGS
        .iter()
        .enumerate()
        .map(|(i, s)| PlayerTrack {
            track: Track {
                key: TrackKey::new("demo", s.id),
                title: s.title.into(),
                artists: vec!["SpotVisual Demo Band".into()],
                album: Some("See the Sound".into()),
                duration_ms: Some(track_len.as_millis() as u64),
                art: None,
                link: None,
            },
            audio: AudioSpec::Synth {
                bpm: s.bpm,
                root_hz: s.root_hz,
                seed: i as u32 + 1,
            },
            lyrics: s
                .lyrics
                .map_or(LyricsSpec::None, |(ext, content)| LyricsSpec::Embedded {
                    ext,
                    content,
                }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalLyrics;
    use crate::provider::LyricsProvider;

    #[tokio::test]
    async fn all_fixtures_parse() {
        let tracks = demo_tracks(Duration::from_secs(36));
        let lyr = LocalLyrics::new(&tracks);
        let mut with_words = 0;
        for t in &tracks {
            let l = lyr.lyrics(&t.track).await.unwrap();
            if t.track.key.id == "night-drive" {
                assert!(l.instrumental);
            } else {
                assert!(l.lines.len() >= 8, "{}", t.track.title);
                with_words += 1;
            }
        }
        assert_eq!(with_words, 3);
    }

    #[tokio::test]
    async fn demo_frames_progress_through_the_song() {
        use spotvisual_core::compose::{ComposeOptions, Viewport, compose};
        use spotvisual_core::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};
        let tracks = demo_tracks(Duration::from_secs(36));
        let lyr = LocalLyrics::new(&tracks);
        let l = lyr.lyrics(&tracks[0].track).await.unwrap();
        let tl = ProceduralPlanner
            .plan(&tracks[0].track, Some(&l), &PlannerConfig::default())
            .unwrap();
        let vp = Viewport {
            width: 1280.0,
            height: 720.0,
        };
        let words: Vec<String> = (0..36)
            .map(|s| {
                let f = compose(&tl, s * 1000, vp, ComposeOptions::default());
                format!(
                    "{}:{:?}:{}",
                    s,
                    f.effect,
                    f.texts
                        .iter()
                        .map(|t| t.spans.iter().map(|s| s.text).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("|")
                )
            })
            .collect();
        eprintln!("{}", words.join("\n"));
        let distinct: std::collections::HashSet<_> =
            words.iter().map(|w| w.split_once(':').unwrap().1).collect();
        assert!(
            distinct.len() > 15,
            "frames must change as the song progresses"
        );
    }

    /// The first demo song is what a new user sees, so it must exercise the
    /// shared-canvas choreography on a multi-monitor setup.
    #[tokio::test]
    async fn first_demo_song_crosses_screens() {
        use spotvisual_core::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};
        let tracks = demo_tracks(Duration::from_secs(36));
        let l = LocalLyrics::new(&tracks)
            .lyrics(&tracks[0].track)
            .await
            .unwrap();
        let tl = ProceduralPlanner
            .plan(&tracks[0].track, Some(&l), &PlannerConfig::default())
            .unwrap();
        let cross: Vec<_> = tl
            .scenes
            .iter()
            .filter(|s| s.effect.is_cross_screen())
            .map(|s| (s.start_ms, s.effect))
            .collect();
        assert!(!cross.is_empty(), "no cross-screen scene in the first song");
        assert!(
            cross[0].0 < 36_000,
            "crossing after the demo ends: {cross:?}"
        );
    }
}
