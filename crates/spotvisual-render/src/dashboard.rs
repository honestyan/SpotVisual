//! How the home screen looks: a sidebar, a header with the start button and
//! one page at a time. [`crate::home`] holds what the buttons do.

use crate::home::{
    Action, ClientIdInput, ExtractButton, ExtractField, ExtractLine, Home, HomeStatus, LyricsApi,
    Menu, Page, Source, SpotifyStatus, Step, VisualChoice, mix_label, next_step, offset_label,
};
use crate::preview::Preview;
use crate::screens::{self, MapView};
use crate::{KEYS, LayoutMode, Shell, SleepTimer};
use bevy::ecs::hierarchy::ChildSpawnerCommands;
use bevy::image::{CompressedImageFormats, ImageSampler, ImageType};
use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::input_focus::tab_navigation::{TabGroup, TabIndex};
use bevy::input_focus::{InputFocus, InputFocusVisible};
use bevy::picking::hover::Hovered;
use bevy::prelude::*;
use bevy::text::{EditableText, TextEdit};
use bevy::ui::{InteractionDisabled, Pressed};
use bevy::ui_widgets::{Button as UiButton, TextInput};
use bevy::window::{Monitor, PrimaryWindow};
use spotvisual_core::compose::Lettering;
use spotvisual_core::planner::{Amount, EffectKind, Preset, Theme};

const BG: Color = Color::srgb(0.047, 0.047, 0.075);
const CARD: Color = Color::srgb(0.086, 0.086, 0.130);
const CONTROL: Color = Color::srgb(0.114, 0.114, 0.165);
const HOVER: Color = Color::srgb(0.17, 0.17, 0.24);
const EDGE: Color = Color::srgb(0.18, 0.18, 0.26);
const TEXT: Color = Color::srgb(0.957, 0.957, 0.973);
const MUTED: Color = Color::srgb(0.68, 0.68, 0.76);
const LIME: Color = Color::srgb(0.776, 1.0, 0.10);
const VIOLET: Color = Color::srgb(0.72, 0.58, 1.0);
const PURPLE: Color = Color::srgb(0.255, 0.133, 0.475);

/// Window size the measures below are made for. Other sizes scale them.
const DESIGN: Vec2 = Vec2::new(1586.0, 992.0);

/// Icons of the Lucide font (ISC).
mod icon {
    pub const OVERVIEW: &str = "\u{e1c1}";
    pub const STYLES: &str = "\u{e412}";
    pub const DISPLAY: &str = "\u{e11d}";
    pub const LAPTOP: &str = "\u{e1cd}";
    pub const MUSIC: &str = "\u{e122}";
    pub const GEAR: &str = "\u{e154}";
    pub const KEYBOARD: &str = "\u{e284}";
    pub const INFO: &str = "\u{e0f9}";
    pub const PLAY: &str = "\u{e13c}";
    pub const OPEN: &str = "\u{e0b9}";
    pub const LAYERS: &str = "\u{e529}";
    pub const LIST: &str = "\u{e106}";
    pub const MOON: &str = "\u{e11e}";
    pub const TIMER: &str = "\u{e1e0}";
    pub const TARGET: &str = "\u{e0ac}";
    pub const DOWN: &str = "\u{e06d}";
    pub const RIGHT: &str = "\u{e06f}";
    pub const PHONE: &str = "\u{e163}";
    pub const PARTY: &str = "\u{e343}";
    pub const DOWNLOAD: &str = "\u{e0b2}";
    pub const FULLSCREEN: &str = "\u{e112}";
    pub const CALM: &str = "\u{e1b0}";
}

const UI_FONT: &[u8] = include_bytes!("../../../assets/fonts/Inter-Medium.otf");
const BOLD_FONT: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold-latin.ttf");
const ICON_FONT: &[u8] = include_bytes!("../../../assets/fonts/lucide-subset.ttf");
const LOGO: &[u8] = include_bytes!("../../../assets/ui/logo.png");
const SPOTIFY: &[u8] = include_bytes!("../../../assets/ui/spotify.png");
const HYBRID: &[u8] = include_bytes!("../../../assets/ui/hybrid.png");
const MILKDROP: &[u8] = include_bytes!("../../../assets/ui/milkdrop.png");

/// Fonts and pictures of the home screen.
#[derive(Resource, Clone)]
struct Kit {
    bold: Handle<Font>,
    icons: Handle<Font>,
    display: Handle<Font>,
    faces: Vec<bevy::text::FontSource>,
    logo: Handle<Image>,
    spotify: Handle<Image>,
    hybrid: Handle<Image>,
    milkdrop: Handle<Image>,
}

/// How a button is coloured.
#[derive(Component, Clone, Copy, PartialEq)]
enum Look {
    Nav,
    Primary,
    Plain,
    /// One of several choices side by side.
    Segment,
    /// A tile or chip that gets a lime edge.
    Tile,
    /// A line of an open list, or a link.
    Item,
    Switch,
}

/// The moving part of a switch.
#[derive(Component)]
struct Knob(Action);
/// Text that keeps its colour when its button changes.
#[derive(Component)]
struct Fixed;
/// Text that follows the state of the app.
#[derive(Component, Clone, Copy)]
enum Live {
    PageTitle,
    PageHint,
    Go,
    Spotify,
    SourceState,
    Playlist,
    ExtractPath,
    ExtractMessage,
    ExtractWorking,
    ExtractLog,
    ExtractLine,
    ExtractSuggestion,
    LyricsApi,
    LyricsKey,
    Message,
    Style,
    Colours,
    Timing,
    Sleep,
    Displays,
    Screen,
    Layout,
    Update,
    Mix(EffectKind),
}
/// Parts that show only when they are of use.
#[derive(Component, Clone, Copy)]
enum When {
    Page(Page),
    Menu(Menu),
    NeedsClientId,
    HasClientId,
    LoggedOut,
    LoggedIn,
    UpdateOut,
    Message,
    NoMilkdrop,
    HasLooks,
    ExportVideo,
    ExtractReview,
    ExtractSuggestion,
    ExtractWorking,
    ExtractLog,
    LyricsAi,
    LyricsKeySaved,
}
/// A page that can be longer than the window.
#[derive(Component)]
struct Scrolls;
/// A box with the monitors, and one monitor in it.
#[derive(Component)]
struct ScreenMap;
#[derive(Component)]
pub(crate) struct ScreenBox(pub usize);
/// A list with a line for each monitor.
#[derive(Component)]
struct ScreenList;
/// A list with a line for each song that has its own look.
#[derive(Component)]
struct LookList;
/// The monitors of the live preview.
#[derive(Component)]
struct PreviewBox;
#[derive(Component)]
struct PreviewScreen(usize);
#[derive(Component)]
struct PreviewPicture(usize);
#[derive(Component)]
struct PreviewArt;
/// Two colours of the chosen family.
#[derive(Component)]
struct Swatch(usize);

pub(crate) fn plugin(app: &mut App) {
    let _ = app
        .world_mut()
        .resource_mut::<Assets<Font>>()
        .insert(AssetId::default(), Font::from_bytes(UI_FONT.to_vec()));
    app.add_systems(PostStartup, spawn).add_systems(
        Update,
        (
            fit_window,
            refresh_screens,
            refresh_looks,
            refresh_preview,
            refresh_extract,
            refresh,
            scroll,
        )
            .chain(),
    );
}

fn picture(bytes: &[u8]) -> Image {
    Image::from_buffer(
        bytes,
        ImageType::Extension("png"),
        CompressedImageFormats::NONE,
        true,
        ImageSampler::linear(),
        bevy::asset::RenderAssetUsages::RENDER_WORLD,
    )
    .expect("the bundled pictures are valid")
}

// --------------------------------------------------------------------------- building blocks

type Parent<'a> = ChildSpawnerCommands<'a>;

fn label(text: impl Into<String>, size: f32, color: Color) -> impl Bundle {
    (
        Text::new(text),
        TextFont::from_font_size(size),
        TextColor(color),
    )
}

/// A text field of the lyric review or its settings.
fn input(parent: &mut Parent<'_>, field: ExtractField, initial: &str, width: Val) {
    parent.spawn((
        field,
        TextInput,
        TabIndex(0),
        EditableText::new(initial),
        TextFont::from_font_size(16.0),
        TextColor(TEXT),
        Node {
            width,
            padding: UiRect::all(px(10)),
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(9)),
            ..default()
        },
        BorderColor::all(VIOLET),
        BackgroundColor(BG),
    ));
}

/// Text of a button: always on one line.
fn caption(text: impl Into<String>, size: f32) -> impl Bundle {
    (label(text, size, TEXT), TextLayout::no_wrap())
}

fn row(gap: f32) -> Node {
    Node {
        align_items: AlignItems::Center,
        column_gap: px(gap),
        row_gap: px(gap),
        ..default()
    }
}

fn wrap(gap: f32) -> Node {
    Node {
        flex_wrap: FlexWrap::Wrap,
        ..row(gap)
    }
}

fn column(gap: f32) -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        row_gap: px(gap),
        ..default()
    }
}

/// Space inside and size of a normal button.
fn pad(x: f32, y: f32) -> Node {
    Node {
        padding: UiRect::axes(px(x), px(y)),
        column_gap: px(12),
        justify_content: JustifyContent::Center,
        align_items: AlignItems::Center,
        ..default()
    }
}

impl Kit {
    fn icon(&self, glyph: &str, size: f32, color: Color) -> impl Bundle + use<> {
        (
            Text::new(glyph),
            TextFont::from(self.icons.clone()).with_font_size(FontSize::Px(size)),
            TextColor(color),
        )
    }

    fn bold(&self, text: &str, size: f32) -> impl Bundle + use<> {
        (
            Text::new(text),
            TextFont::from(self.bold.clone()).with_font_size(FontSize::Px(size)),
            TextColor(TEXT),
        )
    }

    fn card<'a>(
        &self,
        parent: &'a mut Parent<'_>,
        node: Node,
        glyph: &str,
        title: &str,
        body: impl FnOnce(&mut Parent<'_>),
    ) -> EntityCommands<'a> {
        let mut card = parent.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(14),
                padding: UiRect::all(px(18)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(14)),
                ..node
            },
            BackgroundColor(CARD),
            BorderColor::all(EDGE),
        ));
        card.with_children(|c| {
            if !title.is_empty() {
                c.spawn(row(16.0)).with_children(|r| {
                    r.spawn(self.icon(glyph, 26.0, TEXT));
                    r.spawn(self.bold(title, 23.0));
                });
            }
            body(c);
        });
        card
    }

    /// Icon and caption; either may be empty.
    fn button(&self, parent: &mut Parent<'_>, action: Action, look: Look, icon: &str, text: &str) {
        press(parent, action, look, pad(18.0, 11.0), |b| {
            if !icon.is_empty() {
                b.spawn(self.icon(icon, 20.0, TEXT));
            }
            if !text.is_empty() {
                b.spawn(caption(text, 16.0));
            }
        });
    }

    fn switch(&self, parent: &mut Parent<'_>, action: Action) {
        let node = Node {
            width: px(38),
            height: px(22),
            flex_shrink: 0.0,
            ..default()
        };
        press(parent, action, Look::Switch, node, |b| {
            b.spawn((
                Knob(action),
                Node {
                    position_type: PositionType::Absolute,
                    width: px(16),
                    height: px(16),
                    top: px(2),
                    left: px(2),
                    border_radius: BorderRadius::MAX,
                    ..default()
                },
                BackgroundColor(BG),
            ));
        });
    }

    /// A line of a settings card: what it is, what it does, and a switch.
    fn setting(&self, parent: &mut Parent<'_>, action: Action, icon: &str, name: &str, hint: &str) {
        parent
            .spawn(Node {
                justify_content: JustifyContent::SpaceBetween,
                ..row(24.0)
            })
            .with_children(|r| {
                r.spawn(row(16.0)).with_children(|r| {
                    r.spawn(self.icon(icon, 22.0, VIOLET));
                    r.spawn(column(3.0)).with_children(|c| {
                        c.spawn(label(name, 17.0, TEXT));
                        c.spawn(label(hint, 14.0, MUTED));
                    });
                });
                self.switch(r, action);
            });
    }

    /// A button with the current value that opens a list of all of them.
    #[allow(clippy::too_many_arguments)]
    fn menu(
        &self,
        parent: &mut Parent<'_>,
        menu: Menu,
        look: Look,
        width: f32,
        upward: bool,
        face: impl FnOnce(&mut Parent<'_>),
        items: &[(Action, String)],
    ) {
        parent
            .spawn(Node {
                min_width: px(width),
                ..column(0.0)
            })
            .with_children(|m| {
                let node = Node {
                    justify_content: JustifyContent::SpaceBetween,
                    ..pad(14.0, 8.0)
                };
                press(m, Action::Menu(menu), look, node, |b| {
                    face(b);
                    b.spawn(self.icon(icon::DOWN, 18.0, TEXT));
                });
                let (top, bottom) = if upward {
                    (auto(), percent(108))
                } else {
                    (percent(108), auto())
                };
                m.spawn((
                    When::Menu(menu),
                    GlobalZIndex(10),
                    Node {
                        position_type: PositionType::Absolute,
                        top,
                        bottom,
                        left: px(0),
                        min_width: percent(100),
                        padding: UiRect::all(px(6)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(10)),
                        display: Display::None,
                        ..column(2.0)
                    },
                    BackgroundColor(CONTROL),
                    BorderColor::all(VIOLET),
                ))
                .with_children(|l| {
                    for (action, text) in items {
                        let node = Node {
                            justify_content: JustifyContent::Start,
                            ..pad(12.0, 7.0)
                        };
                        press(l, *action, Look::Item, node, |b| {
                            b.spawn(caption(text.clone(), 16.0));
                        });
                    }
                });
            });
    }

    fn sleep_menu(&self, parent: &mut Parent<'_>, look: Look, upward: bool) {
        let items: Vec<(Action, String)> = SleepTimer::STEPS
            .iter()
            .map(|m| (Action::Sleep(*m), sleep_label(*m)))
            .collect();
        let face = |b: &mut Parent<'_>| {
            b.spawn(row(10.0)).with_children(|r| {
                r.spawn(self.icon(icon::MOON, 18.0, TEXT));
                r.spawn((Live::Sleep, caption("", 14.0)));
            });
        };
        self.menu(parent, Menu::Sleep, look, 150.0, upward, face, &items);
    }

    /// The three kinds of picture as tiles.
    fn visual_tiles(&self, parent: &mut Parent<'_>) {
        let row = Node {
            width: percent(100),
            ..row(10.0)
        };
        parent.spawn(row).with_children(|r| {
            for (v, art, name) in [
                (VisualChoice::Lyrics, &self.hybrid, "Lyrics"),
                (VisualChoice::Hybrid, &self.hybrid, "Lyrics + MilkDrop"),
                (VisualChoice::Milkdrop, &self.milkdrop, "MilkDrop"),
            ] {
                let node = Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_basis: px(0),
                    row_gap: px(9),
                    padding: UiRect::new(px(3), px(3), px(3), px(11)),
                    align_items: AlignItems::Center,
                    ..default()
                };
                press(r, Action::Visual(v), Look::Tile, node, |b| {
                    b.spawn((
                        Node {
                            width: percent(100),
                            height: px(90),
                            align_items: AlignItems::Center,
                            justify_content: JustifyContent::Center,
                            border_radius: BorderRadius::all(px(8)),
                            overflow: Overflow::clip(),
                            ..default()
                        },
                        ImageNode {
                            image: art.clone(),
                            image_mode: NodeImageMode::Stretch,
                            color: match v {
                                VisualChoice::Lyrics => Color::srgb(0.55, 0.45, 0.7),
                                _ => Color::WHITE,
                            },
                            ..default()
                        },
                        Pickable::IGNORE,
                    ))
                    .with_children(|a| {
                        if v == VisualChoice::Lyrics {
                            a.spawn((
                                Text::new("Aa"),
                                TextFont::from(self.display.clone())
                                    .with_font_size(FontSize::Px(50.0)),
                                TextColor(LIME),
                            ));
                        }
                    });
                    b.spawn(label(name, 15.0, TEXT));
                });
            }
        });
        parent.spawn((
            When::NoMilkdrop,
            label(
                if cfg!(any(windows, target_os = "macos")) {
                    "MilkDrop is only available on Linux for now."
                } else {
                    "MilkDrop needs the projectM library (see README)."
                },
                13.0,
                MUTED,
            ),
        ));
    }

    fn layout_buttons(&self, parent: &mut Parent<'_>) {
        parent
            .spawn((
                Node {
                    width: percent(100),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(10)),
                    ..default()
                },
                BackgroundColor(CONTROL),
                BorderColor::all(EDGE),
            ))
            .with_children(|r| {
                for (l, name) in [
                    (LayoutMode::Single, "One screen"),
                    (LayoutMode::SharedCanvas, "Across screens"),
                    (LayoutMode::Independent, "Each screen"),
                ] {
                    let node = Node {
                        flex_grow: 1.0,
                        flex_basis: px(0),
                        ..pad(6.0, 9.0)
                    };
                    press(r, Action::Layout(l), Look::Segment, node, |b| {
                        b.spawn(caption(name, 16.0));
                    });
                }
            });
    }

    fn map(&self, parent: &mut Parent<'_>, height: f32, grow: f32) {
        parent.spawn((
            ScreenMap,
            Node {
                width: percent(100),
                height: px(height),
                flex_grow: grow,
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(10)),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(BG),
            BorderColor::all(EDGE),
        ));
        parent.spawn((
            ScreenList,
            Node {
                width: percent(100),
                ..column(9.0)
            },
        ));
    }

    fn preview(&self, parent: &mut Parent<'_>, node: Node) {
        let grow = Node {
            flex_grow: 1.0,
            ..node
        };
        self.card(parent, grow, "", "", |c| {
            c.spawn(Node {
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Start,
                ..default()
            })
            .with_children(|r| {
                r.spawn(Node {
                    align_items: AlignItems::Start,
                    ..row(18.0)
                })
                .with_children(|r| {
                    r.spawn(self.icon(icon::PLAY, 28.0, VIOLET));
                    r.spawn(Node {
                        align_items: AlignItems::Start,
                        ..column(6.0)
                    })
                    .with_children(|t| {
                        t.spawn(self.bold("Live preview", 24.0));
                        t.spawn((
                            Node {
                                padding: UiRect::axes(px(12), px(4)),
                                border_radius: BorderRadius::MAX,
                                ..default()
                            },
                            BackgroundColor(PURPLE),
                        ))
                        .with_child((Live::Layout, label("", 14.0, TEXT)));
                    });
                });
                r.spawn(row(8.0)).with_children(|actions| {
                    actions
                        .spawn((When::ExportVideo, Node::default()))
                        .with_children(|b| {
                            self.button(b, Action::ExportVideo, Look::Plain, "", "Export video…");
                        });
                    self.button(actions, Action::Preview, Look::Plain, icon::OPEN, "Preview");
                });
            });
            c.spawn((
                PreviewBox,
                Node {
                    flex_grow: 1.0,
                    flex_basis: px(0),
                    ..default()
                },
            ));
        });
    }
}

/// A button: `node` for its size, `content` for what is on it.
fn press(
    parent: &mut Parent<'_>,
    action: Action,
    look: Look,
    node: Node,
    content: impl FnOnce(&mut Parent<'_>),
) {
    let radius = match look {
        Look::Switch => BorderRadius::MAX,
        _ => BorderRadius::all(px(9)),
    };
    let border = match look {
        Look::Nav => UiRect::left(px(3)),
        Look::Tile => UiRect::all(px(2)),
        _ => UiRect::all(px(1)),
    };
    parent
        .spawn((
            UiButton,
            TabIndex(0),
            action,
            look,
            Hovered::default(),
            Node {
                border,
                border_radius: radius,
                ..node
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(Color::NONE),
        ))
        .with_children(content);
}

fn sleep_label(minutes: u32) -> String {
    match minutes {
        0 => "Sleep timer: off".into(),
        m => format!("Sleep timer: {m} min"),
    }
}

// --------------------------------------------------------------------------- pages

#[allow(clippy::too_many_arguments)]
fn spawn(
    mut commands: Commands,
    mut home: ResMut<Home>,
    shell: Res<Shell>,
    font: Res<crate::FontHandle>,
    faces: Res<crate::Faces>,
    mut fonts: ResMut<Assets<Font>>,
    mut images: ResMut<Assets<Image>>,
) {
    if shell.running {
        return;
    }
    let kit = Kit {
        bold: fonts.add(Font::from_bytes(BOLD_FONT.to_vec())),
        icons: fonts.add(Font::from_bytes(ICON_FONT.to_vec())),
        display: font.0.clone(),
        faces: faces.0.to_vec(),
        logo: images.add(picture(LOGO)),
        spotify: images.add(picture(SPOTIFY)),
        hybrid: images.add(picture(HYBRID)),
        milkdrop: images.add(picture(MILKDROP)),
    };
    let HomeStatus {
        redirect_uri,
        lyrics_api,
        ..
    } = home.backend.status();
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
    let root = commands
        .spawn((
            UiTargetCamera(camera),
            Node {
                // Otherwise long pages would make it taller than the window.
                position_type: PositionType::Absolute,
                width: percent(100),
                height: percent(100),
                ..default()
            },
            BackgroundColor(BG),
            TabGroup::default(),
        ))
        .with_children(|r| {
            kit.sidebar(r);
            r.spawn(Node {
                flex_grow: 1.0,
                flex_basis: px(0),
                height: percent(100),
                padding: UiRect::new(px(18), px(14), px(0), px(16)),
                ..column(14.0)
            })
            .with_children(|c| {
                kit.header(c);
                kit.overview(c);
                kit.styles(c);
                kit.displays(c);
                kit.sources(c, &redirect_uri);
                kit.extract(c);
                kit.settings(c, &lyrics_api);
                kit.keys(c);
                kit.about(c);
            });
            r.spawn((
                When::Message,
                GlobalZIndex(20),
                Node {
                    position_type: PositionType::Absolute,
                    left: percent(34),
                    bottom: px(92),
                    max_width: percent(50),
                    padding: UiRect::axes(px(20), px(13)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(10)),
                    ..default()
                },
                BackgroundColor(PURPLE),
                BorderColor::all(VIOLET),
            ))
            .with_child((Live::Message, label("", 16.0, TEXT)));
        })
        .id();
    home.root = Some(root);
    home.camera = Some(camera);
    commands.insert_resource(kit);
}

/// The node of a page that scrolls.
fn page_node() -> Node {
    Node {
        flex_grow: 1.0,
        flex_basis: px(0),
        overflow: Overflow::scroll_y(),
        ..column(14.0)
    }
}

fn full() -> Node {
    Node {
        width: percent(100),
        flex_shrink: 0.0,
        ..default()
    }
}

impl Kit {
    fn sidebar(&self, parent: &mut Parent<'_>) {
        let item = |s: &mut Parent<'_>, page, glyph, name: &str| {
            let node = Node {
                justify_content: JustifyContent::Start,
                column_gap: px(13),
                padding: UiRect::axes(px(13), px(13)),
                ..pad(0.0, 0.0)
            };
            press(s, Action::Page(page), Look::Nav, node, |b| {
                b.spawn(self.icon(glyph, 23.0, TEXT));
                b.spawn(caption(name, 17.0));
            });
        };
        parent
            .spawn((
                Node {
                    width: px(250),
                    height: percent(100),
                    flex_shrink: 0.0,
                    padding: UiRect::new(px(15), px(15), px(24), px(20)),
                    border: UiRect::right(px(1)),
                    ..column(5.0)
                },
                BorderColor::all(EDGE),
            ))
            .with_children(|s| {
                s.spawn(Node {
                    padding: UiRect::new(px(11), px(0), px(0), px(26)),
                    ..row(11.0)
                })
                .with_children(|r| {
                    r.spawn((
                        ImageNode::new(self.logo.clone()),
                        Node {
                            width: px(53),
                            height: px(38),
                            ..default()
                        },
                    ));
                    r.spawn(self.bold("SpotVisual", 26.0));
                });
                item(s, Page::Overview, icon::OVERVIEW, "Overview");
                item(s, Page::Styles, icon::STYLES, "Visual styles");
                item(s, Page::Displays, icon::DISPLAY, "Displays");
                item(s, Page::Sources, icon::MUSIC, "Playback sources");
                item(s, Page::Extract, icon::LIST, "Extract lyrics");
                item(s, Page::Settings, icon::GEAR, "Settings");
                s.spawn(Node {
                    flex_grow: 1.0,
                    ..default()
                });
                s.spawn((
                    When::UpdateOut,
                    Node {
                        padding: UiRect::bottom(px(12)),
                        ..column(0.0)
                    },
                ))
                .with_children(|u| {
                    press(u, Action::OpenUpdate, Look::Tile, pad(12.0, 10.0), |b| {
                        b.spawn(self.icon(icon::DOWNLOAD, 20.0, LIME)).insert(Fixed);
                        b.spawn((Live::Update, label("", 16.0, TEXT)));
                    });
                });
                s.spawn((
                    Node {
                        height: px(1),
                        margin: UiRect::new(px(6), px(6), px(0), px(8)),
                        ..default()
                    },
                    BackgroundColor(EDGE),
                ));
                item(s, Page::Keys, icon::KEYBOARD, "Keyboard shortcuts");
                item(s, Page::About, icon::INFO, "About");
            });
    }

    fn header(&self, parent: &mut Parent<'_>) {
        parent
            .spawn(Node {
                height: px(100),
                flex_shrink: 0.0,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::left(px(12)),
                ..row(24.0)
            })
            .with_children(|h| {
                h.spawn(column(2.0)).with_children(|t| {
                    t.spawn((Live::PageTitle, self.bold("", 38.0)));
                    t.spawn((Live::PageHint, label("", 18.0, MUTED)));
                });
                h.spawn(row(36.0)).with_children(|r| {
                    r.spawn(row(13.0)).with_children(|r| {
                        self.spotify_logo(r, 28.0);
                        r.spawn((Live::Spotify, label("", 17.0, TEXT)));
                    });
                    press(r, Action::Go, Look::Primary, pad(20.0, 9.0), |b| {
                        b.spawn(self.icon(icon::PLAY, 22.0, BG));
                        b.spawn((Live::Go, self.bold("", 18.0)));
                        b.spawn((
                            Node {
                                padding: UiRect::axes(px(9), px(4)),
                                border: UiRect::all(px(1)),
                                border_radius: BorderRadius::all(px(6)),
                                ..default()
                            },
                            BorderColor::all(BG),
                            Pickable::IGNORE,
                        ))
                        .with_child(label("Enter", 14.0, BG));
                    });
                });
            });
    }

    fn spotify_logo(&self, parent: &mut Parent<'_>, size: f32) {
        parent.spawn((
            ImageNode::new(self.spotify.clone()),
            Node {
                width: px(size),
                height: px(size),
                ..default()
            },
            Pickable::IGNORE,
        ));
    }

    fn source_tiles(&self, parent: &mut Parent<'_>) {
        parent.spawn(wrap(8.0)).with_children(|r| {
            for &s in Source::ALL {
                press(
                    r,
                    Action::Source(s),
                    Look::Tile,
                    Node {
                        column_gap: px(8),
                        ..pad(9.0, 8.0)
                    },
                    |b| {
                        match s {
                            Source::Spotify => self.spotify_logo(b, 22.0),
                            Source::Players => {
                                b.spawn(self.icon(icon::PLAY, 19.0, VIOLET)).insert(Fixed);
                            }
                            Source::Playlist => {
                                b.spawn(self.icon(icon::LIST, 19.0, TEXT));
                            }
                            Source::Demo => {
                                b.spawn(self.icon(icon::DISPLAY, 19.0, TEXT));
                            }
                        }
                        b.spawn(caption(s.label(), 14.0));
                    },
                );
            }
        });
    }

    fn overview(&self, parent: &mut Parent<'_>) {
        let page = Node {
            flex_grow: 1.0,
            flex_basis: px(0),
            ..column(16.0)
        };
        parent
            .spawn((When::Page(Page::Overview), page))
            .with_children(|p| {
                p.spawn(Node {
                    flex_grow: 1.0,
                    flex_basis: px(0),
                    column_gap: px(18),
                    ..default()
                })
                .with_children(|main| {
                    main.spawn(Node {
                        flex_grow: 748.0,
                        flex_basis: px(0),
                        min_width: px(0),
                        ..column(14.0)
                    })
                    .with_children(|left| {
                        self.preview(left, default());
                        self.card(left, full(), icon::MUSIC, "Playback source", |c| {
                            c.spawn(Node {
                                justify_content: JustifyContent::SpaceBetween,
                                align_items: AlignItems::Start,
                                ..row(12.0)
                            })
                            .with_children(|r| {
                                r.spawn(Node {
                                    flex_shrink: 1.0,
                                    ..column(12.0)
                                })
                                .with_children(|c| {
                                    self.source_tiles(c);
                                    c.spawn((Live::SourceState, label("", 14.0, MUTED)));
                                });
                                r.spawn(Node {
                                    flex_shrink: 0.0,
                                    ..column(8.0)
                                })
                                .with_children(|c| {
                                    let open = Action::Page(Page::Sources);
                                    press(c, open, Look::Plain, pad(12.0, 9.0), |b| {
                                        b.spawn(self.icon(icon::GEAR, 18.0, TEXT));
                                        b.spawn(caption("Source settings", 14.0));
                                    });
                                    self.sleep_menu(c, Look::Item, true);
                                });
                            });
                        });
                    });
                    main.spawn(Node {
                        flex_grow: 540.0,
                        flex_basis: px(0),
                        min_width: px(0),
                        ..column(16.0)
                    })
                    .with_children(|right| {
                        self.card(right, full(), icon::LAYERS, "Visualization", |c| {
                            self.visual_tiles(c);
                            self.style_menus(c);
                        });
                        let node = Node {
                            flex_grow: 1.0,
                            ..default()
                        };
                        self.card(right, node, icon::DISPLAY, "Display layout", |c| {
                            self.layout_buttons(c);
                            self.map(c, 110.0, 1.0);
                            let node = Node {
                                width: percent(100),
                                ..pad(14.0, 11.0)
                            };
                            press(c, Action::Page(Page::Displays), Look::Plain, node, |b| {
                                b.spawn(self.icon(icon::TARGET, 22.0, TEXT));
                                b.spawn(label("Calibrate displays", 17.0, TEXT));
                            });
                        });
                    });
                });
                self.footer(p);
            });
    }

    fn style_menus(&self, parent: &mut Parent<'_>) {
        parent
            .spawn(Node {
                justify_content: JustifyContent::SpaceBetween,
                ..row(12.0)
            })
            .with_children(|r| {
                r.spawn(row(16.0)).with_children(|r| {
                    r.spawn(label("Style", 17.0, TEXT));
                    let items: Vec<(Action, String)> = Preset::ALL
                        .iter()
                        .map(|p| (Action::Style(*p), p.label().into()))
                        .collect();
                    let face = |b: &mut Parent<'_>| {
                        b.spawn((Live::Style, label("", 16.0, TEXT)));
                    };
                    self.menu(r, Menu::Style, Look::Plain, 158.0, false, face, &items);
                });
                r.spawn(row(16.0)).with_children(|r| {
                    r.spawn(label("Colours", 17.0, TEXT));
                    let items: Vec<(Action, String)> = Theme::ALL
                        .iter()
                        .map(|t| (Action::Colours(*t), t.label().into()))
                        .collect();
                    let face = |b: &mut Parent<'_>| {
                        b.spawn(row(4.0)).with_children(|r| {
                            for i in 0..2 {
                                r.spawn((
                                    Swatch(i),
                                    Node {
                                        width: px(17),
                                        height: px(20),
                                        border: UiRect::all(px(1)),
                                        border_radius: BorderRadius::all(px(5)),
                                        ..default()
                                    },
                                    BackgroundColor(LIME),
                                    BorderColor::all(MUTED),
                                ));
                            }
                        });
                        b.spawn((Live::Colours, label("", 16.0, TEXT)));
                    };
                    self.menu(r, Menu::Colours, Look::Plain, 172.0, false, face, &items);
                });
            });
    }

    fn footer(&self, parent: &mut Parent<'_>) {
        let bar = Node {
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::SpaceBetween,
            align_items: AlignItems::Center,
            height: px(54),
            padding: UiRect::axes(px(22), px(0)),
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(12)),
            ..full()
        };
        parent
            .spawn((bar, BackgroundColor(CARD), BorderColor::all(EDGE)))
            .with_children(|f| {
                f.spawn(row(58.0)).with_children(|r| {
                    r.spawn(row(16.0)).with_children(|r| {
                        r.spawn(self.icon(icon::LAPTOP, 22.0, TEXT));
                        r.spawn((Live::Displays, label("", 16.0, TEXT)));
                    });
                    r.spawn(row(14.0)).with_children(|r| {
                        r.spawn(self.icon(icon::TIMER, 21.0, TEXT));
                        r.spawn(label("Lyrics timing", 16.0, TEXT));
                        let items: Vec<(Action, String)> = (-2..=6)
                            .map(|i| (Action::Timing(i * 100), offset_label(i * 100)))
                            .collect();
                        let face = |b: &mut Parent<'_>| {
                            b.spawn((Live::Timing, label("", 15.0, TEXT)));
                        };
                        self.menu(r, Menu::Timing, Look::Plain, 175.0, true, face, &items);
                    });
                });
                let open = Action::Page(Page::Settings);
                press(f, open, Look::Item, pad(10.0, 7.0), |b| {
                    b.spawn(self.icon(icon::GEAR, 21.0, VIOLET)).insert(Fixed);
                    b.spawn(label("Advanced settings", 16.0, VIOLET))
                        .insert(Fixed);
                    b.spawn(self.icon(icon::RIGHT, 21.0, VIOLET)).insert(Fixed);
                });
            });
    }

    fn styles(&self, parent: &mut Parent<'_>) {
        parent
            .spawn((When::Page(Page::Styles), Scrolls, page_node()))
            .with_children(|p| {
                let node = Node {
                    height: px(400),
                    ..full()
                };
                self.preview(p, Node { ..node });
                self.card(p, full(), icon::STYLES, "Style", |c| {
                    c.spawn(wrap(10.0)).with_children(|r| {
                        for v in Preset::ALL {
                            self.button(r, Action::Style(v), Look::Tile, "", v.label());
                        }
                    });
                    c.spawn(wrap(10.0)).with_children(|r| {
                        r.spawn(label("Colours", 17.0, TEXT));
                        for v in Theme::ALL {
                            self.button(r, Action::Colours(v), Look::Tile, "", v.label());
                        }
                    });
                    c.spawn(wrap(10.0)).with_children(|r| {
                        r.spawn(label("Font", 17.0, TEXT));
                        for v in Lettering::ALL {
                            press(r, Action::Font(v), Look::Tile, pad(18.0, 9.0), |b| {
                                let font = TextFont {
                                    font: self.faces[v.face() as usize].clone(),
                                    font_size: FontSize::Px(19.0),
                                    weight: crate::weight(v.face()),
                                    ..default()
                                };
                                b.spawn((
                                    Text::new(v.label()),
                                    font,
                                    TextColor(TEXT),
                                    TextLayout::no_wrap(),
                                ));
                            });
                        }
                    });
                });
                let songs = Node {
                    display: Display::None,
                    ..full()
                };
                self.card(p, songs, icon::MUSIC, "Songs with their own look", |c| {
                    c.spawn((LookList, column(8.0)));
                })
                .insert(When::HasLooks);
                self.card(p, full(), icon::LAYERS, "Mix", |c| {
                    c.spawn(label(
                        "For Adaptive, Calm and Club: click an effect for more of it, again to \
                         turn it off.",
                        15.0,
                        MUTED,
                    ));
                    c.spawn(wrap(10.0)).with_children(|r| {
                        for k in EffectKind::ALL {
                            press(r, Action::Mix(k), Look::Tile, pad(15.0, 9.0), |b| {
                                b.spawn((Live::Mix(k), label("", 15.0, TEXT)));
                            });
                        }
                    });
                });
            });
    }

    fn displays(&self, parent: &mut Parent<'_>) {
        parent
            .spawn((When::Page(Page::Displays), Scrolls, page_node()))
            .with_children(|p| {
                self.card(p, full(), icon::DISPLAY, "Display layout", |c| {
                    self.layout_buttons(c);
                    c.spawn(label(
                        "Drag the screens to where they stand on your desk. Across screens and \
                         Each screen use all that are on; One screen uses the first.",
                        15.0,
                        MUTED,
                    ));
                    self.map(c, 380.0, 0.0);
                });
                self.card(p, full(), icon::TARGET, "Calibrate", |c| {
                    c.spawn((Live::Screen, label("", 17.0, TEXT)));
                    c.spawn(wrap(10.0)).with_children(|r| {
                        r.spawn(label("Scale", 16.0, MUTED));
                        self.button(r, Action::ScreenScale(-5), Look::Plain, "", "−5 %");
                        self.button(r, Action::ScreenScale(5), Look::Plain, "", "+5 %");
                        r.spawn(label("Move", 16.0, MUTED));
                        for (name, x, y) in [
                            ("Left", -10, 0),
                            ("Right", 10, 0),
                            ("Up", 0, -10),
                            ("Down", 0, 10),
                        ] {
                            self.button(r, Action::ScreenMove(x, y), Look::Plain, "", name);
                        }
                        self.button(
                            r,
                            Action::ScreenReset,
                            Look::Plain,
                            "",
                            "Use detected layout",
                        );
                    });
                });
            });
    }

    fn sources(&self, parent: &mut Parent<'_>, redirect_uri: &str) {
        parent
            .spawn((When::Page(Page::Sources), Scrolls, page_node()))
            .with_children(|p| {
                self.card(p, full(), icon::MUSIC, "Start with", |c| {
                    self.source_tiles(c);
                    c.spawn((Live::SourceState, label("", 15.0, MUTED)));
                });
                self.card(p, full(), icon::GEAR, "Spotify", |c| {
                    c.spawn(row(13.0)).with_children(|r| {
                        self.spotify_logo(r, 26.0);
                        r.spawn((Live::Spotify, label("", 17.0, TEXT)));
                    });
                    c.spawn((When::NeedsClientId, column(12.0)))
                        .with_children(|c| {
                            c.spawn(label(
                                format!(
                                    "SpotVisual needs your own Spotify app. Create one in the \
                                     Spotify developer dashboard, add the redirect URI \
                                     {redirect_uri} and paste its Client ID here (not the secret):"
                                ),
                                15.0,
                                MUTED,
                            ));
                            c.spawn(wrap(10.0)).with_children(|r| {
                                r.spawn((
                                    ClientIdInput,
                                    TextInput,
                                    TabIndex(0),
                                    EditableText::default(),
                                    TextFont::from_font_size(16.0),
                                    TextColor(TEXT),
                                    Node {
                                        width: px(400),
                                        padding: UiRect::all(px(11)),
                                        border: UiRect::all(px(1)),
                                        border_radius: BorderRadius::all(px(9)),
                                        ..default()
                                    },
                                    BorderColor::all(VIOLET),
                                    BackgroundColor(BG),
                                ));
                                self.button(r, Action::SaveClientId, Look::Plain, "", "Save");
                                let open = Action::OpenDashboard;
                                self.button(r, open, Look::Plain, icon::OPEN, "Open dashboard");
                            });
                        });
                    c.spawn(row(10.0)).with_children(|r| {
                        for (when, action, name) in [
                            (When::LoggedOut, Action::Connect, "Log in with Spotify"),
                            (When::LoggedIn, Action::Disconnect, "Log out"),
                            (When::HasClientId, Action::ChangeApp, "Change app ID"),
                        ] {
                            r.spawn((when, Node::default()))
                                .with_children(|w| self.button(w, action, Look::Plain, "", name));
                        }
                    });
                    c.spawn(label(
                        "Synced lyrics for Spotify need spotify.synchronized_visuals_authorized \
                         in config.toml (see README, Spotify policy). Without it you see the \
                         title and the visuals.",
                        14.0,
                        MUTED,
                    ));
                });
                if Source::ALL.contains(&Source::Players) {
                    self.card(p, full(), icon::PLAY, "Other players", |c| {
                        c.spawn(label(
                            "Follows VLC, mpv, a browser and most other players on this computer. \
                             Song titles and artists are looked up on lrclib.net for lyrics.",
                            15.0,
                            MUTED,
                        ));
                    });
                }
                self.card(p, full(), icon::LIST, "Local playlist", |c| {
                    c.spawn((Live::Playlist, label("", 15.0, MUTED)));
                    c.spawn(row(10.0)).with_children(|r| {
                        let choose = Action::ChoosePlaylist;
                        self.button(r, choose, Look::Plain, "", "Choose playlist…");
                        self.button(
                            r,
                            Action::ChooseFolder,
                            Look::Plain,
                            "",
                            "Choose music folder…",
                        );
                    });
                });
            });
    }

    fn extract(&self, parent: &mut Parent<'_>) {
        use ExtractButton as B;
        use ExtractField as F;
        let button = |p: &mut Parent<'_>, action, text| {
            self.button(p, Action::Extract(action), Look::Plain, "", text);
        };
        parent.spawn((When::Page(Page::Extract), Scrolls, page_node())).with_children(|p| {
            self.card(p, full(), icon::MUSIC, "Transcription", |c| {
                c.spawn(label("Drop an audio file here or choose one. With these buttons, audio stays on this computer. Recover vocals uses a separate local vocal model and takes longer.", 15.0, MUTED));
                c.spawn((Live::ExtractPath, label("", 15.0, TEXT)));
                c.spawn(wrap(8.0)).with_children(|r| {
                    button(r, B::Choose, "Choose audio…");
                    button(r, B::Scan, "Transcribe locally");
                    button(r, B::Recover, "Recover vocals");
                    button(r, B::Cancel, "Cancel task");
                    button(r, B::Discard, "Discard draft");
                });
                self.setting(
                    c,
                    Action::LyricsAi,
                    icon::STYLES,
                    "Use AI (optional)",
                    "Transcribes faster in the cloud and suggests spelling fixes. Nothing is sent until you click.",
                );
                c.spawn((When::LyricsAi, wrap(12.0))).with_children(|r| {
                    button(r, B::Cloud, "Transcribe in the cloud");
                    r.spawn(label("Uploads the whole song to the AI service in Settings.", 15.0, MUTED));
                });
                c.spawn((When::LyricsAi, wrap(12.0))).with_children(|r| {
                    let open = Action::Page(Page::Settings);
                    self.button(r, open, Look::Plain, "", "AI settings…");
                    r.spawn((Live::LyricsApi, label("", 15.0, MUTED)));
                });
                c.spawn((Live::ExtractMessage, label("", 15.0, VIOLET)));
                c.spawn((When::ExtractWorking, Live::ExtractWorking, label("", 15.0, LIME)));
                c.spawn((When::ExtractLog, column(6.0))).with_children(|log| {
                    log.spawn(label("Process log · recent steps", 14.0, MUTED));
                    log.spawn((Live::ExtractLog, label("", 14.0, TEXT)));
                });
            });
            p.spawn((When::ExtractReview, column(14.0))).with_children(|p| {
                self.card(p, full(), icon::LIST, "Review timed lyrics", |c| {
                    c.spawn((Live::ExtractLine, label("", 16.0, TEXT)));
                    c.spawn(wrap(8.0)).with_children(|r| {
                        button(r, B::Previous, "Previous line");
                        button(r, B::Listen, "Listen to line");
                        button(r, B::Next, "Next line");
                    });
                    c.spawn(label("Start time (seconds)", 14.0, MUTED));
                    input(c, F::Start, "", px(160));
                    c.spawn(label("Lyric text (clear to remove the line)", 14.0, MUTED));
                    input(c, F::Text, "", percent(100));
                    c.spawn(wrap(8.0)).with_children(|r| {
                        button(r, B::Edit, "Apply line edit");
                        button(r, B::Insert, "Insert before selected line");
                        button(r, B::Save, "Save LRC beside audio");
                    });
                });
                p.spawn((When::LyricsAi, column(0.0))).with_children(|p| {
                    self.card(p, full(), icon::GEAR, "AI spelling suggestion", |c| {
                        c.spawn(label("Sends this saved draft line and any reference below to the service chosen in Settings. No audio or timestamps are sent. Review before accepting.", 15.0, MUTED));
                        c.spawn(label("Optional reference lyrics you already have", 14.0, MUTED));
                        input(c, F::Reference, "", percent(100));
                        button(c, B::Suggest, "Send this line to AI");
                        c.spawn((When::ExtractSuggestion, column(8.0))).with_children(|s| {
                            s.spawn((Live::ExtractSuggestion, label("", 16.0, VIOLET)));
                            s.spawn(wrap(8.0)).with_children(|r| {
                                button(r, B::Accept, "Accept suggestion");
                                button(r, B::Reject, "Dismiss suggestion");
                            });
                        });
                    });
                });
            });
        });
    }

    fn settings(&self, parent: &mut Parent<'_>, api: &LyricsApi) {
        use ExtractField as F;
        parent
            .spawn((When::Page(Page::Settings), Scrolls, page_node()))
            .with_children(|p| {
                self.card(p, full(), icon::GEAR, "AI for extracted lyrics", |c| {
                    c.spawn(label(
                        "OpenAI-compatible API base URL, including /v1",
                        14.0,
                        MUTED,
                    ));
                    input(c, F::Base, &api.base, percent(100));
                    c.spawn(label("Exact model ID from your provider", 14.0, MUTED));
                    input(c, F::Model, &api.model, percent(100));
                    c.spawn((Live::LyricsKey, label("", 14.0, MUTED)));
                    input(c, F::Key, "", percent(100));
                    c.spawn(wrap(10.0)).with_children(|r| {
                        let save = Action::SaveLyricsApi;
                        self.button(r, save, Look::Plain, "", "Save AI settings");
                        r.spawn((When::LyricsKeySaved, Node::default()))
                            .with_children(|r| {
                                let forget = Action::ForgetLyricsKey;
                                self.button(r, forget, Look::Plain, "", "Remove API key");
                            });
                    });
                });
                self.card(p, full(), icon::STYLES, "On screen", |c| {
                    self.setting(
                        c,
                        Action::Fullscreen,
                        icon::FULLSCREEN,
                        "Fullscreen",
                        "Fill the screens while the visuals run",
                    );
                    self.setting(
                        c,
                        Action::Party,
                        icon::PARTY,
                        "Party mode",
                        "Bigger lyrics, the next song, and a QR code of the song (key B)",
                    );
                    if cfg!(not(any(windows, target_os = "macos"))) {
                        self.setting(
                            c,
                            Action::SystemSound,
                            icon::MUSIC,
                            "Move with the music",
                            "With Spotify and other players: listen to everything this computer \
                             plays and follow its beat. Nothing is recorded. Alt + \u{2190} and \
                             \u{2192} match late speakers.",
                        );
                    }
                    self.setting(
                        c,
                        Action::ReducedMotion,
                        icon::CALM,
                        "Reduced motion",
                        "No travelling, shaking or pulsing (key R)",
                    );
                });
                self.card(p, full(), icon::PHONE, "Control", |c| {
                    self.setting(
                        c,
                        Action::Remote,
                        icon::PHONE,
                        "Phone remote",
                        "Skip songs and change styles from a phone on the same network. Press M \
                         during playback for the code; everyone who has it can use the remote.",
                    );
                    c.spawn(row(10.0)).with_children(|r| {
                        for m in SleepTimer::STEPS {
                            let name = match m {
                                0 => "No sleep timer".into(),
                                m => format!("{m} min"),
                            };
                            self.button(r, Action::Sleep(m), Look::Tile, "", &name);
                        }
                    });
                });
                self.card(p, full(), icon::TIMER, "Lyrics timing with Spotify", |c| {
                    c.spawn(row(10.0)).with_children(|r| {
                        self.button(r, Action::TimingBy(-50), Look::Plain, "", "−50 ms");
                        // Fixed width, so that the next button stays in place.
                        r.spawn(Node {
                            width: px(170),
                            justify_content: JustifyContent::Center,
                            ..default()
                        })
                        .with_child((Live::Timing, label("", 17.0, LIME)));
                        self.button(r, Action::TimingBy(50), Look::Plain, "", "+50 ms");
                    });
                    c.spawn(label(
                        "Raise it if lyrics come after the singing, lower it if they come before. \
                         \u{2190} and \u{2192} change it during playback.",
                        15.0,
                        MUTED,
                    ));
                });
                self.card(p, full(), icon::DOWNLOAD, "Updates", |c| {
                    self.setting(
                        c,
                        Action::CheckUpdates,
                        icon::DOWNLOAD,
                        "Check for updates",
                        "Ask GitHub for a newer version when this window opens",
                    );
                });
            });
    }

    fn keys(&self, parent: &mut Parent<'_>) {
        parent
            .spawn((When::Page(Page::Keys), Scrolls, page_node()))
            .with_children(|p| {
                self.card(p, full(), icon::KEYBOARD, "While the visuals run", |c| {
                    for (key, what) in KEYS {
                        c.spawn(row(20.0)).with_children(|r| {
                            r.spawn((
                                Node {
                                    width: px(130),
                                    justify_content: JustifyContent::Center,
                                    padding: UiRect::axes(px(10), px(5)),
                                    border: UiRect::all(px(1)),
                                    border_radius: BorderRadius::all(px(7)),
                                    ..default()
                                },
                                BackgroundColor(CONTROL),
                                BorderColor::all(EDGE),
                            ))
                            .with_child(label(key, 15.0, TEXT));
                            r.spawn(label(what, 16.0, MUTED));
                        });
                    }
                });
            });
    }

    fn about(&self, parent: &mut Parent<'_>) {
        parent
            .spawn((When::Page(Page::About), Scrolls, page_node()))
            .with_children(|p| {
                self.card(p, full(), "", "", |c| {
                    c.spawn((
                        ImageNode::new(self.logo.clone()),
                        Node {
                            width: px(106),
                            height: px(76),
                            ..default()
                        },
                    ));
                    c.spawn(self.bold(&format!("SpotVisual {}", env!("CARGO_PKG_VERSION")), 26.0));
                    c.spawn(label("See the sound.", 17.0, MUTED));
                    c.spawn(label(
                        "Free software under the MIT or Apache-2.0 licence. Lyrics can come from \
                         lrclib.net and from your own files. SpotVisual is not made or approved \
                         by Spotify; Spotify is a trademark of Spotify AB.",
                        15.0,
                        MUTED,
                    ));
                    c.spawn(row(10.0)).with_children(|r| {
                        let open = Action::OpenRepository;
                        self.button(r, open, Look::Plain, icon::OPEN, "Source code and help");
                    });
                });
            });
    }
}

// --------------------------------------------------------------------------- keeping it current

/// Scale everything with the window, so that the overview always fits.
fn fit_window(
    shell: Res<Shell>,
    window: Query<&Window, With<PrimaryWindow>>,
    mut scale: ResMut<UiScale>,
) {
    let Ok(w) = window.single() else { return };
    let k = (w.width() / DESIGN.x)
        .min(w.height() / DESIGN.y)
        .clamp(0.4, 3.0);
    if !shell.running && (scale.0 - k).abs() > 0.001 {
        scale.0 = k;
    }
}

/// Mouse wheel on the longer pages.
fn scroll(
    shell: Res<Shell>,
    mut wheel: MessageReader<MouseWheel>,
    mut pages: Query<(&mut ScrollPosition, &ComputedNode), With<Scrolls>>,
) {
    let delta: f32 = wheel
        .read()
        .map(|e| match e.unit {
            MouseScrollUnit::Line => e.y * 50.0,
            MouseScrollUnit::Pixel => e.y,
        })
        .sum();
    if shell.running || delta == 0.0 {
        return;
    }
    for (mut pos, node) in &mut pages {
        if node.size().y > 0.0 {
            let hidden = (node.content_size().y - node.size().y) * node.inverse_scale_factor();
            pos.y = (pos.y - delta).clamp(0.0, hidden.max(0.0));
        }
    }
}

/// Size of a node in UI pixels; zero while its page is hidden.
fn ui_size(node: &ComputedNode) -> Vec2 {
    node.size() * node.inverse_scale_factor()
}

fn is_laptop(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|p| name.starts_with(p))
}

fn refresh_looks(
    home: Res<Home>,
    kit: Option<Res<Kit>>,
    lists: Query<Entity, With<LookList>>,
    mut built: Local<Vec<(String, crate::SongLook)>>,
    mut commands: Commands,
) {
    let Some(kit) = kit.filter(|_| *built != home.looks) else {
        return;
    };
    built.clone_from(&home.looks);
    for list in &lists {
        commands
            .entity(list)
            .despawn_related::<Children>()
            .with_children(|l| {
                for (i, (_, look)) in built.iter().enumerate() {
                    l.spawn(Node {
                        justify_content: JustifyContent::SpaceBetween,
                        ..row(16.0)
                    })
                    .with_children(|r| {
                        r.spawn(column(3.0)).with_children(|c| {
                            let name = match look.artists.as_str() {
                                "" => look.title.clone(),
                                a => format!("{} — {a}", look.title),
                            };
                            c.spawn(label(name, 17.0, TEXT));
                            let what = crate::look_label(look.preset, look.theme, look.lettering);
                            c.spawn(label(what, 14.0, MUTED));
                        });
                        kit.button(r, Action::ForgetLook(i), Look::Plain, "", "Forget");
                    });
                }
            });
    }
}

/// Keep the maps and lists in line with the attached monitors.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn refresh_screens(
    mut home: ResMut<Home>,
    shell: Res<Shell>,
    kit: Option<Res<Kit>>,
    monitors: Query<(Entity, &Monitor)>,
    maps: Query<(Entity, &ComputedNode), With<ScreenMap>>,
    lists: Query<Entity, With<ScreenList>>,
    mut boxes: Query<(
        &ScreenBox,
        &mut Node,
        &mut BackgroundColor,
        &mut BorderColor,
        &mut ZIndex,
    )>,
    mut built: Local<Option<Vec<(String, (f32, f32))>>>,
    mut commands: Commands,
) {
    let Some(kit) = kit.filter(|_| !shell.running) else {
        return;
    };
    let mut mons: Vec<(Entity, Monitor)> = monitors.iter().map(|(e, m)| (e, m.clone())).collect();
    mons.sort_by_key(|(e, _)| *e);
    let mons: Vec<Monitor> = mons.into_iter().map(|(_, m)| m).collect();
    if !home.dragging {
        let screens = screens::arrange(&mons, &home.saved_screens);
        if home.screens != screens {
            home.screens = screens;
        }
        // Only the map of the open page has a size.
        let size = maps
            .iter()
            .map(|(_, n)| ui_size(n))
            .find(|s| s.min_element() > 0.0);
        if let Some(size) = size {
            let view = MapView::fit(&home.screens, size);
            if home.view != view && view.k.is_finite() {
                home.view = view;
            }
        }
    }
    home.selected = home.selected.min(home.screens.len().saturating_sub(1));
    let wanted: Vec<(String, (f32, f32))> = home
        .screens
        .iter()
        .map(|s| (s.setup.name.clone(), s.size))
        .collect();
    if built.as_ref() != Some(&wanted) {
        for (map, _) in &maps {
            commands
                .entity(map)
                .despawn_related::<Children>()
                .with_children(|m| {
                    for (i, (name, _)) in wanted.iter().enumerate() {
                        m.spawn((
                            ScreenBox(i),
                            Node {
                                position_type: PositionType::Absolute,
                                border: UiRect::all(px(2)),
                                border_radius: BorderRadius::all(px(5)),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                overflow: Overflow::clip(),
                                ..default()
                            },
                            BackgroundColor(CONTROL),
                            BorderColor::all(EDGE),
                            ZIndex(0),
                        ))
                        .with_child((label(name, 14.0, TEXT), Pickable::IGNORE));
                    }
                });
        }
        for list in &lists {
            commands
                .entity(list)
                .despawn_related::<Children>()
                .with_children(|l| {
                    for (i, (name, (w, h))) in wanted.iter().enumerate() {
                        l.spawn((
                            Node {
                                justify_content: JustifyContent::SpaceBetween,
                                padding: UiRect::axes(px(16), px(9)),
                                border: UiRect::all(px(1)),
                                border_radius: BorderRadius::all(px(9)),
                                ..row(12.0)
                            },
                            BackgroundColor(CONTROL),
                            BorderColor::all(EDGE),
                        ))
                        .with_children(|r| {
                            r.spawn(row(22.0)).with_children(|r| {
                                let glyph = if is_laptop(name) {
                                    icon::LAPTOP
                                } else {
                                    icon::DISPLAY
                                };
                                r.spawn(kit.icon(glyph, 21.0, TEXT));
                                r.spawn(label(format!("{name}  •  {w} × {h}"), 16.0, TEXT));
                            });
                            kit.switch(r, Action::ScreenOn(i));
                        });
                    }
                });
        }
        *built = Some(wanted);
        return;
    }
    for (b, mut node, mut bg, mut border, mut z) in &mut boxes {
        // The one being dragged passes over the others.
        z.set_if_neq(ZIndex(i32::from(b.0 == home.selected)));
        let Some(s) = home.screens.get(b.0) else {
            continue;
        };
        place(&mut node, home.view.rect(s.bounds()));
        let on = s.setup.on;
        bg.set_if_neq(BackgroundColor(if on { HOVER } else { BG }));
        let edge = match (b.0 == home.selected, on) {
            (true, _) => LIME,
            (_, true) => VIOLET,
            _ => EDGE,
        };
        border.set_if_neq(BorderColor::all(edge));
    }
}

fn place(node: &mut Mut<Node>, (at, size): (Vec2, Vec2)) {
    let want = (px(at.x), px(at.y), px(size.x), px(size.y));
    if (node.left, node.top, node.width, node.height) != want {
        (node.left, node.top, node.width, node.height) = want;
    }
}

/// Put the pictures of [`crate::preview`] into monitors on the page.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn refresh_preview(
    home: Res<Home>,
    shell: Res<Shell>,
    kit: Option<Res<Kit>>,
    preview: Option<Res<Preview>>,
    stages: Query<(Entity, &ComputedNode), With<PreviewBox>>,
    mut frames: Query<(&PreviewScreen, &ChildOf, &mut Node)>,
    mut pictures: Query<(&PreviewPicture, &mut Visibility)>,
    mut art: Query<(&mut ImageNode, &mut Visibility), (With<PreviewArt>, Without<PreviewPicture>)>,
    mut built: Local<Vec<Handle<Image>>>,
    mut commands: Commands,
) {
    let (Some(kit), Some(preview)) = (kit.filter(|_| !shell.running), preview) else {
        return;
    };
    let images: Vec<Handle<Image>> = preview.views.iter().map(|(_, i)| i.clone()).collect();
    if images.len() != home.screens.len() {
        return;
    }
    if *built != images {
        for (stage, _) in &stages {
            commands
                .entity(stage)
                .despawn_related::<Children>()
                .with_children(|s| {
                    for (i, image) in images.iter().enumerate() {
                        let laptop = is_laptop(&home.screens[i].setup.name);
                        preview_monitor(s, i, image, &kit.hybrid, laptop);
                    }
                });
        }
        *built = images;
        return;
    }
    for (screen, parent, mut node) in &mut frames {
        let (Ok((_, stage)), Some(s)) = (stages.get(parent.0), home.screens.get(screen.0)) else {
            continue;
        };
        let size = ui_size(stage);
        if size.min_element() <= 0.0 {
            continue;
        }
        place(
            &mut node,
            MapView::fit(&home.screens, size).rect(s.bounds()),
        );
    }
    let c = home.choices();
    let first = home.screens.iter().position(|s| s.setup.on);
    for (p, mut vis) in &mut pictures {
        let on = match c.layout {
            LayoutMode::Single => first == Some(p.0),
            _ => home.screens.get(p.0).is_some_and(|s| s.setup.on),
        };
        vis.set_if_neq(if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    let wanted = match c.visual {
        VisualChoice::Milkdrop => &kit.milkdrop,
        _ => &kit.hybrid,
    };
    for (mut image, mut vis) in &mut art {
        if image.image != *wanted {
            image.image = wanted.clone();
        }
        vis.set_if_neq(match c.visual {
            VisualChoice::Lyrics => Visibility::Hidden,
            _ => Visibility::Inherited,
        });
    }
}

fn preview_monitor(
    stage: &mut Parent<'_>,
    i: usize,
    image: &Handle<Image>,
    art: &Handle<Image>,
    laptop: bool,
) {
    let fill = || Node {
        position_type: PositionType::Absolute,
        left: px(0),
        top: px(0),
        width: percent(100),
        height: percent(100),
        ..default()
    };
    // The glow lies behind all monitors, not on the one next to it.
    stage.spawn((
        PreviewScreen(i),
        ZIndex(-1),
        Node {
            position_type: PositionType::Absolute,
            ..default()
        },
        BoxShadow::new(
            Color::srgba(0.42, 0.16, 0.95, 0.35),
            px(0),
            px(0),
            px(0),
            px(38),
        ),
    ));
    stage
        .spawn((
            PreviewScreen(i),
            Node {
                position_type: PositionType::Absolute,
                padding: UiRect::all(px(6)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(6)),
                ..default()
            },
            BackgroundColor(Color::srgb(0.03, 0.03, 0.045)),
            BorderColor::all(Color::srgb(0.42, 0.42, 0.52)),
        ))
        .with_children(|m| {
            m.spawn(Node {
                width: percent(100),
                height: percent(100),
                overflow: Overflow::clip(),
                ..default()
            })
            .with_children(|glass| {
                glass
                    .spawn((PreviewPicture(i), fill(), Visibility::Hidden))
                    .with_children(|on| {
                        on.spawn((
                            PreviewArt,
                            fill(),
                            Visibility::Hidden,
                            ImageNode {
                                image: art.clone(),
                                image_mode: NodeImageMode::Stretch,
                                ..default()
                            },
                        ));
                        on.spawn((
                            fill(),
                            ImageNode {
                                image: image.clone(),
                                image_mode: NodeImageMode::Stretch,
                                ..default()
                            },
                        ));
                    });
            });
            if laptop {
                m.spawn((
                    Node {
                        position_type: PositionType::Absolute,
                        left: percent(-5),
                        width: percent(110),
                        height: px(10),
                        top: percent(100),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::bottom(px(8)),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.2, 0.2, 0.27)),
                    BorderColor::all(Color::srgb(0.42, 0.42, 0.52)),
                ));
            }
        });
}

fn refresh_extract(
    home: Res<Home>,
    shell: Res<Shell>,
    mut last: Local<Option<ExtractLine>>,
    mut fields: Query<(&ExtractField, &mut EditableText)>,
) {
    if shell.running || home.page != Page::Extract {
        return;
    }
    let line = home.backend.status().extract.line;
    if *last != line || fields.iter_mut().any(|(_, text)| text.is_added()) {
        for (field, mut text) in &mut fields {
            let value = match field {
                ExtractField::Start => line.as_ref().map(|l| &*l.start),
                ExtractField::Text => line.as_ref().map(|l| &*l.text),
                _ => continue,
            };
            text.queue_edit(TextEdit::SelectAll);
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                text.queue_edit(TextEdit::Insert(value.into()));
            } else {
                text.queue_edit(TextEdit::Backspace);
            }
        }
        *last = line;
    }
}

fn live_text(live: Live, home: &Home, status: &HomeStatus, refresh_hz: &[u32]) -> String {
    let c = home.choices();
    match live {
        Live::PageTitle => match home.page {
            Page::Overview => "Overview",
            Page::Styles => "Visual styles",
            Page::Displays => "Displays",
            Page::Sources => "Playback sources",
            Page::Extract => "Extract lyrics",
            Page::Settings => "Settings",
            Page::Keys => "Keyboard shortcuts",
            Page::About => "About",
        }
        .into(),
        Live::PageHint => match home.page {
            Page::Overview => "Configure your visualization",
            Page::Styles => "How the words look and move",
            Page::Displays => "Which screens to use and where they stand",
            Page::Sources => "What the visuals follow",
            Page::Extract => "Prepare synced lyric files before playback",
            Page::Settings => "Everything else",
            Page::Keys => "Esc comes back to this window",
            Page::About => "Version, licence and links",
        }
        .into(),
        Live::Go => match next_step(c.source, status) {
            Step::Start => "Start visualizer",
            Step::LogIn => "Log in with Spotify",
            Step::SetUp => "Set up Spotify",
            Step::Wait => "Waiting for the login",
            Step::ChoosePlaylist => "Choose a playlist",
        }
        .into(),
        Live::Spotify => match &status.spotify {
            SpotifyStatus::NeedsClientId => "Spotify not set up".into(),
            SpotifyStatus::Disconnected => "Spotify not connected".into(),
            SpotifyStatus::Connecting => "Finish logging in in your browser".into(),
            SpotifyStatus::Connected => "Spotify connected".into(),
            SpotifyStatus::Error(e) if home.page == Page::Sources => format!("Login failed: {e}"),
            SpotifyStatus::Error(_) => "Spotify login failed".into(),
        },
        Live::SourceState => match (c.source, next_step(c.source, status)) {
            (Source::Spotify, Step::Start) => "Connected".into(),
            (Source::Spotify, Step::SetUp) => "Needs your Spotify app ID".into(),
            (Source::Spotify, Step::Wait) => "Finish logging in in your browser".into(),
            (Source::Spotify, _) => "Not logged in".into(),
            (Source::Players, _) => "VLC, mpv, browsers and most others".into(),
            (Source::Demo, _) => "Built-in songs, nothing to set up".into(),
            (Source::Playlist, _) => match status.playlist.as_ref().and_then(|p| p.file_name()) {
                Some(name) => name.to_string_lossy().into_owned(),
                None => "No playlist chosen".into(),
            },
        },
        Live::Playlist => match &status.playlist {
            Some(p) => p.display().to_string(),
            None => "Drop a music folder here, choose one, or open a playlist JSON file.".into(),
        },
        Live::ExtractPath => status
            .extract
            .path
            .as_ref()
            .map_or_else(|| "No audio selected".into(), |p| p.display().to_string()),
        Live::ExtractMessage => status.extract.message.to_string(),
        Live::ExtractWorking => {
            status
                .extract
                .transcription_started
                .map_or_else(String::new, |start| {
                    let elapsed = start.elapsed().as_secs();
                    format!("Working… {:02}:{:02} elapsed", elapsed / 60, elapsed % 60)
                })
        }
        Live::ExtractLog => status.extract.process_log.to_string(),
        Live::ExtractLine => status.extract.line.as_ref().map_or_else(String::new, |l| {
            format!("Line {} of {}", l.index + 1, l.total)
        }),
        Live::ExtractSuggestion => status
            .extract
            .suggestion
            .as_deref()
            .unwrap_or_default()
            .into(),
        Live::LyricsApi => match &status.lyrics_api {
            api if api.model.is_empty() => "No model chosen yet.".into(),
            api => format!("{} at {}", api.model, api.base),
        },
        Live::LyricsKey => if status.lyrics_api.key_saved {
            "API key: saved. Type a new one to replace it."
        } else {
            "API key, if your provider needs one. Visible only until you save."
        }
        .into(),
        Live::Message => home
            .message
            .clone()
            .or_else(|| status.notice.clone())
            .unwrap_or_default(),
        Live::Style => c.preset.label().into(),
        Live::Colours => c.theme.label().into(),
        Live::Timing => offset_label(c.spotify_offset_ms),
        Live::Sleep => sleep_label(c.sleep_timer_min),
        Live::Displays => {
            let n = home.screens.len();
            let hz = refresh_hz.iter().max().map(|h| format!("  •  {h} Hz"));
            let s = if n == 1 { "" } else { "s" };
            format!("{n} display{s}{}", hz.unwrap_or_default())
        }
        Live::Screen => home.screens.get(home.selected).map_or_else(
            || "No screens found yet.".into(),
            |s| {
                format!(
                    "{}: {} × {} pixels, scale {:.0} %, position {:.0}, {:.0}{}",
                    s.setup.name,
                    s.size.0,
                    s.size.1,
                    s.setup.scale * 100.0,
                    s.setup.x,
                    s.setup.y,
                    if s.setup.on { "" } else { ", off" }
                )
            },
        ),
        Live::Layout => match c.layout {
            LayoutMode::Single => "One screen",
            LayoutMode::SharedCanvas => "Shared canvas",
            LayoutMode::Independent => "Each screen",
        }
        .into(),
        Live::Update => status
            .update
            .as_ref()
            .map(|u| format!("Get {}", u.0))
            .unwrap_or_default(),
        Live::Mix(k) => mix_label(k, c.mix.get(k)),
    }
}

fn is_shown(when: When, home: &Home, status: &HomeStatus) -> bool {
    let needs_id = status.spotify == SpotifyStatus::NeedsClientId;
    let connected = status.spotify == SpotifyStatus::Connected;
    match when {
        When::Page(p) => home.page == p,
        When::Menu(m) => home.menu == Some(m),
        When::NeedsClientId => needs_id,
        When::HasClientId => !needs_id,
        When::LoggedOut => !needs_id && !connected,
        When::LoggedIn => connected,
        When::UpdateOut => status.update.is_some(),
        When::Message => home.message.is_some() || status.notice.is_some(),
        When::NoMilkdrop => !status.projectm_available,
        When::HasLooks => !home.looks.is_empty(),
        When::ExportVideo => exportable(home.choices().source, status),
        When::ExtractReview => status.extract.line.is_some(),
        When::ExtractWorking => status.extract.transcription_started.is_some(),
        When::ExtractLog => !status.extract.process_log.is_empty(),
        When::ExtractSuggestion => status.extract.suggestion.is_some(),
        When::LyricsAi => home.choices().lyrics_ai,
        When::LyricsKeySaved => status.lyrics_api.key_saved,
    }
}

fn exportable(source: Source, status: &HomeStatus) -> bool {
    source == Source::Demo || (source == Source::Playlist && status.playlist.is_some())
}

/// Whether a button works now, and whether it stands for the current choice.
fn button_state(action: Action, home: &Home, status: &HomeStatus) -> (bool, bool) {
    let c = home.choices();
    let waiting = status.spotify == SpotifyStatus::Connecting;
    match action {
        Action::Go => (next_step(c.source, status) != Step::Wait, false),
        Action::ExportVideo => (exportable(c.source, status) && !status.exporting, false),
        Action::Extract(button) => {
            use ExtractButton as B;
            let s = &status.extract;
            let enabled = match button {
                B::Cancel => s.cancellable,
                _ if s.busy => false,
                B::Choose => !s.dirty,
                B::Scan | B::Recover | B::Cloud => s.path.is_some() && !s.dirty,
                B::Discard => s.line.is_some(),
                B::Previous => s.line.as_ref().is_some_and(|l| l.index > 0),
                B::Next => s.line.as_ref().is_some_and(|l| l.index + 1 < l.total),
                B::Accept | B::Reject => s.suggestion.is_some(),
                _ => s.line.is_some(),
            };
            (enabled, false)
        }
        Action::Connect | Action::ChangeApp => (!waiting, false),
        Action::Page(p) => (true, home.page == p),
        Action::Menu(m) => (true, home.menu == Some(m)),
        Action::Source(s) => (true, c.source == s),
        Action::Visual(v) => (
            v == VisualChoice::Lyrics || status.projectm_available,
            c.visual == v,
        ),
        Action::Layout(l) => (true, c.layout == l),
        Action::Fullscreen => (true, c.fullscreen),
        Action::ReducedMotion => (true, c.reduced_motion),
        Action::Party => (true, c.party),
        Action::Remote => (true, c.remote),
        Action::SystemSound => (true, c.system_sound),
        Action::CheckUpdates => (true, c.check_updates),
        Action::LyricsAi => (true, c.lyrics_ai),
        Action::Style(p) => (true, c.preset == p),
        Action::Colours(t) => (true, c.theme == t),
        Action::Font(f) => (true, c.lettering == f),
        Action::Mix(k) => (c.preset.is_mixed(), c.mix.get(k) == Amount::More),
        Action::Sleep(m) => (true, c.sleep_timer_min == m),
        Action::Timing(ms) => (true, c.spotify_offset_ms == ms),
        Action::ScreenOn(i) => (true, home.screens.get(i).is_some_and(|s| s.setup.on)),
        Action::ScreenScale(_) | Action::ScreenMove(..) => (!home.screens.is_empty(), false),
        _ => (true, false),
    }
}

/// Fill, edge and text of a button.
fn colours(look: Look, enabled: bool, selected: bool, hot: bool) -> (Color, BorderColor, Color) {
    let all = BorderColor::all;
    let (fill, edge, text) = match (look, selected) {
        (Look::Primary, _) => {
            let fill = if hot {
                Color::srgb(0.86, 1.0, 0.42)
            } else {
                LIME
            };
            (fill, all(fill), BG)
        }
        (Look::Nav, true) => {
            let edge = BorderColor {
                left: LIME,
                ..all(Color::NONE)
            };
            (PURPLE, edge, TEXT)
        }
        (Look::Segment, true) => (LIME, all(LIME), BG),
        (Look::Switch, true) => (LIME, all(LIME), BG),
        (Look::Switch, false) => (if hot { MUTED } else { EDGE }, all(EDGE), TEXT),
        (Look::Tile, true) => (if hot { HOVER } else { CONTROL }, all(LIME), TEXT),
        (Look::Item, true) => (PURPLE, all(PURPLE), TEXT),
        (Look::Nav | Look::Segment | Look::Item, false) => (
            if hot { HOVER } else { Color::NONE },
            all(Color::NONE),
            TEXT,
        ),
        (Look::Plain | Look::Tile, _) => (if hot { HOVER } else { CONTROL }, all(EDGE), TEXT),
    };
    if enabled {
        (fill, edge, text)
    } else {
        (CARD, all(EDGE), MUTED.with_alpha(0.55))
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn refresh(
    home: Res<Home>,
    shell: Res<Shell>,
    focus: Res<InputFocus>,
    by_keyboard: Res<InputFocusVisible>,
    monitors: Query<&Monitor>,
    mut commands: Commands,
    mut texts: Query<(&Live, &mut Text)>,
    mut parts: Query<(&When, &mut Node), Without<Knob>>,
    mut knobs: Query<(&Knob, &mut Node)>,
    mut swatches: Query<(&Swatch, &mut BackgroundColor), Without<Action>>,
    mut buttons: Query<(
        Entity,
        &Action,
        &Look,
        &mut BackgroundColor,
        &mut BorderColor,
        &Hovered,
        Has<Pressed>,
        Has<InteractionDisabled>,
        &Children,
    )>,
    mut captions: Query<&mut TextColor, Without<Fixed>>,
) {
    if shell.running {
        return;
    }
    let status = home.backend.status();
    let hz: Vec<u32> = monitors
        .iter()
        .filter_map(|m| m.refresh_rate_millihertz)
        .map(|h| (h + 500) / 1000)
        .collect();
    for (live, mut text) in &mut texts {
        if matches!(live, Live::ExtractLog) && text.0 == *status.extract.process_log {
            continue;
        }
        text.set_if_neq(Text(live_text(*live, &home, &status, &hz)));
    }
    for (when, mut node) in &mut parts {
        let display = if is_shown(*when, &home, &status) {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != display {
            node.display = display;
        }
    }
    for (knob, mut node) in &mut knobs {
        let on = button_state(knob.0, &home, &status).1;
        let left = px(if on { 18 } else { 2 });
        if node.left != left {
            node.left = left;
        }
    }
    let palette = home.choices().theme.palettes()[0];
    for (s, mut bg) in &mut swatches {
        let c = [palette.background, palette.foreground][s.0 % 2].0;
        bg.set_if_neq(BackgroundColor(Color::srgb_u8(c[0], c[1], c[2])));
    }
    for (e, action, look, mut bg, mut border, hovered, pressed, disabled, kids) in &mut buttons {
        let (enabled, selected) = button_state(*action, &home, &status);
        if enabled == disabled {
            if enabled {
                commands.entity(e).remove::<InteractionDisabled>();
            } else {
                commands.entity(e).insert(InteractionDisabled);
            }
        }
        let (fill, edge, text) = colours(*look, enabled, selected, pressed || hovered.get());
        // Where the Tab key is.
        let edge = if by_keyboard.0 && focus.get() == Some(e) {
            BorderColor::all(TEXT)
        } else {
            edge
        };
        bg.set_if_neq(BackgroundColor(fill));
        border.set_if_neq(edge);
        for k in kids {
            if let Ok(mut c) = captions.get_mut(*k) {
                c.set_if_neq(TextColor(text));
            }
        }
    }
}
