//! Home screen: Spotify connection, source selection and display options.
//! Shown when the app is launched without a subcommand. "Start" asks the
//! [`Backend`] for a session and switches to the visualizer; Esc comes back.

use crate::dashboard::{self, ScreenBox};
use crate::preview;
use crate::screens::{self, MAX_SCALE, MIN_SCALE, MapView, Screen};
use crate::{Cfg, EngineLink, LayoutMode, Link, RenderConfig, Settings, Shell, SongLook};
use bevy::input_focus::{InputFocus, InputFocusVisible};
use bevy::picking::events::{PointerDrag, PointerDragEnd, PointerPress};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::text::{EditableText, TextEdit};
use bevy::ui::InteractionDisabled;
use bevy::ui_widgets::Activate;
use spotvisual_core::compose::Lettering;
use spotvisual_core::planner::{Amount, EffectKind, EffectMix, Preset, Theme};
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
    fn choose_music_folder(&self, dropped: Option<PathBuf>);
    fn extract(&self, action: ExtractAction);
    /// Keep the AI service for lyric suggestions. An empty key keeps the
    /// saved one.
    fn save_lyrics_api(&self, base: &str, model: &str, key: &str) -> Result<(), String>;
    fn forget_lyrics_key(&self) -> Result<(), String>;
    /// Choose an MP4 destination and export the first song off the UI thread.
    fn export_video(&self, choices: Choices);
    fn start(&self, request: &StartRequest) -> Result<Session, String>;
    fn stop(&self);
    /// Persist the display choices.
    fn save_choices(&self, choices: &Choices);
    /// Persist the arrangement of the monitors.
    fn save_screens(&self, screens: &[ScreenSetup]);
    /// Songs with a look of their own, by track.
    fn song_looks(&self) -> Vec<(String, SongLook)>;
    fn forget_song_look(&self, track: &str);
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
    pub extract: ExtractStatus,
    pub lyrics_api: LyricsApi,
    /// Save dialog or video export is running.
    pub exporting: bool,
    /// Saved arrangement of the monitors.
    pub screens: Vec<ScreenSetup>,
    /// Newer version of the app, when one is out, and its web page.
    pub update: Option<(String, &'static str)>,
}

/// The OpenAI-compatible service for lyric suggestions, without its key.
#[derive(Clone, Debug, Default)]
pub struct LyricsApi {
    pub base: String,
    pub model: String,
    pub key_saved: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractStatus {
    pub path: Option<Arc<std::path::Path>>,
    pub busy: bool,
    pub cancellable: bool,
    pub message: Arc<str>,
    pub transcription_started: Option<std::time::Instant>,
    pub process_log: Arc<str>,
    pub line: Option<ExtractLine>,
    pub suggestion: Option<Arc<str>>,
    pub dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractLine {
    pub index: usize,
    pub total: usize,
    pub start: Arc<str>,
    pub text: Arc<str>,
}

#[derive(Clone, Copy, Debug)]
pub enum Transcriber {
    Local,
    /// Local, with a vocal-separation pass.
    Recover,
    /// Uploads the audio to the AI service.
    Cloud,
}

pub enum ExtractAction {
    Choose,
    Drop(PathBuf),
    Start(Transcriber),
    Cancel,
    Listen,
    Previous,
    Next,
    Edit { start: String, text: String },
    Insert { start: String, text: String },
    Suggest { reference: String },
    Accept,
    Reject,
    Save,
    Discard,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtractField {
    Start,
    Text,
    Reference,
    /// These three are on the settings page.
    Base,
    Model,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtractButton {
    Choose,
    Scan,
    Recover,
    Cloud,
    Cancel,
    Listen,
    Previous,
    Next,
    Edit,
    Insert,
    Suggest,
    Accept,
    Reject,
    Save,
    Discard,
}

/// What the visualizer follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Spotify,
    /// Any other media player on this computer (MPRIS).
    Players,
    Playlist,
    Demo,
}

impl Source {
    /// What this system offers: other players are followed over D-Bus.
    pub const ALL: &[Source] = &[
        Source::Spotify,
        #[cfg(not(any(windows, target_os = "macos")))]
        Source::Players,
        Source::Playlist,
        Source::Demo,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Source::Spotify => "Spotify",
            Source::Players => "Other players",
            Source::Playlist => "Local playlist",
            Source::Demo => "Demo",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualChoice {
    Lyrics,
    Hybrid,
    Milkdrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choices {
    pub source: Source,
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
    /// Font of ordinary lyrics.
    pub lettering: Lettering,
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
    /// Beats follow everything this computer plays.
    pub system_sound: bool,
    /// Visuals wait this long for the speakers; `None` = as usual for them.
    pub beat_delay_ms: Option<u32>,
    /// Offer cloud transcription and AI spelling suggestions for extracted lyrics.
    pub lyrics_ai: bool,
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
    pub(crate) backend: Arc<dyn Backend>,
    pub(crate) choices: Choices,
    pub(crate) root: Option<Entity>,
    pub(crate) camera: Option<Entity>,
    pub(crate) message: Option<String>,
    pub(crate) page: Page,
    pub(crate) menu: Option<Menu>,
    /// Arrangement as saved, unplugged monitors included.
    pub(crate) saved_screens: Vec<ScreenSetup>,
    /// Attached monitors as arranged.
    pub(crate) screens: Vec<Screen>,
    pub(crate) selected: usize,
    /// Kept while dragging, so that the map does not move under the pointer.
    pub(crate) view: MapView,
    pub(crate) dragging: bool,
    /// Songs with a look of their own, by title.
    pub(crate) looks: Vec<(String, SongLook)>,
}

impl Home {
    pub(crate) fn choices(&self) -> &Choices {
        &self.choices
    }

    pub(crate) fn screens(&self) -> &[Screen] {
        &self.screens
    }

    pub(crate) fn shows_preview(&self) -> bool {
        matches!(self.page, Page::Overview | Page::Styles)
    }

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
    pub(crate) fn save_session(&mut self, settings: &Settings) {
        self.choices.party = settings.party;
        if settings.beat_delay_ms.is_some() {
            self.choices.beat_delay_ms = settings.beat_delay_ms;
        }
        self.choices.preset = settings.style.preset;
        self.choices.theme = settings.style.theme;
        self.choices.lettering = settings.lettering;
        self.backend.save_choices(&self.choices);
    }

    pub(crate) fn set_looks(&mut self, mut looks: Vec<(String, SongLook)>) {
        looks.sort_by_key(|(_, l)| l.title.to_lowercase());
        self.looks = looks;
    }

    pub(crate) fn new(backend: Arc<dyn Backend>) -> Self {
        let status = backend.status();
        let looks = backend.song_looks();
        let mut home = Self {
            looks: Vec::new(),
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
            page: Page::default(),
            menu: None,
        };
        home.set_looks(looks);
        home
    }
}

/// A page of the home screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Page {
    #[default]
    Overview,
    Styles,
    Displays,
    Sources,
    Extract,
    Settings,
    Keys,
    About,
}

/// A list that opens under its button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Menu {
    Style,
    Colours,
    Timing,
    Sleep,
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    /// Start the chosen source, or do what it still needs. Also the Enter key.
    Go,
    /// Try the choices on the demo songs, in a window.
    Preview,
    ExportVideo,
    Extract(ExtractButton),
    LyricsAi,
    SaveLyricsApi,
    ForgetLyricsKey,
    Page(Page),
    Menu(Menu),
    Source(Source),
    SaveClientId,
    OpenDashboard,
    Connect,
    Disconnect,
    ChangeApp,
    ChoosePlaylist,
    ChooseFolder,
    Visual(VisualChoice),
    Layout(LayoutMode),
    Fullscreen,
    ReducedMotion,
    Party,
    Remote,
    SystemSound,
    /// Spotify lyric offset in ms.
    Timing(i64),
    /// Nudge it by this many ms.
    TimingBy(i64),
    Style(Preset),
    Colours(Theme),
    Font(Lettering),
    /// Take this song's own look away.
    ForgetLook(usize),
    /// Cycle an effect group: normal, more, off.
    Mix(EffectKind),
    /// Length of the sleep timer in minutes.
    Sleep(u32),
    CheckUpdates,
    OpenUpdate,
    OpenRepository,
    /// Use this monitor or leave it free.
    ScreenOn(usize),
    /// Change the scale of the selected one by percent points.
    ScreenScale(i32),
    /// Move it by canvas pixels.
    ScreenMove(i32, i32),
    /// Forget the arrangement and use the detected one.
    ScreenReset,
}

#[derive(Component)]
pub(crate) struct ClientIdInput;

type ExtractFields<'w, 's> =
    Query<'w, 's, (&'static ExtractField, &'static mut EditableText), Without<ClientIdInput>>;

fn typed(fields: &ExtractFields, key: ExtractField) -> String {
    fields
        .iter()
        .find(|(f, _)| **f == key)
        .map_or_else(String::new, |(_, text)| text.value().to_string())
}

pub(crate) fn plugin(app: &mut App) {
    dashboard::plugin(app);
    app.add_systems(PostStartup, preview::setup)
        .add_systems(Update, (enter_key, close_menu, drop_music, preview::draw))
        .add_observer(on_activate)
        .add_observer(on_screen_press)
        .add_observer(on_screen_drag)
        .add_observer(on_screen_drop);
}

fn drop_music(
    mut drops: MessageReader<bevy::window::FileDragAndDrop>,
    shell: Res<Shell>,
    mut home: ResMut<Home>,
) {
    let path = drops
        .read()
        .filter_map(|event| match event {
            bevy::window::FileDragAndDrop::DroppedFile { path_buf, .. } if !shell.running => {
                Some(path_buf)
            }
            _ => None,
        })
        .last();
    if let Some(path) = path
        && !path.is_dir()
    {
        if home.page == Page::Extract {
            home.backend.extract(ExtractAction::Drop(path.clone()));
        }
    } else if let Some(folder) = path {
        home.choices.source = Source::Playlist;
        home.backend.save_choices(&home.choices);
        home.message = None;
        home.backend.choose_music_folder(Some(folder.clone()));
    }
}

fn on_screen_press(ev: On<PointerPress>, boxes: Query<&ScreenBox>, mut home: ResMut<Home>) {
    if let Ok(b) = boxes.get(ev.entity) {
        home.selected = b.0;
    }
}

fn on_screen_drag(
    ev: On<PointerDrag>,
    boxes: Query<&ScreenBox>,
    mut home: ResMut<Home>,
    ui_scale: Res<UiScale>,
) {
    let Ok(b) = boxes.get(ev.entity) else { return };
    let step = ev.delta / (home.view.k * ui_scale.0);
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

/// A button that changes the arrangement of the monitors.
fn change_screen(home: &mut Home, action: Action) {
    if let Action::ScreenOn(i) = action {
        home.selected = i;
    }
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
        Action::ScreenOn(_) if s.setup.on && !others_on => {
            home.message = Some("At least one screen has to stay on.".into());
            return;
        }
        Action::ScreenOn(_) => s.setup.on = !s.setup.on,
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

/// Enter saves the client ID or AI settings being typed, and otherwise starts.
/// A button reached with Tab handles the key itself.
fn enter_key(
    keys: Res<ButtonInput<KeyCode>>,
    shell: Res<Shell>,
    home: Res<Home>,
    focus: Res<InputFocus>,
    inputs: Query<(Has<ClientIdInput>, Option<&ExtractField>), With<EditableText>>,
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
    let wanted = match focused.and_then(|e| inputs.get(e).ok()) {
        Some((true, _)) if home.backend.status().spotify == SpotifyStatus::NeedsClientId => {
            Action::SaveClientId
        }
        Some((_, Some(ExtractField::Base | ExtractField::Model | ExtractField::Key)))
            if home.page == Page::Settings =>
        {
            Action::SaveLyricsApi
        }
        // Lyrics being corrected must not start the show.
        Some((_, Some(_))) if home.page == Page::Extract => return,
        _ => Action::Go,
    };
    for (entity, action, disabled) in &buttons {
        if *action == wanted && !disabled {
            commands.trigger(Activate { entity });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn on_activate(
    ev: On<Activate>,
    actions: Query<&Action>,
    mut home: ResMut<Home>,
    inputs: Query<&EditableText, With<ClientIdInput>>,
    mut extraction: ExtractFields,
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
    let open = home.menu.take();
    match *action {
        Action::Go => match next_step(home.choices.source, &backend.status()) {
            Step::Start => start(&mut home, &mut commands, false),
            Step::LogIn => backend.connect_spotify(),
            Step::SetUp => home.page = Page::Sources,
            Step::ChoosePlaylist => backend.choose_playlist(),
            Step::Wait => {}
        },
        Action::Preview => start(&mut home, &mut commands, true),
        Action::ExportVideo => backend.export_video(home.choices),
        Action::Extract(button) => {
            let field = |key| typed(&extraction, key);
            use ExtractButton as B;
            backend.extract(match button {
                B::Choose => ExtractAction::Choose,
                B::Scan => ExtractAction::Start(Transcriber::Local),
                B::Recover => ExtractAction::Start(Transcriber::Recover),
                B::Cloud => ExtractAction::Start(Transcriber::Cloud),
                B::Cancel => ExtractAction::Cancel,
                B::Listen => ExtractAction::Listen,
                B::Previous => ExtractAction::Previous,
                B::Next => ExtractAction::Next,
                B::Edit => ExtractAction::Edit {
                    start: field(ExtractField::Start),
                    text: field(ExtractField::Text),
                },
                B::Insert => ExtractAction::Insert {
                    start: field(ExtractField::Start),
                    text: field(ExtractField::Text),
                },
                B::Suggest => ExtractAction::Suggest {
                    reference: field(ExtractField::Reference),
                },
                B::Accept => ExtractAction::Accept,
                B::Reject => ExtractAction::Reject,
                B::Save => ExtractAction::Save,
                B::Discard => ExtractAction::Discard,
            });
        }
        Action::SaveLyricsApi => {
            let field = |key| typed(&extraction, key);
            let saved = backend.save_lyrics_api(
                &field(ExtractField::Base),
                &field(ExtractField::Model),
                &field(ExtractField::Key),
            );
            home.message = Some(match saved {
                Ok(()) => {
                    // The key does not stay on screen.
                    for (field, mut text) in &mut extraction {
                        if *field == ExtractField::Key {
                            text.queue_edit(TextEdit::SelectAll);
                            text.queue_edit(TextEdit::Backspace);
                        }
                    }
                    "AI settings saved.".into()
                }
                Err(e) => e,
            });
            focus.clear();
        }
        Action::ForgetLyricsKey => {
            home.message = Some(match backend.forget_lyrics_key() {
                Ok(()) => "API key removed.".into(),
                Err(e) => e,
            });
        }
        Action::Page(p) => home.page = p,
        Action::Menu(m) => home.menu = (open != Some(m)).then_some(m),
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
        Action::OpenUpdate => {
            if let Some((_, page)) = backend.status().update {
                open_url(page);
            }
        }
        Action::OpenRepository => open_url(env!("CARGO_PKG_REPOSITORY")),
        Action::OpenDashboard => open_url("https://developer.spotify.com/dashboard"),
        Action::Connect => backend.connect_spotify(),
        Action::Disconnect => backend.disconnect_spotify(),
        Action::ChangeApp => backend.forget_client_id(),
        Action::ChoosePlaylist => backend.choose_playlist(),
        Action::ChooseFolder => {
            home.choices.source = Source::Playlist;
            backend.save_choices(&home.choices);
            backend.choose_music_folder(None);
        }
        Action::ForgetLook(i) => {
            if i < home.looks.len() {
                let (track, _) = home.looks.remove(i);
                backend.forget_song_look(&track);
            }
        }
        a @ (Action::ScreenOn(_)
        | Action::ScreenScale(_)
        | Action::ScreenMove(..)
        | Action::ScreenReset) => change_screen(&mut home, a),
        a => {
            choose(&mut home.choices, a);
            backend.save_choices(&home.choices);
        }
    }
}

/// Apply a button that sets one of the saved choices.
fn choose(c: &mut Choices, action: Action) {
    match action {
        Action::Source(s) => c.source = s,
        Action::Visual(v) => c.visual = v,
        Action::Layout(l) => c.layout = l,
        Action::Fullscreen => c.fullscreen = !c.fullscreen,
        Action::ReducedMotion => c.reduced_motion = !c.reduced_motion,
        Action::Party => c.party = !c.party,
        Action::Remote => c.remote = !c.remote,
        Action::SystemSound => c.system_sound = !c.system_sound,
        Action::CheckUpdates => c.check_updates = !c.check_updates,
        Action::LyricsAi => c.lyrics_ai = !c.lyrics_ai,
        Action::Style(p) => c.preset = p,
        Action::Colours(t) => c.theme = t,
        Action::Font(f) => c.lettering = f,
        Action::Mix(k) => {
            let next = c.mix.get(k).next();
            c.mix.set(k, next);
        }
        Action::Sleep(m) => c.sleep_timer_min = m,
        Action::Timing(ms) => c.spotify_offset_ms = ms,
        Action::TimingBy(d) => {
            c.spotify_offset_ms = (c.spotify_offset_ms + d).clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS);
        }
        _ => {}
    }
}

/// What the start button does for the chosen source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    Start,
    LogIn,
    /// Spotify needs a client ID first.
    SetUp,
    /// The login is open in the browser.
    Wait,
    ChoosePlaylist,
}

pub(crate) fn next_step(source: Source, status: &HomeStatus) -> Step {
    match (source, &status.spotify) {
        (Source::Playlist, _) if status.playlist.is_none() => Step::ChoosePlaylist,
        (Source::Spotify, SpotifyStatus::NeedsClientId) => Step::SetUp,
        (Source::Spotify, SpotifyStatus::Connecting) => Step::Wait,
        (Source::Spotify, SpotifyStatus::Connected) => Step::Start,
        (Source::Spotify, _) => Step::LogIn,
        _ => Step::Start,
    }
}

fn start(home: &mut Home, commands: &mut Commands, preview: bool) {
    let mut request = StartRequest {
        source: home.choices.source,
        choices: home.choices,
    };
    if preview {
        request.source = Source::Demo;
        request.choices.fullscreen = false;
    }
    match home.backend.start(&request) {
        Ok(session) => commands.queue(move |world: &mut World| begin_session(world, session)),
        Err(e) => home.message = Some(e),
    }
}

/// A click next to an open list, or Esc, closes it.
fn close_menu(
    mut home: ResMut<Home>,
    shell: Res<Shell>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Query<&Hovered, With<Action>>,
) {
    let outside = mouse.just_pressed(MouseButton::Left) && !buttons.iter().any(|h| h.get());
    if !shell.running && home.menu.is_some() && (outside || keys.just_pressed(KeyCode::Escape)) {
        home.menu = None;
    }
}

pub(crate) fn mix_label(k: EffectKind, a: Amount) -> String {
    match a {
        Amount::Off => format!("{}: off", k.label()),
        Amount::Normal => k.label().into(),
        Amount::More => format!("{}: more", k.label()),
    }
}

/// Same bound as the config file and the in-session arrow keys.
const MAX_OFFSET_MS: i64 = 10_000;

pub(crate) fn offset_label(ms: i64) -> String {
    match ms {
        0 => "0 ms".into(),
        m if m > 0 => format!("+{m} ms (earlier)"),
        m => format!("{m} ms (later)"),
    }
}

/// Open a web page in the user's browser.
pub fn open_url(url: &str) {
    let (command, first): (_, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    let _ = std::process::Command::new(command)
        .args(first)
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
    // As changed in the session.
    let looks = world.resource::<Link>().0.lock().ok().and_then(|l| {
        let all = l.looks.as_ref()?.saved.iter();
        Some(
            all.filter_map(|(k, v)| Some((k.clone(), v.clone()?)))
                .collect(),
        )
    });
    if let Some(looks) = looks {
        world.resource_mut::<Home>().set_looks(looks);
    }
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
                    source: Source::Spotify,
                    visual: VisualChoice::Lyrics,
                    layout: LayoutMode::Single,
                    fullscreen: false,
                    reduced_motion: false,
                    spotify_offset_ms: 0,
                    preset: Preset::default(),
                    theme: Theme::default(),
                    lettering: Lettering::default(),
                    mix: EffectMix::default(),
                    sleep_timer_min: 0,
                    check_updates: false,
                    party: false,
                    remote: false,
                    system_sound: false,
                    beat_delay_ms: None,
                    lyrics_ai: false,
                },
                lyrics_api: LyricsApi::default(),
                notice: None,
                exporting: false,
                extract: ExtractStatus::default(),
                screens: Vec::new(),
                update: None,
            }
        }
        fn extract(&self, _: ExtractAction) {}
        fn save_lyrics_api(&self, base: &str, model: &str, key: &str) -> Result<(), String> {
            self.ask(format!("api {base} {model} {key}"));
            Ok(())
        }
        fn forget_lyrics_key(&self) -> Result<(), String> {
            Ok(())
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
        fn choose_music_folder(&self, path: Option<PathBuf>) {
            self.ask(path.map_or_else(|| "choose folder".into(), |p| p.display().to_string()));
        }
        fn export_video(&self, _: Choices) {}
        fn start(&self, request: &StartRequest) -> Result<Session, String> {
            self.ask(format!("start {:?}", request.source));
            Err("no engine here".into())
        }
        fn stop(&self) {}
        fn save_choices(&self, _: &Choices) {}
        fn save_screens(&self, _: &[ScreenSetup]) {}
        fn song_looks(&self) -> Vec<(String, SongLook)> {
            Vec::new()
        }
        fn forget_song_look(&self, _: &str) {}
    }

    #[test]
    fn dropped_folder_becomes_source_only_on_home_screen() {
        use bevy::window::FileDragAndDrop;
        let fake = Arc::new(Fake {
            spotify: Mutex::new(SpotifyStatus::Connected),
            asked: Mutex::default(),
        });
        let mut app = App::new();
        app.add_message::<FileDragAndDrop>()
            .insert_resource(Home::new(fake.clone()))
            .insert_resource(Shell {
                running: false,
                has_home: true,
            })
            .add_systems(Update, drop_music);
        let window = app.world_mut().spawn_empty().id();
        let path = std::env::current_dir().unwrap();
        let drop = FileDragAndDrop::DroppedFile {
            window,
            path_buf: path.clone(),
        };
        app.world_mut().write_message(drop.clone());
        app.update();
        assert_eq!(
            app.world().resource::<Home>().choices.source,
            Source::Playlist
        );
        assert_eq!(*fake.asked.lock().unwrap(), [path.display().to_string()]);
        app.world_mut().resource_mut::<Shell>().running = true;
        app.world_mut().write_message(drop);
        app.update();
        assert_eq!(*fake.asked.lock().unwrap(), [path.display().to_string()]);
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
        let other = app.world_mut().spawn(Action::Source(Source::Demo)).id();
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

    #[test]
    fn enter_saves_ai_settings_and_never_starts_from_a_lyric_field() {
        let fake = Arc::new(Fake {
            spotify: Mutex::new(SpotifyStatus::Connected),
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
        let world = app.world_mut();
        world.spawn(Action::Go);
        world.spawn(Action::SaveLyricsApi);
        world.spawn((ExtractField::Base, EditableText::new("url")));
        world.spawn((ExtractField::Model, EditableText::new("model")));
        let key = world
            .spawn((ExtractField::Key, EditableText::new("secret")))
            .id();
        let lyric = world
            .spawn((ExtractField::Text, EditableText::new("words")))
            .id();
        let mut enter = |focus: Entity, page: Page| {
            app.world_mut().resource_mut::<Home>().page = page;
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(focus, bevy::input_focus::FocusCause::Navigated);
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::Enter);
            app.update();
            std::mem::take(&mut *fake.asked.lock().unwrap())
        };
        assert_eq!(enter(key, Page::Settings), ["api url model secret"]);
        assert!(enter(lyric, Page::Extract).is_empty());
        let text = app.world().get::<EditableText>(key).unwrap();
        assert!(
            text.pending_edits
                .ends_with(&[TextEdit::SelectAll, TextEdit::Backspace]),
            "the key stays on screen"
        );
    }

    #[test]
    fn start_button_does_what_the_source_needs() {
        let mut status = Fake {
            spotify: Mutex::new(SpotifyStatus::NeedsClientId),
            asked: Mutex::default(),
        }
        .status();
        assert_eq!(next_step(Source::Spotify, &status), Step::SetUp);
        assert_eq!(next_step(Source::Demo, &status), Step::Start);
        assert_eq!(next_step(Source::Players, &status), Step::Start);
        assert_eq!(next_step(Source::Playlist, &status), Step::ChoosePlaylist);
        status.playlist = Some("/music/list.json".into());
        assert_eq!(next_step(Source::Playlist, &status), Step::Start);
        status.spotify = SpotifyStatus::Error("denied".into());
        assert_eq!(next_step(Source::Spotify, &status), Step::LogIn);
    }
}
