//! Home screen: Spotify connection, source selection and display options.
//! Shown when the app is launched without a subcommand. "Start" asks the
//! [`Backend`] for a session and switches to the visualizer; Esc comes back.

use crate::{Cfg, EngineLink, LayoutMode, Link, RenderConfig, Shell};
use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::input_focus::tab_navigation::{TabGroup, TabIndex};
use bevy::input_focus::{AutoFocus, InputFocus};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::text::EditableText;
use bevy::ui::{InteractionDisabled, Pressed};
use bevy::ui_widgets::{Activate, Button as UiButton, TextInput};
use spotvisual_core::planner::{Amount, EffectKind, EffectMix, PlannerConfig, Preset, Theme};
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
}

impl Home {
    /// Keep a style picked during a session as the home-screen choice.
    pub(crate) fn save_style(&mut self, style: &PlannerConfig) {
        self.choices.preset = style.preset;
        self.choices.theme = style.theme;
        self.backend.save_choices(&self.choices);
    }

    pub(crate) fn new(backend: Arc<dyn Backend>) -> Self {
        let choices = backend.status().choices;
        Self {
            backend,
            choices,
            root: None,
            camera: None,
            message: None,
        }
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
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
}

#[derive(Component)]
struct ClientIdInput;
#[derive(Component)]
struct ClientIdRow;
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
        .add_systems(Update, (refresh_home, scroll_home))
        .add_observer(on_activate);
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
                    "See the sound. Pick a source, then press Start. Esc returns here.",
                    16.0,
                    MUTED,
                ));
                col.spawn((MessageText, label("", 15.0, ACCENT)));

                // Spotify
                col.spawn(card("SPOTIFY")).with_children(|c| {
                    c.spawn((SpotifyStatusText, label("", 18.0, TEXT)));
                    c.spawn((ClientIdRow, row())).with_children(|r| {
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
                        r.spawn(button(Action::Connect, "Log in with Spotify"));
                        r.spawn(button(Action::Disconnect, "Log out"));
                        r.spawn(button(Action::ChangeApp, "Change app ID"));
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

                // Source
                col.spawn(card("PLAY")).with_children(|c| {
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::Start(Source::Spotify), "Spotify (now playing)"));
                        r.spawn(button(Action::Start(Source::Players), "Other players"));
                        r.spawn(button(Action::Start(Source::Playlist), "Local playlist"));
                        r.spawn(button(Action::ChoosePlaylist, "Choose playlist…"));
                        r.spawn(button(Action::Start(Source::Demo), "Demo"));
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
                    c.spawn(row()).with_children(|r| {
                        r.spawn(button(Action::Visual(VisualChoice::Lyrics), "Lyrics"));
                        r.spawn(button(Action::Visual(VisualChoice::Hybrid), "Lyrics + MilkDrop"));
                        r.spawn(button(Action::Visual(VisualChoice::Milkdrop), "MilkDrop"));
                        r.spawn(Node {
                            width: px(14),
                            ..default()
                        });
                        r.spawn(button(Action::Layout(LayoutMode::Single), "One screen"));
                        r.spawn(button(Action::Layout(LayoutMode::SharedCanvas), "Across screens"));
                        r.spawn(button(Action::Layout(LayoutMode::Independent), "Each screen"));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Style", 16.0, TEXT));
                        for p in Preset::ALL {
                            r.spawn(button(Action::Style(p), p.label()));
                        }
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Mix", 16.0, TEXT));
                        for k in EffectKind::ALL {
                            r.spawn(button(Action::Mix(k), k.label()));
                        }
                        r.spawn(label("Click for more, again for off.", 13.0, MUTED));
                    });
                    c.spawn(row()).with_children(|r| {
                        r.spawn(label("Colours", 16.0, TEXT));
                        for t in Theme::ALL {
                            r.spawn(button(Action::Colours(t), t.label()));
                        }
                        r.spawn(Node {
                            width: px(14),
                            ..default()
                        });
                        r.spawn(button(Action::Fullscreen, "Fullscreen"));
                        r.spawn(button(Action::ReducedMotion, "Reduced motion"));
                    });
                });

            });
        })
        .id();
    home.root = Some(root);
    home.camera = Some(camera);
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

#[allow(clippy::type_complexity)]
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
    mut id_row: Query<&mut Node, With<ClientIdRow>>,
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
    if let Ok(mut n) = id_row.single_mut() {
        let display = if needs_id {
            Display::Flex
        } else {
            Display::None
        };
        if n.display != display {
            n.display = display;
        }
    }
    let connected = status.spotify == SpotifyStatus::Connected;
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
            Action::Start(Source::Spotify) => (connected, false),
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
            _ => (true, false),
        };
        if enabled == disabled {
            if enabled {
                commands.entity(e).remove::<InteractionDisabled>();
            } else {
                commands.entity(e).insert(InteractionDisabled);
            }
        }
        if let Action::Mix(k) = *action {
            let caption = mix_label(k, c.mix.get(k));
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
            _ if pressed || hovered.get() => BUTTON_HOVER,
            _ => BUTTON,
        };
        if bg.0 != color {
            bg.0 = color;
        }
        let text = match (enabled, selected) {
            (false, _) => MUTED.with_alpha(0.6),
            (true, true) => BG,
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

fn on_activate(
    ev: On<Activate>,
    actions: Query<&Action>,
    mut home: ResMut<Home>,
    inputs: Query<&EditableText, With<ClientIdInput>>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    let Ok(action) = actions.get(ev.entity) else {
        return;
    };
    tracing::debug!(?action, "home action");
    let backend = home.backend.clone();
    home.message = None;
    match *action {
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
