//! Home screen: Spotify connection, source selection and display options.
//! Shown when the app is launched without a subcommand. "Start" asks the
//! [`Backend`] for a session and switches to the visualizer; Esc comes back.

use crate::screens::{self, MAX_SCALE, MIN_SCALE, MapView, Screen};
use crate::{Cfg, EngineLink, LayoutMode, Link, RenderConfig, Shell, SleepTimer};
use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::input_focus::tab_navigation::{TabGroup, TabIndex};
use bevy::input_focus::{AutoFocus, InputFocus, InputFocusVisible};
use bevy::picking::events::{PointerDrag, PointerDragEnd, PointerPress};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::text::EditableText;
use bevy::ui::{InteractionDisabled, Pressed};
use bevy::ui_widgets::{Activate, Button as UiButton, TextInput};
use bevy::window::Monitor;
use spotvisual_core::planner::{Amount, EffectKind, EffectMix, PlannerConfig, Preset, Theme};
use spotvisual_core::topology::ScreenSetup;
use std::path::PathBuf;
use std::sync::Arc;

/// App services the home screen needs. Implemented by the CLI crate, which
/// owns configuration, credentials and the engine.
pub trait Backend: Send + Sync + 'static {
    /// Cheap snapshot for the UI; called every frame, must not block.
    fn status(&self) -> HomeStatus;
    fn save_client_id(&self, client_id: &str) -> Result<(), String>;
    /// Forget the saved client ID (to enter a different one).
    fn forget_client_id(&self);
    /// Opens the system browser for Spotify's own login page; progress is
    /// reported through `status`.
    fn connect_spotify(&self);
    fn disconnect_spotify(&self);
    /// Opens a native file chooser; the choice is reported through `status`.
    fn choose_playlist(&self);
    fn start(&self, request: &StartRequest) -> Result<Session, String>;
    fn stop(&self);
    /// Persist the display choices.
    fn save_choices(&self, choices: &Choices);
    /// Persist the arrangement of the monitors.
    fn save_screens(&self, screens: &[ScreenSetup]);
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpotifyStatus {
    /// No client ID configured yet.
    NeedsClientId,
    Disconnected,
    /// Waiting for the user to finish logging in in the browser.
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct HomeStatus {
    pub spotify: SpotifyStatus,
    pub playlist: Option<PathBuf>,
    pub projectm_available: bool,
    pub redirect_uri: String,
    /// Initial display choices (from saved preferences).
    pub choices: Choices,
    /// Result of the last background action (e.g. file chooser), if any.
    pub notice: Option<String>,
    /// Saved arrangement of the monitors.
    pub screens: Vec<ScreenSetup>,
    /// Newer version of the app, when one is out, and its web page.
    pub update: Option<(String, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Spotify,
    /// Any other media player on this computer (MPRIS).
    Players,
    Playlist,
    Demo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualChoice {
    Lyrics,
    Hybrid,
    Milkdrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choices {
    pub visual: VisualChoice,
    pub layout: LayoutMode,
    pub fullscreen: bool,
    pub reduced_motion: bool,
    /// Shift Spotify lyrics in ms (positive = earlier), tuned per setup.
    pub spotify_offset_ms: i64,
    /// Animation style (planner preset).
    pub preset: Preset,
    /// Colour family.
    pub theme: Theme,
    /// Effect groups used more, or not at all, by the mixed styles.
    pub mix: EffectMix,
    /// Pause after this many minutes (0 = never).
    pub sleep_timer_min: u32,
    /// Ask GitHub at start whether a newer version is out.
    pub check_updates: bool,
    /// Bigger text, the next song and a QR code of this one.
    pub party: bool,
    /// Web page to control the session from a phone.
    pub remote: bool,
}

pub struct StartRequest {
    pub source: Source,
    pub choices: Choices,
}

pub struct Session {
    pub config: RenderConfig,
    pub link: EngineLink,
}

#[derive(Resource)]
pub(crate) struct Home {
    backend: Arc<dyn Backend>,
    choices: Choices,
    root: Option<Entity>,
    camera: Option<Entity>,
    message: Option<String>,
    advanced: bool,
    /// Arrangement as saved, unplugged monitors included.
    saved_screens: Vec<ScreenSetup>,
    /// Attached monitors as arranged.
    screens: Vec<Screen>,
    selected: usize,
    /// Kept while dragging, so that the map does not move under the pointer.
    view: MapView,
    dragging: bool,
}

impl Home {
    /// Remember the arrangement on screen.
    fn save_screens(&mut self) {
        for s in &self.screens {
            match self
                .saved_screens
                .iter_mut()
                .find(|o| o.name == s.setup.name)
            {
                Some(old) => *old = s.setup.clone(),
                None => self.saved_screens.push(s.setup.clone()),
            }
        }
        self.backend.save_screens(&self.saved_screens);
    }

    /// Keep what was picked during a session as the home-screen choice.
    pub(crate) fn save_session(&mut self, style: &PlannerConfig, party: bool) {
        self.choices.party = party;
        self.choices.preset = style.preset;
        self.choices.theme = style.theme;
        self.backend.save_choices(&self.choices);
    }

    pub(crate) fn new(backend: Arc<dyn Backend>) -> Self {
        let status = backend.status();
        Self {
            backend,
            choices: status.choices,
            saved_screens: status.screens,
            screens: Vec::new(),
            selected: 0,
            view: MapView::default(),
            dragging: false,
            root: None,
            camera: None,
            message: None,
            advanced: false,
        }
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    /// Start with Spotify, or log in first. Also the Enter key.
    Go,
    SaveClientId,
    OpenDashboard,
    Connect,
    Disconnect,
    ChangeApp,
    Start(Source),
    ChoosePlaylist,
    Visual(VisualChoice),
    Layout(LayoutMode),
    Fullscreen,
    ReducedMotion,
    /// Nudge the Spotify lyric offset by this many ms.
    SpotifyOffset(i64),
    Style(Preset),
    Colours(Theme),
    /// Cycle an effect group: normal, more, off.
    Mix(EffectKind),
    /// Next length of the sleep timer.
    SleepTimer,
    /// Show or hide the rarely used settings.
    Advanced,
    CheckUpdates,
    OpenUpdate,
    /// Use the selected monitor or leave it free.
    ScreenOn,
    /// Change its scale by percent points.
    ScreenScale(i32),
    /// Move it by canvas pixels.
    ScreenMove(i32, i32),
    /// Forget the arrangement and use the detected one.
    ScreenReset,
}

/// The box with the monitors, and one monitor in it.
#[derive(Component)]
struct ScreenMap;
#[derive(Component)]
struct ScreenBox(usize);
#[derive(Component)]
struct ScreenText;
/// Parts of the home screen that show only when they are of use.
#[derive(Component, Clone, Copy)]
enum When {
    NeedsClientId,
    LoggedOut,
    LoggedIn,
    /// Spotify is set up, logged in or not.
    HasClientId,
    UpdateOut,
    MilkdropWorks,
    ManyScreens,
    Advanced,
}

#[derive(Component)]
struct ClientIdInput;
#[derive(Component)]
struct SpotifyStatusText;
#[derive(Component)]
struct PlaylistText;
#[derive(Component)]
struct MessageText;
#[derive(Component)]
struct SpotifyOffsetText;

const BG: Color = Color::srgb(0.06, 0.06, 0.07);
const CARD: Color = Color::srgb(0.11, 0.11, 0.13);
const TEXT: Color = Color::srgb(0.94, 0.94, 0.92);
const MUTED: Color = Color::srgb(0.6, 0.6, 0.62);
const ACCENT: Color = Color::srgb(0.98, 0.76, 0.32);
const BUTTON: Color = Color::srgb(0.2, 0.2, 0.23);
const BUTTON_HOVER: Color = Color::srgb(0.27, 0.27, 0.31);
const SELECTED: Color = Color::srgb(0.95, 0.95, 0.92);
const DISABLED: Color = Color::srgb(0.14, 0.14, 0.16);

/// Proportional UI font (Inter, OFL) replacing Bevy's monospace default.
const UI_FONT: &[u8] = include_bytes!("../../../assets/fonts/Inter-Medium.otf");

pub(crate) fn plugin(app: &mut App) {
    let _ = app
        .world_mut()
        .resource_mut::<Assets<Font>>()
        .insert(AssetId::default(), Font::from_bytes(UI_FONT.to_vec()));
    app.add_systems(PostStartup, spawn_home)
        .add_systems(
            Update,
            (refresh_home, scroll_home, refresh_screens, enter_key),
        )
        .add_observer(on_activate)
        .add_observer(on_screen_press)
        .add_observer(on_screen_drag)
        .add_observer(on_screen_drop);
}

fn label(text: impl Into<String>, size: f32, color: Color) -> impl Bundle {
    (
        Text::new(text),
        TextFont::from_font_size(size),
        TextColor(color),
    )
}

fn button(action: Action, caption: &str) -> impl Bundle {
    (
        UiButton,
        TabIndex(0),
        action,
        Hovered::default(),
        Node {
            padding: UiRect::axes(px(18), px(10)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            border_radius: BorderRadius::all(px(8)),
            ..default()
        },
        BackgroundColor(BUTTON),
        children![label(caption, 17.0, TEXT)],
    )
}

fn card(title: &str) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(12),
            padding: UiRect::all(px(18)),
            border_radius: BorderRadius::all(px(14)),
            width: percent(100),
            ..default()
        },
        BackgroundColor(CARD),
        children![label(title, 15.0, MUTED)],
    )
}

fn row() -> Node {
    Node {
        flex_direction: FlexDirection::Row,
        column_gap: px(10),
        row_gap: px(10),
        flex_wrap: FlexWrap::Wrap,
        align_items: AlignItems::Center,
        ..default()
    }
}

fn spawn_home(
    mut commands: Commands,
    mut home: ResMut<Home>,
    shell: Res<Shell>,
    font: Res<crate::FontHandle>,
) {
    if shell.running {
        return;
    }
    let status = home.backend.status();
    let camera = commands
        .spawn((
            Camera2d,
            Camera {
                order: 100,
                clear_color: ClearColorConfig::Custom(BG),
                ..default()
            },
        ))
        .id();
    let title = (
        Text::new("SpotVisual"),
        TextFont::from(font.0.clone()).with_font_size(FontSize::Px(48.0)),
        TextColor(TEXT),
    );
    let root = commands
        .spawn((
            UiTargetCamera(camera),
            Node {
                width: percent(100),
                height: percent(100),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                overflow: Overflow::scroll_y(),
                padding: UiRect::axes(px(24), px(16)),
                ..default()
            },
            BackgroundColor(BG),
            TabGroup::default(),
        ))
        .with_children(|r| {
            r.spawn(Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(12),
                width: px(960),
                max_width: percent(100),
                ..default()
            })
            .with_children(|col| {
                col.spawn(title);
                col.spawn(label(
                    "See the sound. Press Enter to start with Spotify. Esc returns here, H shows all keys.",
                    16.0,
                    MUTED,
                ));
                col.spawn(row()).with_child(button(Action::Go, ""));
                col.spawn((MessageText, label("", 15.0, ACCENT)));
                col.spawn((When::UpdateOut, row())).with_children(|r| {
                    r.spawn(label("A new version of SpotVisual is out.", 15.0, ACCENT));
                    r.spawn(button(Action::OpenUpdate, "Open download page"));
                });

                // Spotify
                col.spawn(card("SPOTIFY")).with_children(|c| {
                    c.spawn((SpotifyStatusText, label("", 18.0, TEXT)));
                    c.spawn((When::NeedsClientId, row())).with_children(|r| {
                        r.spawn(label(
                            format!(
                                "SpotVisual needs your own Spotify app. Create one in the Spotify developer \
                                 dashboard, add the redirect URI {} and paste its Client ID here (not the secret):",
                                status.redirect_uri
                            ),
                            14.0,
                            MUTED,
                        ));
                        r.spawn((
                            ClientIdInput,
                            TextInput,
                            TabIndex(0),
                            AutoFocus,
                            EditableText::default(),
                            TextFont::from_font_size(16.0),
                            TextColor(TEXT),
                            Node {
                                width: px(380),
                                padding: UiRect::all(px(10)),
                                border: UiRect::all(px(1)),
                                border_radius: BorderRadius::all(px(6)),
                                ..default()
                            },
                            BorderColor::all(MUTED),
                            BackgroundColor(BG),
                        ));
                        r.spawn(button(Action::SaveClientId, "Save"));
                        r.spawn(button(Action::OpenDashboard, "Open dashboard"));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn((When::LoggedOut, button(Action::Connect, "Log in with Spotify")));
                        r.spawn((When::LoggedIn, button(Action::Disconnect, "Log out")));
                        r.spawn((When::HasClientId, button(Action::ChangeApp, "Change app ID")));
                    });
                });

                // Source
                col.spawn(card("PLAY")).with_children(|c| {
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::Start(Source::Players), "Other players"));
                        r.spawn(button(Action::Start(Source::Playlist), "Local playlist"));
                        r.spawn(button(Action::ChoosePlaylist, "Choose playlist…"));
                        r.spawn(button(Action::Start(Source::Demo), "Demo"));
                        r.spawn(button(Action::SleepTimer, ""));
                    });
                    c.spawn(label(
                        "Other players: follows VLC, mpv, a browser and most other players on this \
                         computer. Song titles and artists are looked up on lrclib.net for lyrics.",
                        13.0,
                        MUTED,
                    ));
                    c.spawn((PlaylistText, label("", 14.0, MUTED)));
                });

                // Visuals
                col.spawn(card("VISUALS")).with_children(|c| {
                    c.spawn((When::MilkdropWorks, row())).with_children(|r| {
                        r.spawn(label("Show", 16.0, TEXT));
                        r.spawn(button(Action::Visual(VisualChoice::Lyrics), "Lyrics"));
                        r.spawn(button(Action::Visual(VisualChoice::Hybrid), "Lyrics + MilkDrop"));
                        r.spawn(button(Action::Visual(VisualChoice::Milkdrop), "MilkDrop"));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Style", 16.0, TEXT));
                        for p in Preset::ALL {
                            r.spawn(button(Action::Style(p), p.label()));
                        }
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Colours", 16.0, TEXT));
                        for t in Theme::ALL {
                            r.spawn(button(Action::Colours(t), t.label()));
                        }
                    });
                });

                // Screens
                col.spawn((When::ManyScreens, card("SCREENS"))).with_children(|c| {
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::Layout(LayoutMode::Single), "One screen"));
                        r.spawn(button(Action::Layout(LayoutMode::SharedCanvas), "Across screens"));
                        r.spawn(button(Action::Layout(LayoutMode::Independent), "Each screen"));
                    });
                    c.spawn(label(
                        "Drag the screens to where they stand on your desk. Across screens and Each \
                         screen use all that are on; One screen uses the first.",
                        13.0,
                        MUTED,
                    ));
                    c.spawn((
                        ScreenMap,
                        Node {
                            width: percent(100),
                            height: px(MAP_HEIGHT),
                            overflow: Overflow::clip(),
                            border_radius: BorderRadius::all(px(8)),
                            ..default()
                        },
                        BackgroundColor(BG),
                    ));
                    c.spawn((ScreenText, label("", 15.0, TEXT)));
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::ScreenOn, "On"));
                        r.spawn(label("Scale", 16.0, TEXT));
                        r.spawn(button(Action::ScreenScale(-5), "−5 %"));
                        r.spawn(button(Action::ScreenScale(5), "+5 %"));
                        r.spawn(label("Move", 16.0, TEXT));
                        r.spawn(button(Action::ScreenMove(-10, 0), "Left"));
                        r.spawn(button(Action::ScreenMove(10, 0), "Right"));
                        r.spawn(button(Action::ScreenMove(0, -10), "Up"));
                        r.spawn(button(Action::ScreenMove(0, 10), "Down"));
                        r.spawn(button(Action::ScreenReset, "Use detected layout"));
                    });
                });

                // Rarely used
                col.spawn(row()).with_child(button(Action::Advanced, ""));
                col.spawn((When::Advanced, card("ADVANCED"))).with_children(|c| {
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::Fullscreen, "Fullscreen"));
                        r.spawn(button(Action::ReducedMotion, "Reduced motion"));
                        r.spawn(button(Action::CheckUpdates, "Check for updates"));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Mix", 16.0, TEXT));
                        for k in EffectKind::ALL {
                            r.spawn(button(Action::Mix(k), k.label()));
                        }
                        r.spawn(label("Click for more, again for off.", 13.0, MUTED));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Lyrics timing", 16.0, TEXT));
                        r.spawn(button(Action::SpotifyOffset(-50), "−50 ms"));
                        // Fixed width so the +50 button does not move as the value changes.
                        r.spawn(Node {
                            width: px(150),
                            justify_content: JustifyContent::Center,
                            ..default()
                        })
                        .with_child((SpotifyOffsetText, label("", 16.0, ACCENT)));
                        r.spawn(button(Action::SpotifyOffset(50), "+50 ms"));
                    });
                    c.spawn(label(
                        "Raise it if lyrics come after the singing, lower it if they come before. \
                         Fine-tune during playback with ←/→ (Shift = 100 ms), then copy the shown \
                         change here. Lyrics need spotify.synchronized_visuals_authorized in \
                         config.toml (see README, Spotify policy); otherwise Spotify sessions show \
                         the track title with ambient or MilkDrop visuals.",
                        13.0,
                        MUTED,
                    ));
                });
            });
        })
        .id();
    home.root = Some(root);
    home.camera = Some(camera);
}

const MAP_HEIGHT: f32 = 210.0;

/// Keep the map in line with the attached monitors and their arrangement.
#[allow(clippy::type_complexity)]
fn refresh_screens(
    mut home: ResMut<Home>,
    shell: Res<Shell>,
    monitors: Query<(Entity, &Monitor)>,
    map: Single<(Entity, &ComputedNode), With<ScreenMap>>,
    mut boxes: Query<
        (
            Entity,
            &ScreenBox,
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut ZIndex,
        ),
        Without<ScreenMap>,
    >,
    mut text: Single<&mut Text, With<ScreenText>>,
    mut commands: Commands,
) {
    if shell.running {
        return;
    }
    let mut mons: Vec<(Entity, Monitor)> = monitors.iter().map(|(e, m)| (e, m.clone())).collect();
    mons.sort_by_key(|(e, _)| *e);
    let mons: Vec<Monitor> = mons.into_iter().map(|(_, m)| m).collect();
    let (map, computed) = *map;
    if !home.dragging {
        let screens = screens::arrange(&mons, &home.saved_screens);
        if home.screens != screens {
            home.screens = screens;
        }
        let view = MapView::fit(
            &home.screens,
            computed.size() * computed.inverse_scale_factor(),
        );
        if home.view != view && view.k.is_finite() {
            home.view = view;
        }
    }
    home.selected = home.selected.min(home.screens.len().saturating_sub(1));
    if boxes.iter().len() != home.screens.len() {
        for (e, ..) in &boxes {
            commands.entity(e).despawn();
        }
        commands.entity(map).with_children(|m| {
            for (i, s) in home.screens.iter().enumerate() {
                m.spawn((
                    ScreenBox(i),
                    Node {
                        position_type: PositionType::Absolute,
                        border: UiRect::all(px(2)),
                        border_radius: BorderRadius::all(px(4)),
                        justify_content: JustifyContent::Center,
                        align_items: AlignItems::Center,
                        overflow: Overflow::clip(),
                        ..default()
                    },
                    BackgroundColor(BUTTON),
                    BorderColor::all(MUTED),
                    ZIndex(0),
                ))
                .with_child((label(&s.setup.name, 14.0, TEXT), Pickable::IGNORE));
            }
        });
        return;
    }
    for (_, b, mut node, mut bg, mut border, mut z) in &mut boxes {
        // The one being dragged passes over the others.
        z.set_if_neq(ZIndex(i32::from(b.0 == home.selected)));
        let Some(s) = home.screens.get(b.0) else {
            continue;
        };
        let (at, size) = home.view.rect(s.bounds());
        let want = (px(at.x), px(at.y), px(size.x), px(size.y));
        if (node.left, node.top, node.width, node.height) != want {
            (node.left, node.top, node.width, node.height) = want;
        }
        let color = if s.setup.on { BUTTON_HOVER } else { DISABLED };
        if bg.0 != color {
            bg.0 = color;
        }
        let edge = BorderColor::all(if b.0 == home.selected { ACCENT } else { MUTED });
        if *border != edge {
            *border = edge;
        }
    }
    let line = home.screens.get(home.selected).map_or_else(
        || "No screens found yet.".into(),
        |s| {
            format!(
                "{}: {}×{} pixels, scale {:.0} %, position {:.0}, {:.0}{}",
                s.setup.name,
                s.size.0,
                s.size.1,
                s.setup.scale * 100.0,
                s.setup.x,
                s.setup.y,
                if s.setup.on { "" } else { ", off" }
            )
        },
    );
    if text.0 != line {
        text.0 = line;
    }
}

fn on_screen_press(ev: On<PointerPress>, boxes: Query<&ScreenBox>, mut home: ResMut<Home>) {
    if let Ok(b) = boxes.get(ev.entity) {
        home.selected = b.0;
    }
}

fn on_screen_drag(ev: On<PointerDrag>, boxes: Query<&ScreenBox>, mut home: ResMut<Home>) {
    let Ok(b) = boxes.get(ev.entity) else { return };
    let step = ev.delta / home.view.k;
    if let Some(s) = home.screens.get_mut(b.0)
        && step.is_finite()
    {
        s.setup.x += step.x;
        s.setup.y += step.y;
        home.dragging = true;
    }
}

fn on_screen_drop(ev: On<PointerDragEnd>, boxes: Query<&ScreenBox>, mut home: ResMut<Home>) {
    let Ok(b) = boxes.get(ev.entity) else { return };
    if home.dragging && b.0 < home.screens.len() {
        screens::settle(&mut home.screens, b.0, true);
        home.save_screens();
    }
    home.dragging = false;
}

/// A button of the SCREENS card.
fn change_screen(home: &mut Home, action: Action) {
    let i = home.selected;
    if action == Action::ScreenReset {
        let attached: Vec<&str> = home.screens.iter().map(|s| s.setup.name.as_str()).collect();
        home.saved_screens
            .retain(|s| !attached.contains(&s.name.as_str()));
        home.backend.save_screens(&home.saved_screens);
        return;
    }
    let others_on = home
        .screens
        .iter()
        .enumerate()
        .any(|(k, s)| k != i && s.setup.on);
    let Some(s) = home.screens.get_mut(i) else {
        return;
    };
    match action {
        Action::ScreenOn if s.setup.on && !others_on => {
            home.message = Some("At least one screen has to stay on.".into());
            return;
        }
        Action::ScreenOn => s.setup.on = !s.setup.on,
        Action::ScreenScale(d) => {
            let percent = (s.setup.scale * 100.0).round() + d as f32;
            s.setup.scale = (percent / 100.0).clamp(MIN_SCALE, MAX_SCALE);
        }
        Action::ScreenMove(dx, dy) => {
            s.setup.x += dx as f32;
            s.setup.y += dy as f32;
        }
        _ => return,
    }
    screens::settle(&mut home.screens, i, false);
    home.save_screens();
}

/// Mouse wheel, for windows too small for the whole page.
fn scroll_home(
    home: Res<Home>,
    shell: Res<Shell>,
    mut wheel: MessageReader<MouseWheel>,
    mut nodes: Query<(&mut ScrollPosition, &ComputedNode)>,
) {
    let delta: f32 = wheel
        .read()
        .map(|e| match e.unit {
            MouseScrollUnit::Line => e.y * 40.0,
            MouseScrollUnit::Pixel => e.y,
        })
        .sum();
    if shell.running || delta == 0.0 {
        return;
    }
    if let Some((mut pos, node)) = home.root.and_then(|r| nodes.get_mut(r).ok()) {
        let hidden = (node.content_size().y - node.size().y) * node.inverse_scale_factor();
        pos.y = (pos.y - delta).clamp(0.0, hidden.max(0.0));
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn refresh_home(
    home: Res<Home>,
    shell: Res<Shell>,
    mut commands: Commands,
    mut texts: ParamSet<(
        Query<&mut Text, With<SpotifyStatusText>>,
        Query<&mut Text, With<PlaylistText>>,
        Query<&mut Text, With<MessageText>>,
        Query<&mut Text, With<SpotifyOffsetText>>,
        Query<&mut Text>, // button captions
    )>,
    mut parts: Query<(&When, &mut Node)>,
    mut buttons: Query<(
        Entity,
        &Action,
        &mut BackgroundColor,
        &Hovered,
        Has<Pressed>,
        Has<InteractionDisabled>,
        &Children,
    )>,
    mut captions: Query<&mut TextColor>,
) {
    if shell.running {
        return;
    }
    let status = home.backend.status();
    let spotify_line = match &status.spotify {
        SpotifyStatus::NeedsClientId => "Not set up".to_string(),
        SpotifyStatus::Disconnected => "Not logged in".to_string(),
        SpotifyStatus::Connecting => "Finish logging in in your browser…".to_string(),
        SpotifyStatus::Connected => "Logged in ✓".to_string(),
        SpotifyStatus::Error(e) => format!("Login failed: {e}"),
    };
    if let Ok(mut t) = texts.p0().single_mut()
        && t.0 != spotify_line
    {
        t.0 = spotify_line;
    }
    let playlist_line = status.playlist.as_ref().map_or_else(
        || "No playlist chosen. A playlist is a JSON file listing your audio and lyrics files (see README).".into(),
        |p| format!("Playlist: {}", p.display()),
    );
    if let Ok(mut t) = texts.p1().single_mut()
        && t.0 != playlist_line
    {
        t.0 = playlist_line;
    }
    let message = home
        .message
        .clone()
        .or_else(|| status.notice.clone())
        .unwrap_or_default();
    if let Ok(mut t) = texts.p2().single_mut()
        && t.0 != message
    {
        t.0 = message;
    }
    let offset_line = offset_label(home.choices.spotify_offset_ms);
    if let Ok(mut t) = texts.p3().single_mut()
        && t.0 != offset_line
    {
        t.0 = offset_line;
    }
    let needs_id = status.spotify == SpotifyStatus::NeedsClientId;
    let connected = status.spotify == SpotifyStatus::Connected;
    for (when, mut node) in &mut parts {
        let shown = match when {
            When::NeedsClientId => needs_id,
            When::HasClientId => !needs_id,
            When::LoggedOut => !needs_id && !connected,
            When::LoggedIn => connected,
            When::UpdateOut => status.update.is_some(),
            When::MilkdropWorks => status.projectm_available,
            When::ManyScreens => home.screens.len() > 1,
            When::Advanced => home.advanced,
        };
        let display = if shown { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
    }
    for (e, action, mut bg, hovered, pressed, disabled, kids) in &mut buttons {
        let c = home.choices;
        let (enabled, selected) = match *action {
            Action::Connect => (
                !needs_id && !connected && status.spotify != SpotifyStatus::Connecting,
                false,
            ),
            Action::Disconnect => (connected, false),
            Action::ChangeApp => (
                !needs_id && status.spotify != SpotifyStatus::Connecting,
                false,
            ),
            Action::Go => (
                !needs_id && status.spotify != SpotifyStatus::Connecting,
                false,
            ),
            Action::Start(Source::Playlist) => (status.playlist.is_some(), false),
            Action::Visual(v) => (
                v == VisualChoice::Lyrics || status.projectm_available,
                c.visual == v,
            ),
            Action::Layout(l) => (true, c.layout == l),
            Action::Fullscreen => (true, c.fullscreen),
            Action::ReducedMotion => (true, c.reduced_motion),
            Action::Style(p) => (true, c.preset == p),
            Action::Colours(t) => (true, c.theme == t),
            Action::Mix(k) => (c.preset.is_mixed(), c.mix.get(k) == Amount::More),
            Action::SleepTimer => (true, c.sleep_timer_min > 0),
            Action::Advanced => (true, home.advanced),
            Action::CheckUpdates => (true, c.check_updates),
            Action::ScreenOn => {
                let s = home.screens.get(home.selected);
                (s.is_some(), s.is_some_and(|s| s.setup.on))
            }
            Action::ScreenScale(_) | Action::ScreenMove(..) => (!home.screens.is_empty(), false),
            _ => (true, false),
        };
        if enabled == disabled {
            if enabled {
                commands.entity(e).remove::<InteractionDisabled>();
            } else {
                commands.entity(e).insert(InteractionDisabled);
            }
        }
        let caption = match *action {
            Action::Go => Some(
                match status.spotify {
                    SpotifyStatus::Connected => "Start Spotify visuals (Enter)",
                    SpotifyStatus::NeedsClientId => "Set up Spotify below to start",
                    SpotifyStatus::Connecting => "Finish logging in in your browser",
                    _ => "Log in with Spotify (Enter)",
                }
                .into(),
            ),
            Action::Mix(k) => Some(mix_label(k, c.mix.get(k))),
            Action::SleepTimer => Some(match c.sleep_timer_min {
                0 => "Sleep timer: off".into(),
                m => format!("Sleep timer: {m} min"),
            }),
            Action::Advanced => Some(
                if home.advanced {
                    "Hide advanced settings"
                } else {
                    "Advanced settings"
                }
                .into(),
            ),
            Action::OpenUpdate => status.update.as_ref().map(|u| format!("Get {}", u.0)),
            _ => None,
        };
        if let Some(caption) = caption {
            for kid in kids {
                if let Ok(mut t) = texts.p4().get_mut(*kid)
                    && t.0 != caption
                {
                    t.0.clone_from(&caption);
                }
            }
        }
        let color = match (enabled, selected) {
            (false, _) => DISABLED,
            (true, true) => SELECTED,
            _ if *action == Action::Go => ACCENT,
            _ if pressed || hovered.get() => BUTTON_HOVER,
            _ => BUTTON,
        };
        if bg.0 != color {
            bg.0 = color;
        }
        let text = match (enabled, selected) {
            (false, _) => MUTED.with_alpha(0.6),
            (true, true) => BG,
            _ if *action == Action::Go => BG,
            _ => TEXT,
        };
        for k in kids {
            if let Ok(mut tc) = captions.get_mut(*k)
                && tc.0 != text
            {
                tc.0 = text;
            }
        }
    }
}

/// Enter saves the client ID being typed, and otherwise starts with Spotify.
/// A button reached with Tab handles the key itself.
fn enter_key(
    keys: Res<ButtonInput<KeyCode>>,
    shell: Res<Shell>,
    home: Res<Home>,
    focus: Res<InputFocus>,
    inputs: Query<(), With<ClientIdInput>>,
    buttons: Query<(Entity, &Action, Has<InteractionDisabled>)>,
    mut commands: Commands,
) {
    if shell.running || !keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter]) {
        return;
    }
    let focused = focus.get();
    if focused.is_some_and(|e| buttons.contains(e)) {
        return;
    }
    let typing = focused.is_some_and(|e| inputs.contains(e))
        && home.backend.status().spotify == SpotifyStatus::NeedsClientId;
    let wanted = if typing {
        Action::SaveClientId
    } else {
        Action::Go
    };
    for (entity, action, disabled) in &buttons {
        if *action == wanted && !disabled {
            commands.trigger(Activate { entity });
        }
    }
}

fn on_activate(
    ev: On<Activate>,
    actions: Query<&Action>,
    mut home: ResMut<Home>,
    inputs: Query<&EditableText, With<ClientIdInput>>,
    mut focus: ResMut<InputFocus>,
    by_keyboard: Res<InputFocusVisible>,
    mut commands: Commands,
) {
    let Ok(action) = actions.get(ev.entity) else {
        return;
    };
    // A clicked button would keep the focus, and Enter would press it again.
    if !by_keyboard.0 {
        focus.clear();
    }
    tracing::debug!(?action, "home action");
    let backend = home.backend.clone();
    home.message = None;
    let action = match *action {
        Action::Go if backend.status().spotify == SpotifyStatus::Connected => {
            Action::Start(Source::Spotify)
        }
        Action::Go => Action::Connect,
        a => a,
    };
    match action {
        Action::Go => {}
        Action::SaveClientId => {
            let id: String = inputs
                .single()
                .map(|t| t.value().to_string())
                .unwrap_or_default();
            tracing::debug!(len = id.len(), "client id entered");
            if let Err(e) = backend.save_client_id(id.trim()) {
                home.message = Some(e);
            }
            focus.clear();
        }
        Action::SleepTimer => {
            home.choices.sleep_timer_min =
                crate::next_of(&SleepTimer::STEPS, home.choices.sleep_timer_min);
        }
        Action::Advanced => home.advanced = !home.advanced,
        Action::CheckUpdates => home.choices.check_updates = !home.choices.check_updates,
        Action::OpenUpdate => {
            if let Some((_, page)) = backend.status().update {
                open_url(page);
            }
        }
        a @ (Action::ScreenOn
        | Action::ScreenScale(_)
        | Action::ScreenMove(..)
        | Action::ScreenReset) => change_screen(&mut home, a),
        Action::OpenDashboard => open_url("https://developer.spotify.com/dashboard"),
        Action::Connect => backend.connect_spotify(),
        Action::Disconnect => backend.disconnect_spotify(),
        Action::ChangeApp => backend.forget_client_id(),
        Action::ChoosePlaylist => backend.choose_playlist(),
        Action::Visual(v) => home.choices.visual = v,
        Action::Layout(l) => home.choices.layout = l,
        Action::Fullscreen => home.choices.fullscreen = !home.choices.fullscreen,
        Action::ReducedMotion => home.choices.reduced_motion = !home.choices.reduced_motion,
        Action::Style(p) => home.choices.preset = p,
        Action::Colours(t) => home.choices.theme = t,
        Action::Mix(k) => {
            let next = home.choices.mix.get(k).next();
            home.choices.mix.set(k, next);
        }
        Action::SpotifyOffset(d) => {
            home.choices.spotify_offset_ms =
                (home.choices.spotify_offset_ms + d).clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS);
        }
        Action::Start(source) => {
            let request = StartRequest {
                source,
                choices: home.choices,
            };
            match backend.start(&request) {
                Ok(session) => {
                    commands.queue(move |world: &mut World| begin_session(world, session));
                }
                Err(e) => home.message = Some(e),
            }
        }
    }
    if matches!(
        action,
        Action::Visual(_)
            | Action::Layout(_)
            | Action::Fullscreen
            | Action::ReducedMotion
            | Action::SpotifyOffset(_)
            | Action::Style(_)
            | Action::Colours(_)
            | Action::Mix(_)
            | Action::SleepTimer
            | Action::CheckUpdates
    ) {
        backend.save_choices(&home.choices);
    }
}

fn mix_label(k: EffectKind, a: Amount) -> String {
    match a {
        Amount::Off => format!("{}: off", k.label()),
        Amount::Normal => k.label().into(),
        Amount::More => format!("{}: more", k.label()),
    }
}

/// Same bound as the config file and the in-session arrow keys.
const MAX_OFFSET_MS: i64 = 10_000;

fn offset_label(ms: i64) -> String {
    match ms {
        0 => "0 ms".into(),
        m if m > 0 => format!("+{m} ms (earlier)"),
        m => format!("{m} ms (later)"),
    }
}

pub fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Switch from the home screen to a visualizer session.
fn begin_session(world: &mut World, session: Session) {
    let Session { config, mut link } = session;
    if let Some(layer) = link.visual.take() {
        crate::insert_visual(world, layer);
    }
    world.resource::<Link>().replace(link);
    world.insert_resource(Cfg(config));
    world.insert_resource(crate::Stages::default());
    crate::reset_playback(world);
    let (root, camera) = {
        let home = world.resource::<Home>();
        (home.root, home.camera)
    };
    set_home_visible(world, root, camera, false);
    world.resource_mut::<Shell>().running = true;
}

/// Stop the current session and show the home screen again.
pub(crate) fn end_session(world: &mut World) {
    crate::teardown_stages(world);
    world.resource::<Link>().replace(crate::idle_link());
    crate::reset_playback(world);
    let backend = world.resource::<Home>().backend.clone();
    backend.stop();
    let (root, camera) = {
        let home = world.resource::<Home>();
        (home.root, home.camera)
    };
    set_home_visible(world, root, camera, true);
    world.resource_mut::<Shell>().running = false;
}

fn set_home_visible(world: &mut World, root: Option<Entity>, camera: Option<Entity>, on: bool) {
    if let Some(r) = root
        && let Some(mut v) = world.get_mut::<Visibility>(r)
    {
        *v = if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
    }
    if let Some(c) = camera
        && let Some(mut cam) = world.get_mut::<Camera>(c)
    {
        cam.is_active = on;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records what the home screen asks for.
    struct Fake {
        spotify: Mutex<SpotifyStatus>,
        asked: Mutex<Vec<String>>,
    }

    impl Fake {
        fn ask(&self, what: impl Into<String>) {
            self.asked.lock().unwrap().push(what.into());
        }
    }

    impl Backend for Fake {
        fn status(&self) -> HomeStatus {
            HomeStatus {
                spotify: self.spotify.lock().unwrap().clone(),
                playlist: None,
                projectm_available: false,
                redirect_uri: String::new(),
                choices: Choices {
                    visual: VisualChoice::Lyrics,
                    layout: LayoutMode::Single,
                    fullscreen: false,
                    reduced_motion: false,
                    spotify_offset_ms: 0,
                    preset: Preset::default(),
                    theme: Theme::default(),
                    mix: EffectMix::default(),
                    sleep_timer_min: 0,
                    check_updates: false,
                    party: false,
                    remote: false,
                },
                notice: None,
                screens: Vec::new(),
                update: None,
            }
        }
        fn save_client_id(&self, _: &str) -> Result<(), String> {
            self.ask("save");
            Ok(())
        }
        fn forget_client_id(&self) {}
        fn connect_spotify(&self) {
            self.ask("connect");
        }
        fn disconnect_spotify(&self) {}
        fn choose_playlist(&self) {}
        fn start(&self, request: &StartRequest) -> Result<Session, String> {
            self.ask(format!("start {:?}", request.source));
            Err("no engine here".into())
        }
        fn stop(&self) {}
        fn save_choices(&self, _: &Choices) {}
        fn save_screens(&self, _: &[ScreenSetup]) {}
    }

    #[test]
    fn enter_takes_the_next_step_toward_spotify() {
        let fake = Arc::new(Fake {
            spotify: Mutex::new(SpotifyStatus::NeedsClientId),
            asked: Mutex::default(),
        });
        let mut app = App::new();
        app.insert_resource(Home::new(fake.clone()))
            .insert_resource(Shell {
                running: false,
                has_home: true,
            })
            .init_resource::<InputFocus>()
            .init_resource::<InputFocusVisible>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, enter_key)
            .add_observer(on_activate);
        app.world_mut().spawn(Action::Go);
        app.world_mut().spawn(Action::SaveClientId);
        let input = app
            .world_mut()
            .spawn((ClientIdInput, EditableText::default()))
            .id();
        let other = app.world_mut().spawn(Action::Start(Source::Demo)).id();
        let mut enter = |focus: Option<Entity>, status: SpotifyStatus| {
            *fake.spotify.lock().unwrap() = status;
            let mut f = app.world_mut().resource_mut::<InputFocus>();
            f.clear();
            if let Some(e) = focus {
                f.set(e, bevy::input_focus::FocusCause::Navigated);
            }
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::Enter);
            app.update();
            std::mem::take(&mut *fake.asked.lock().unwrap())
        };
        assert_eq!(enter(Some(input), SpotifyStatus::NeedsClientId), ["save"]);
        assert_eq!(enter(None, SpotifyStatus::Disconnected), ["connect"]);
        // The hidden input may still have the focus.
        let started = ["start Spotify"];
        assert_eq!(enter(Some(input), SpotifyStatus::Connected), started);
        assert_eq!(enter(None, SpotifyStatus::Connected), started);
        assert!(enter(Some(other), SpotifyStatus::Connected).is_empty());
    }
}
