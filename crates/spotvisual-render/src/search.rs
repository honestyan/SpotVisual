//! Shift + L: find the lyrics of the current song by text.

use crate::{FLASH, FontHandle, Link, Playback, Settings, Stages, flash};
use bevy::input_focus::{AutoFocus, InputFocus};
use bevy::prelude::*;
use bevy::text::EditableText;
use bevy::ui_widgets::TextInput;
use spotvisual_core::Track;
use spotvisual_engine::local::PlayerCommand;
use spotvisual_engine::lrclib::{LyricsHit, MAX_HITS};

const TEXT: Color = Color::srgb(0.95, 0.94, 0.98);
const MUTED: Color = Color::srgb(0.66, 0.64, 0.74);
const PICKED: Color = Color::srgb(0.75, 0.95, 0.25);

/// An open search.
pub(crate) struct Search {
    track: Track,
    /// The text of the last search.
    asked: String,
    /// `None` while waiting for the answer.
    found: Option<Result<Vec<LyricsHit>, String>>,
    picked: usize,
}

impl Search {
    /// Open with a search for the song as the player names it.
    pub(crate) fn open(track: Track) -> (Self, PlayerCommand) {
        let artist = track.artists.first().map_or("", String::as_str);
        let text = format!("{artist} {}", track.title).trim().to_string();
        let mut s = Self {
            track,
            asked: String::new(),
            found: None,
            picked: 0,
        };
        let command = s.ask(text);
        (s, command)
    }

    fn ask(&mut self, text: String) -> PlayerCommand {
        self.found = None;
        self.picked = 0;
        self.asked.clone_from(&text);
        PlayerCommand::SearchLyrics(self.track.clone(), text)
    }

    /// An answer; one to an older text is ignored.
    pub(crate) fn answer(&mut self, text: &str, found: Result<Vec<LyricsHit>, String>) {
        if self.asked == text {
            self.found = Some(found);
        }
    }

    fn hits(&self) -> &[LyricsHit] {
        match &self.found {
            Some(Ok(h)) => h,
            _ => &[],
        }
    }

    fn state(&self) -> String {
        match &self.found {
            None => "Searching…".into(),
            Some(Err(e)) => e.clone(),
            Some(Ok(h)) if h.is_empty() => {
                "No synced lyrics found. Try other or fewer words.".into()
            }
            Some(Ok(_)) => "Lyrics that fit the length of this song come first.".into(),
        }
    }

    fn row(&self, hit: &LyricsHit) -> String {
        let mut s = format!("{} — {}", hit.title, hit.artist);
        if let Some(secs) = hit.secs {
            s += &format!(" · {}:{:02}", secs as u64 / 60, secs as u64 % 60);
            if let Some(ms) = self.track.duration_ms {
                match (secs - ms as f64 / 1000.0).round() as i64 {
                    -2..=2 => s += " (fits)",
                    d => s += &format!(" ({d:+} s)"),
                }
            }
        }
        if hit.words {
            s += " · every word timed";
        }
        s
    }
}

#[derive(Component)]
pub(crate) struct Panel;
#[derive(Component)]
pub(crate) struct Field;
/// A line of the panel: 0 = what is going on, then the results.
#[derive(Component)]
pub(crate) struct Line(usize);

/// Keys while searching; the others belong to the text.
pub(crate) fn control(
    keys: Res<ButtonInput<KeyCode>>,
    link: Res<Link>,
    pb: Res<Playback>,
    mut settings: ResMut<Settings>,
    fields: Query<&EditableText, With<Field>>,
) {
    let Some(mut s) = settings.search.take() else {
        return;
    };
    if pb.clock.track_key() != Some(&s.track.key) {
        return flash(&mut settings, "Another song plays now".into(), FLASH);
    }
    if keys.just_pressed(KeyCode::Escape) {
        return;
    }
    let last = s.hits().len().saturating_sub(1);
    if keys.just_pressed(KeyCode::ArrowDown) {
        s.picked = (s.picked + 1).min(last);
    }
    if keys.just_pressed(KeyCode::ArrowUp) {
        s.picked = s.picked.saturating_sub(1);
    }
    if keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter])
        && let Ok(link) = link.0.lock()
        && let Some(tx) = &link.commands
    {
        let typed = fields.single().map(|f| f.value().to_string());
        let text = typed.map_or_else(|_| s.asked.clone(), |t| t.trim().to_string());
        if text == s.asked
            && let Some(hit) = s.hits().get(s.picked)
        {
            let _ = tx.send(PlayerCommand::UseLyrics(s.track.key.clone(), hit.id));
            let msg = format!("Lyrics of {} · saved for this song", hit.title);
            return flash(&mut settings, msg, FLASH);
        }
        if !text.is_empty() {
            let _ = tx.send(s.ask(text));
        }
    }
    settings.search = Some(s);
}

/// Show, fill or remove the panel on the first display.
pub(crate) fn panel(
    settings: Res<Settings>,
    st: Res<Stages>,
    font: Option<Res<FontHandle>>,
    panels: Query<Entity, With<Panel>>,
    mut lines: Query<(&Line, &mut Text, &mut TextColor, &mut Node)>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let (Some(s), Some(stage), Some(font)) = (&settings.search, st.stages.first(), font) else {
        for e in &panels {
            commands.entity(e).despawn();
            focus.clear();
        }
        return;
    };
    if panels.is_empty() {
        let text = |size: f32| TextFont::from(font.0.clone()).with_font_size(FontSize::Px(size));
        commands
            .spawn((
                Panel,
                UiTargetCamera(stage.camera),
                Node {
                    position_type: PositionType::Absolute,
                    width: percent(100),
                    height: percent(100),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    ..default()
                },
            ))
            .with_children(|p| {
                p.spawn((
                    Node {
                        width: percent(80),
                        max_width: px(900),
                        flex_direction: FlexDirection::Column,
                        row_gap: px(11),
                        padding: UiRect::all(px(24)),
                        border_radius: BorderRadius::all(px(16)),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.05, 0.04, 0.09)),
                ))
                .with_children(|p| {
                    p.spawn((Text::new("Find lyrics"), text(24.0), TextColor(TEXT)));
                    p.spawn((
                        Field,
                        TextInput,
                        AutoFocus,
                        EditableText {
                            max_characters: Some(200),
                            ..EditableText::new(&s.asked)
                        },
                        text(20.0),
                        TextColor(TEXT),
                        Node {
                            width: percent(100),
                            padding: UiRect::all(px(11)),
                            border: UiRect::all(px(1)),
                            border_radius: BorderRadius::all(px(9)),
                            ..default()
                        },
                        BorderColor::all(PICKED),
                    ));
                    for i in 0..=MAX_HITS {
                        let size = if i == 0 { 14.0 } else { 17.0 };
                        let line = (Text::new(""), text(size), TextColor(MUTED));
                        p.spawn((Line(i), line, Node::default()));
                    }
                    p.spawn((
                        Text::new(
                            "Enter: search, or use the chosen one   ·   \u{2191} \u{2193}: choose   ·   Esc: close",
                        ),
                        text(14.0),
                        TextColor(MUTED),
                    ));
                });
            });
        return;
    }
    for (line, mut text, mut color, mut node) in &mut lines {
        let hit = line.0.checked_sub(1).map(|i| (i, s.hits().get(i)));
        let (want, tint) = match hit {
            None => (s.state(), MUTED),
            Some((i, Some(h))) if i == s.picked => (format!("\u{203A} {}", s.row(h)), PICKED),
            Some((_, Some(h))) => (s.row(h), TEXT),
            Some((_, None)) => (String::new(), TEXT),
        };
        let display = if want.is_empty() {
            Display::None
        } else {
            Display::Flex
        };
        if text.0 != want {
            text.0 = want;
        }
        color.set_if_neq(TextColor(tint));
        if node.display != display {
            node.display = display;
        }
    }
}
