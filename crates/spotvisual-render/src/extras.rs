//! Party mode's next song and QR code, and the phone remote on this side.

use crate::{CamQ, EngineLink, Link, OverlayText, Playback, Settings, Stages, visual_image};
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::sprite::Anchor;
use spotvisual_engine::remote::{RemoteCommand, RemoteState};
use std::time::{Duration, Instant};

/// The QR code of a stage; hidden without anything to point to.
#[derive(Component)]
pub(crate) struct QrSprite;

/// `text` as a QR code with its white margin, one pixel per module.
fn qr_image(text: &str) -> Option<Image> {
    const MARGIN: i32 = 4;
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let side = code.size() + 2 * MARGIN;
    let mut rgba = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let v = if code.get_module(x - MARGIN, y - MARGIN) {
                0
            } else {
                255
            };
            rgba.extend([v, v, v, 255]);
        }
    }
    let mut image = visual_image(side as u32, side as u32, rgba);
    image.sampler = ImageSampler::nearest();
    Some(image)
}

/// Address of the phone remote, when it is on.
pub(crate) fn remote_url(link: &EngineLink) -> Option<&str> {
    link.remote.as_ref().map(|r| r.url.as_str())
}

/// Turn buttons on the phone into the keys they stand for, and tell the phone
/// what is on.
pub(crate) fn remote_input(
    link: Res<Link>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    pb: Res<Playback>,
    settings: Res<Settings>,
    mut told: Local<Option<Instant>>,
) {
    let Ok(link) = link.0.try_lock() else { return };
    let Some(remote) = &link.remote else { return };
    for c in remote.commands.try_iter() {
        if settings.tap.is_some() || settings.search.is_some() || settings.publish.is_some() {
            continue; // the keys have other meanings then
        }
        let key = match c {
            RemoteCommand::PlayPause => KeyCode::Space,
            RemoteCommand::Next => KeyCode::KeyN,
            RemoteCommand::Previous => KeyCode::KeyP,
            RemoteCommand::Back => KeyCode::BracketLeft,
            RemoteCommand::Forward => KeyCode::BracketRight,
            RemoteCommand::Style => KeyCode::KeyV,
            RemoteCommand::Colours => KeyCode::KeyC,
            RemoteCommand::Party => KeyCode::KeyB,
            RemoteCommand::SleepTimer => KeyCode::KeyT,
        };
        keys.press(key);
        keys.release(key); // stays "just pressed" for this frame
    }
    if told.is_some_and(|t| t.elapsed() < Duration::from_millis(200)) {
        return;
    }
    *told = Some(Instant::now());
    let style = settings.effective().0;
    let track = pb.clock.track();
    let next = pb.queue.tracks.first();
    let state = RemoteState {
        title: track.map(|t| t.title.clone()).unwrap_or_default(),
        artists: track.map(|t| t.artist_line()).unwrap_or_default(),
        next: next.map(song_name).unwrap_or_default(),
        playing: pb.clock.is_playing(),
        style: style.preset.label().into(),
        colours: style.theme.label().into(),
        party: settings.party,
        sleep: match settings.timer.ends {
            None => "Off".into(),
            Some(e) => {
                let left = e.saturating_duration_since(Instant::now()).as_secs();
                format!("{} min", left.div_ceil(60))
            }
        },
    };
    if let Ok(mut s) = remote.state.try_lock() {
        *s = state;
    }
}

fn song_name(t: &spotvisual_core::Track) -> String {
    match t.artist_line() {
        a if a.is_empty() => t.title.clone(),
        a => format!("{} — {a}", t.title),
    }
}

/// Place the next song and the QR code in the lower corners of each display.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub(crate) fn party_corners(
    pb: Res<Playback>,
    settings: Res<Settings>,
    link: Res<Link>,
    st: Res<Stages>,
    windows: Query<&Window>,
    mut cams: CamQ,
    mut notes: Query<
        (&mut Text2d, &mut Transform, &mut Visibility),
        (With<OverlayText>, Without<QrSprite>, Without<Camera>),
    >,
    mut codes: Query<
        (&mut Sprite, &mut Transform, &mut Visibility),
        (With<QrSprite>, Without<OverlayText>, Without<Camera>),
    >,
    mut images: ResMut<Assets<Image>>,
    mut made: Local<(String, Handle<Image>)>,
) {
    let next = pb
        .queue
        .tracks
        .first()
        .filter(|_| settings.party)
        .map(|t| format!("Next: {}", song_name(t)));
    let address = if settings.remote_code {
        let link = link.0.try_lock().ok();
        link.and_then(|l| remote_url(&l).map(String::from))
            .or_else(|| Some(made.0.clone()))
    } else if settings.party && settings.tap.is_none() {
        pb.clock.track().and_then(|t| t.link.clone())
    } else {
        None
    };
    if let Some(a) = address.as_ref().filter(|a| **a != made.0)
        && let Some(image) = qr_image(a)
    {
        *made = (a.clone(), images.add(image));
    }
    for (i, s) in st.stages.iter().enumerate() {
        let (Ok(w), Ok((_, cam, proj))) = (windows.get(s.window), cams.get_mut(s.camera)) else {
            continue;
        };
        let scale = match proj.as_ref() {
            Projection::Orthographic(o) => o.scale,
            _ => 1.0,
        };
        let (half_w, half_h) = (w.width() / 2.0, w.height() / 2.0);
        let at = |x: f32, y: f32| {
            let c = cam.translation;
            Vec3::new(c.x + x * scale, c.y + y * scale, 900.0)
        };
        if let Ok((mut text, mut tf, mut vis)) = notes.get_mut(s.note) {
            match &next {
                Some(n) => {
                    if text.0 != *n {
                        text.0.clone_from(n);
                    }
                    // The text is 18 px high at scale 1 and hangs from its corner.
                    let k = (w.height() * 0.032 / 18.0).max(1.0);
                    let k = k.min((w.width() * 0.75) / (n.chars().count() as f32 * 12.0));
                    *tf = Transform::from_translation(at(24.0 - half_w, 32.0 * k - half_h))
                        .with_scale(Vec3::splat(k * scale));
                    vis.set_if_neq(Visibility::Inherited);
                }
                None => {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }
        if let Ok((mut sprite, mut tf, mut vis)) = codes.get_mut(s.code) {
            if address.is_none() || i > 0 || made.0.is_empty() {
                vis.set_if_neq(Visibility::Hidden);
                continue;
            }
            if sprite.image != made.1 {
                sprite.image = made.1.clone();
            }
            // Large for a moment of joining, small beside the lyrics.
            let share = if settings.remote_code { 0.4 } else { 0.17 };
            let side = (w.height() * share).max(120.0).min(half_w);
            sprite.custom_size = Some(Vec2::splat(side));
            *tf = Transform::from_translation(at(half_w - 24.0, 24.0 - half_h))
                .with_scale(Vec3::splat(scale));
            vis.set_if_neq(Visibility::Inherited);
        }
    }
}

pub(crate) fn qr_sprite() -> impl Bundle {
    (
        QrSprite,
        Sprite::default(),
        Anchor::BOTTOM_RIGHT,
        Visibility::Hidden,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_code_is_square_with_a_white_margin() {
        let image = qr_image("https://open.spotify.com/track/0123456789abcdefghijkl").unwrap();
        let side = image.width() as usize;
        assert_eq!(side, image.height() as usize);
        let data = image.data.unwrap();
        assert!(data[..side * 4 * 4].iter().all(|v| *v == 255));
        assert_eq!(data[(side * 4 + 4) * 4], 0); // corner of the finder pattern
    }
}
