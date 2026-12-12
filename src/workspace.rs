use rust_i18n::t;

pub mod app_coordinator;
pub mod app_menu;
mod audio_preview;
mod caret_hints;
mod clipboard_images;
mod code_screenshot;
mod code_theme;
mod config_watch;
mod conflict_editor;
mod conflict_status;
mod document_translation;
mod documents;
mod edit_history;
mod editor_diagnostics;
mod editor_git;
mod editor_preview;
mod file_details;
mod file_drop;
mod file_icons;
mod file_probe;
mod file_tabs;
mod file_tree;
mod find;
mod folder_icons;
mod git_history;
mod git_panel;
mod git_time;
mod hover_info;
pub(crate) mod image_preview;
mod image_tab;
mod inlay_hints;
mod language_actions;
mod language_picker;
mod language_service;
mod large_file;
mod line_alignment;
mod locator;
mod markdown_editing;
mod markdown_links;
mod markdown_titles;
mod project_gradient;
mod repo_sync;
mod repository_ui;
mod selection_highlight;
mod session;
mod settings;
mod shortcuts;
mod source_history;
mod standalone;
mod system_files;
mod terminal;
mod toast;
mod tree_motion;
mod tree_sticky_scroll;
mod tree_transfer;
mod ui_scale;
mod untitled;
mod viewport_highlight;
mod vim;
mod window_bounds;
#[cfg(test)]
mod worktree_recovery_tests;

pub use app_menu::{
    ClearRecentItems, CloseWindow, CycleTheme, HideApp, MinimizeWindow, NewFile, NewWindow,
    OpenContainingRepository, OpenLocalFile, OpenLocalFileStandalone, QuitApp, SaveFileAs,
    SelectLanguage, ZoomWindow,
};
pub(crate) use document_translation::TranslationView;
pub use window_bounds::{repository_window_bounds, standalone_window_bounds};

use editor_preview::{EditorPreviews, PreviewKind};
use file_details::{EditorLoad, FileInformation};
use file_icons::file_type_icon;
use git_panel::GitPanel;
use language_service::{
    LanguageService, LanguageServicePanel, ServerKey, ServerProject, WorktreeLanguageState,
};
use project_gradient::{PaneGradient, ProjectGradient};
use repository_ui::RepositoryUi;
use settings::SettingsWindow;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    env, fs,
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use anyhow::Result;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_base::input::InvalidUtf8;
use gpui_component::{
    ActiveTheme, Colorize as _, Disableable as _, Icon, Placement, Selectable as _, Sizable as _,
    StyledExt, Theme, ThemeMode, TitleBar, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    input::{
        Editor, EditorState, Enter, IndentInline, Input, InputEvent, InputState, Rope, Search,
    },
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    native_menu::NativeMenu,
    resizable::HandleEdge,
    scroll::{Scrollbar, ScrollbarAxis, ScrollbarHandle, ScrollbarMode, thin_scrollbar},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex, window_corner_radii, window_paddings,
};
use gpui_kit_assets::IconName;

use crate::{
    config::{CodeContrast, CodeTheme, ConfigFile, Lsp, Theme as ThemePreference},
    docs::{self, Destination, DocReader, DocumentTree},
    image_viewer::Preview,
    lsp::{self, EditorLsp},
    paths,
    repository::{Document, Entry, Location, Repository, Store, WindowGeometry, WindowSlot},
    session::{
        EditorPreviewLocation, EditorPreviewMode, FilePosition, SourceLocation, WorktreeSession,
    },
    tabs::TabSession,
};

actions!(
    workspace,
    [
        OpenRepository,
        CloseRepositoryPicker,
        NextRepositoryPath,
        PreviousRepositoryPath,
        CompleteRepositoryPath,
        FindInDocument,
        FindNextMatch,
        FindPreviousMatch,
        OpenLocator,
        FindReferences,
        FormatDocument,
        SaveFile,
        ToggleWrap,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleTerminal,
        ClearCommitMarkers,
        ViewFileGitHistory,
        ViewSelectionGitHistory,
        ToggleSettings,
        CloseSettings
    ]
);

#[derive(Action, Clone, Copy, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub struct SwitchWorkspaceView(pub WorkspaceView);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
struct CopyPathAndLine(String);

impl CopyPathAndLine {
    fn new(path: &Path, line: usize) -> Self {
        Self(format!("{}:{line}", paths::display(path)))
    }

    fn menu(self, menu: NativeMenu) -> NativeMenu {
        menu.menu_with_icon(
            t!("editor.copy_path_and_line"),
            IconName::Link2,
            Box::new(self),
        )
    }

    fn copy(&self, _: &mut Window, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.0.clone()));
    }

    fn copy_with_feedback(&self, window: &mut Window, cx: &mut App) {
        self.copy(window, cx);
        toast::path_and_line_copied(&self.0, window, cx);
    }
}

#[derive(Clone)]
pub(crate) struct PaneDrag {
    pub(crate) edge: HandleEdge,
    offset: Rc<Cell<Pixels>>,
}

impl PaneDrag {
    pub(crate) fn offset(&self) -> Pixels {
        self.offset.get()
    }
}

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

const TOPBAR_HEIGHT: Pixels = px(36.);
const FILE_TOOLBAR_HEIGHT: Pixels = px(36.);
const TAB_BAR_BUTTON_SIZE: Pixels = px(22.);
const TAB_CLOSE_BUTTON_SIZE: Pixels = px(20.);
const TAB_CLOSE_ICON_SIZE: Pixels = px(14.);
const STATUS_BUTTON_HEIGHT: Pixels = px(22.);
const FILE_TREE_MIN_WIDTH: Pixels = px(160.);
const PANE_RESIZE_GUTTER: Pixels = px(5.);
const PANE_RESIZE_HIT_WIDTH: Pixels = px(4.);
const PANE_SHADOW_OPACITY: f32 = 0.09;
const DARK_PANE_DIVIDER: u32 = 0x3d4048;
const RECENT_REPOSITORY_LIMIT: usize = 3;
const EDITOR_JUMP_CONTEXT_LINES: usize = 5;

fn pane_resize_handle<T: 'static, E: 'static + Render>(
    id: &'static str,
    axis: Axis,
    draw_divider: bool,
) -> gpui_base::ResizeHandle<T, E> {
    gpui_base::resize_handle(id, axis)
        .with_hover_delay(Duration::from_millis(120))
        .with_scroll_passthrough()
        .with_appearance(Rc::new(move |handle, window, cx| {
            use gpui_base::{ResizeHandleState, Transition, transition};

            let (length, opacity) = match handle.state() {
                ResizeHandleState::Idle => (px(0.), 0.),
                ResizeHandleState::Hovered => (px(32.), 0.7),
                ResizeHandleState::Pressed => (px(44.), 0.9),
                ResizeHandleState::Dragging => (px(52.), 1.),
            };
            let theme = cx.theme();
            let (border, accent, radius) = (theme.border, theme.accent, theme.radius_full());
            let motion = theme.motion_tokens();
            let policy = Transition::new(motion.duration_fast).easing(motion.easing_move.clone());
            let length = transition("pane-thumb-length", length, policy.clone(), window, cx);
            let opacity =
                transition("pane-thumb-opacity", opacity, policy, window, cx).clamp(0., 1.);
            let thickness = px(4.);
            let offset = (px(1.) - thickness) * 0.5;

            Some(
                div()
                    .flex_none()
                    .flex()
                    .when(draw_divider, |line| line.bg(border))
                    .map(|line| match axis {
                        Axis::Horizontal => line.w(px(1.)).h_full().items_center(),
                        Axis::Vertical => line.h(px(1.)).w_full().items_start().justify_center(),
                    })
                    .when(length > px(0.5), |line| {
                        // Draw above both panes and their borders, below popups.
                        line.child(deferred(
                            div()
                                .flex_none()
                                .rounded(radius)
                                .bg(accent)
                                .opacity(opacity)
                                .map(|pill| match axis {
                                    Axis::Horizontal => pill.w(thickness).h(length).ml(offset),
                                    Axis::Vertical => pill.h(thickness).w(length).mt(offset),
                                }),
                        ))
                    })
                    .into_any_element(),
            )
        }))
}

fn corner_resize_handle(
    id: &'static str,
    label: impl Into<SharedString>,
    color: Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .aria_label(label)
        .group(id)
        .absolute()
        .right_0()
        .bottom_0()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::ResizeUpLeftDownRight)
        .child(
            div()
                .flex()
                .opacity(0.)
                .group_hover(id, |icon| icon.opacity(1.))
                .child(icon(IconName::MoveDiagonal2, color, 11.)),
        )
}

fn resize_from_corner(
    start: Bounds<Pixels>,
    delta: Point<Pixels>,
    limit: Point<Pixels>,
    minimum: Size<Pixels>,
) -> Size<Pixels> {
    let max_width = (limit.x - start.left()).max(px(0.));
    let max_height = (limit.y - start.top()).max(px(0.));
    let min_width = minimum.width.min(start.size.width).min(max_width);
    let min_height = minimum.height.min(start.size.height).min(max_height);
    size(
        (start.size.width + delta.x).clamp(min_width, max_width),
        (start.size.height + delta.y).clamp(min_height, max_height),
    )
}

#[track_caller]
pub(crate) fn pane_scrollbar<H: ScrollbarHandle + Clone>(handle: &H) -> Scrollbar {
    thin_scrollbar(handle).styles(|styles| styles.thumb(|thumb| thumb.inset(px(4.))))
}

pub(crate) fn scroll_row_with_context(
    scroll: &ScrollHandle,
    row: std::ops::Range<Pixels>,
    viewport_height: Pixels,
    max_scroll: Pixels,
    top_inset: Pixels,
    context: (Pixels, Pixels),
) {
    let (before, after) = context;
    let available = (viewport_height - (row.end - row.start) - top_inset).max(px(0.));
    let context_height = before + after;
    let scale = if context_height > available {
        available / context_height
    } else {
        1.
    };
    let min_top = row.end + after * scale - viewport_height;
    let max_top = row.start - top_inset - before * scale;
    let offset = scroll.offset();
    let target = (-offset.y)
        .clamp(min_top.min(max_top), max_top)
        .clamp(px(0.), max_scroll);
    if -target != offset.y {
        scroll.set_offset(point(offset.x, -target));
    }
}

pub(crate) fn panel_resize(id: &'static str, edge: HandleEdge, top: Pixels) -> impl IntoElement {
    div()
        .absolute()
        .top(top)
        .bottom_0()
        .w(PANE_RESIZE_HIT_WIDTH)
        .map(|band| match edge {
            HandleEdge::Leading => band.left_0(),
            HandleEdge::Trailing => band.right_0(),
        })
        .child(
            pane_resize_handle(id, Axis::Horizontal, true)
                .inside(edge)
                .with_hit_padding(
                    PANE_RESIZE_HIT_WIDTH - px(1.),
                    PANE_RESIZE_HIT_WIDTH - px(1.),
                )
                .on_drag_from_press(
                    PaneDrag {
                        edge,
                        offset: Rc::new(Cell::new(px(0.))),
                    },
                    |drag, position, _, cx| {
                        let offset = match drag.edge {
                            HandleEdge::Leading => position.x,
                            HandleEdge::Trailing => position.x - PANE_RESIZE_HIT_WIDTH,
                        };
                        // GPUI retains the payload separately from the drag view.
                        drag.offset.set(offset);
                        cx.new(|_| drag.clone())
                    },
                ),
        )
}

fn pane_edge(edge: HandleEdge, top: Pixels, mode: ThemeMode) -> impl IntoElement {
    let line = px(1.);
    let (inset, width, background) = if mode.is_dark() {
        (px(0.), line, rgb(DARK_PANE_DIVIDER).into())
    } else {
        let black = Hsla::black();
        let (start, end) = match edge {
            HandleEdge::Leading => (black.opacity(PANE_SHADOW_OPACITY), black.opacity(0.)),
            HandleEdge::Trailing => (black.opacity(0.), black.opacity(PANE_SHADOW_OPACITY)),
        };
        (
            line,
            PANE_RESIZE_GUTTER - line,
            linear_gradient(
                90.,
                linear_color_stop(start, 0.),
                linear_color_stop(end, 1.),
            ),
        )
    };
    // Paint inside the resize band without inserting a hitbox over the handle.
    let edge_paint = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| window.paint_quad(fill(bounds, background)),
    )
    .absolute()
    .top(top)
    .bottom_0()
    .w(width);
    match edge {
        HandleEdge::Leading => edge_paint.left(inset),
        HandleEdge::Trailing => edge_paint.right(inset),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) bg: Hsla,
    pub(crate) elevated: Hsla,
    titlebar: Hsla,
    nav_track: Hsla,
    nav_hover: Option<Hsla>,
    nav_selected: Hsla,
    repository_icon: Hsla,
    locator_icon: Hsla,
    topbar_action_icon: Hsla,
    pub(crate) soft: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) border: Hsla,
    pub(crate) surface: Hsla,
    pub(crate) ink: Hsla,
    pub(crate) muted: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) danger: Hsla,
    /// Border color for unchecked custom controls such as checkboxes, which have transparent backgrounds.
    pub(crate) control: Hsla,
}

fn editor_scroll_viewport(state: &Entity<EditorState>, background: Hsla, enabled: bool) -> Div {
    div()
        .relative()
        .when(enabled && background.is_opaque(), |viewport| {
            let state = state.clone();
            viewport
                .partial_scroll(move |cx| state.read(cx).scroll_offset().y)
                .child(scroll_viewport_background(background))
        })
}

fn editor_row_at_point(editor: &EditorState, point: Point<Pixels>) -> Option<usize> {
    if !editor.input_bounds().contains(&point) {
        return None;
    }
    editor.visible_row_range()?.find(|&row| {
        editor
            .projected_line_bounds(row)
            .is_some_and(|bounds| point.y >= bounds.top() && point.y < bounds.bottom())
    })
}

pub(crate) fn scroll_viewport_background(background: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let radii = window_corner_radii(window, cx);
            let padding = window_paddings(window);
            let viewport = window.viewport_size();
            let frame_right = viewport.width - padding.right;
            let frame_bottom = viewport.height - padding.bottom;
            let near_bottom = frame_bottom - bounds.bottom();
            let left = bounds.left() - padding.left;
            let right = frame_right - bounds.right();
            let frame_radius = cx.theme().window_radius;
            let round_left =
                radii.bottom_left > px(0.) && left < frame_radius && near_bottom < frame_radius;
            let round_right =
                radii.bottom_right > px(0.) && right < frame_radius && near_bottom < frame_radius;
            if !round_left && !round_right {
                window.paint_quad(fill(bounds, background));
                return;
            }

            // Align the arcs with the frame, even when the viewport only covers part of a corner.
            let border_width = frame_radius - radii.bottom_left.max(radii.bottom_right);
            let mut origin = bounds.origin;
            let mut end = bounds.bottom_right();
            end.y = frame_bottom - border_width;
            let mut corners = Corners::default();
            if round_left {
                origin.x = padding.left + border_width;
                corners.bottom_left = radii.bottom_left;
            }
            if round_right {
                end.x = frame_right - border_width;
                corners.bottom_right = radii.bottom_right;
            }
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(PaintQuad {
                    corner_radii: corners,
                    ..fill(Bounds::from_corners(origin, end), background)
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

impl Palette {
    pub(crate) fn for_mode(mode: ThemeMode) -> Self {
        let [
            bg,
            elevated,
            soft,
            hover,
            border,
            surface,
            ink,
            muted,
            accent,
            warning,
            danger,
            control,
        ] = match mode {
            ThemeMode::Dark => [
                0x141518, 0x1c1d22, 0x232428, 0x2b2c32, 0x2e2f36, 0x3b414e, 0xdcdde2, 0xa3a5ad,
                0x8ea2ff, 0xd3a95f, 0xe3837a, 0x757983,
            ],
            ThemeMode::Light => [
                0xffffff, 0xffffff, 0xf5f6f9, 0xeceff5, 0xe4e4df, 0xd7dce8, 0x303540, 0x697386,
                0x4f6bed, 0xa7741f, 0xc0453b, 0x878d9a,
            ],
        }
        .map(|color| rgb(color).into());
        let [repository_icon, locator_icon, topbar_action_icon] = match mode {
            ThemeMode::Dark => [0xc0b4f4, 0xceb5ff, 0xaab9d4],
            ThemeMode::Light => [0x4e4d9f, 0x633db1, 0x526480],
        }
        .map(|color| rgb(color).into());
        Self {
            bg,
            elevated,
            titlebar: if mode == ThemeMode::Light {
                soft
            } else {
                elevated
            },
            nav_track: rgb(if mode == ThemeMode::Light {
                0xe8ebf1
            } else {
                0x15161a
            })
            .into(),
            nav_hover: None,
            nav_selected: if mode.is_dark() {
                rgb(0x383838).into()
            } else {
                elevated
            },
            repository_icon,
            locator_icon,
            topbar_action_icon,
            soft,
            hover,
            border,
            surface,
            ink,
            muted,
            accent,
            warning,
            danger,
            control,
        }
    }
}

pub fn apply_theme(mode: ThemeMode, cx: &mut App) {
    apply_theme_with_fonts(
        mode,
        px(crate::config::Appearance::default().ui_font_size as f32),
        None,
        None,
        None,
        CodeTheme::default(),
        CodeContrast::Enhanced,
        cx,
    );
}

/// The monospace font configured for the code editor, when it is installed.
struct CodeFontOverride(Option<SharedString>);

impl Global for CodeFontOverride {}

/// The family every code surface outside the code editor draws in: code blocks
/// and inline code in documents, code snippets in the UI, and the markdown in
/// the editor's LSP popovers.
pub(crate) fn ui_code_font(cx: &App) -> SharedString {
    cx.try_global::<CodeFontOverride>()
        .and_then(|font| font.0.clone())
        .unwrap_or_else(|| cx.theme().mono_font_family.clone())
}

fn code_font_features(ligatures: bool) -> FontFeatures {
    FontFeatures(Arc::new(
        ["calt", "liga", "clig"]
            .map(|tag| (tag.into(), u32::from(ligatures)))
            .into(),
    ))
}

fn apply_theme_with_fonts(
    mode: ThemeMode,
    ui_font_size: Pixels,
    ui_font: Option<SharedString>,
    code_font: Option<SharedString>,
    fallbacks: Option<FontFallbacks>,
    code_theme: CodeTheme,
    code_contrast: CodeContrast,
    cx: &mut App,
) {
    Theme::change(mode, None, cx);
    let palette = Palette::for_mode(mode);
    let mono_font = kde_monospace().filter(|font| cx.text_system().all_font_names().contains(font));
    cx.set_global(CodeFontOverride(code_font));
    Theme::update(cx, |theme| {
        let mut highlight = code_theme::highlight_theme(
            code_theme,
            code_contrast,
            mode,
            &[palette.bg, palette.elevated, palette.soft],
        );
        code_theme::apply_diff_contrast(
            std::sync::Arc::make_mut(&mut highlight),
            code_theme,
            code_contrast,
            mode,
        );
        theme.highlight_theme = highlight;
        theme.window_radius = px(10.);
        theme.font_size = ui_font_size;
        theme.control_font_size = ui_font_size;
        theme.mono_font_size = px(13.5);
        theme.hover_inline_code_size = Some(px(12.));
        theme.font_family = ui_font.unwrap_or_else(|| {
            let config = if mode.is_dark() {
                &theme.dark_theme
            } else {
                &theme.light_theme
            };
            config
                .font_family
                .clone()
                .unwrap_or_else(|| ".SystemUIFont".into())
        });
        theme.font_fallbacks = fallbacks;
        if let Some(font) = mono_font {
            theme.mono_font_family = font.into();
        }
        theme.colors.background = palette.bg;
        theme.colors.foreground = palette.ink;
        theme.colors.border = palette.border;
        theme.colors.muted = palette.soft;
        theme.colors.muted_foreground = palette.muted;
        theme.colors.title_bar = palette.elevated;
        theme.colors.title_bar_border = palette.bg;
        theme.colors.accent = palette.accent;
        theme.colors.secondary_foreground = palette.muted;
        theme.colors.primary = palette.accent;
        theme.colors.button_primary = palette.accent;
        theme.colors.button_primary_hover = palette.accent.mix_oklab(palette.ink, 0.94);
        theme.colors.button_primary_active = palette.accent.mix_oklab(palette.ink, 0.88);
        theme.colors.button_primary_foreground = if mode.is_dark() {
            palette.bg
        } else {
            Hsla::white()
        };
        theme.colors.secondary_hover = palette.hover;
        theme.colors.secondary_active = palette.hover;
        theme.colors.button_active = palette.hover.mix_oklab(palette.ink, 0.90);
        theme.colors.button_secondary = palette.hover;
        theme.colors.button_secondary_foreground = palette.ink;
        theme.colors.button_secondary_hover = palette.hover.mix_oklab(palette.ink, 0.94);
        theme.colors.button_secondary_active = theme.colors.button_active;
        theme.colors.ring = palette.accent;
        theme.focus_ring = false;
        theme.colors.link = palette.accent;
        theme.colors.caret = palette.accent;
        theme.colors.selection = palette.accent.opacity(0.23);
        theme.colors.popover = palette.elevated;
        theme.colors.popover_foreground = palette.ink;
        theme.radius = px(8.);
        theme.notification.placement = toast::PLACEMENT;
    });
}

fn kde_monospace() -> Option<String> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let settings = fs::read_to_string(config.join("kdeglobals")).ok()?;
    settings
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[General]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| {
            (key.trim() == "fixed").then(|| {
                value
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            })
        })
}

enum FileOpen {
    Select {
        preview: bool,
        position: Option<SourcePosition>,
    },
    Tree {
        preview: bool,
    },
    ImageBrowse,
    Jump {
        position: Option<SourcePosition>,
        from: SourceLocation,
    },
    Locate {
        position: Option<(std::ops::Range<usize>, [u8; 32])>,
        paged_line: Option<u32>,
        from: Option<crate::session::SourceLocation>,
    },
    DocumentLink {
        from: crate::session::SourceLocation,
        line: Option<u32>,
    },
    History {
        index: usize,
        position: Option<FilePosition>,
        editor_preview: Option<EditorPreviewLocation>,
    },
    Background,
    Startup,
    Restore {
        from: Option<SourceLocation>,
        preserve_tree: bool,
    },
}

impl FileOpen {
    fn is_image_browse(&self) -> bool {
        matches!(
            self,
            Self::ImageBrowse | Self::DocumentLink { line: None, .. }
        )
    }
}

enum SourcePosition {
    Lsp(lsp_types::Position),
    Terminal(Option<lsp_types::Position>),
    MarkdownFragment(String),
    Diff(DiffSource),
}

struct DiffSource {
    row: usize,
    snapshot: Option<Task<Option<Rope>>>,
}

fn map_diff_source_row(
    row: usize,
    snapshot: Task<Option<Rope>>,
    current: Rope,
    cx: &App,
) -> Task<usize> {
    cx.background_spawn(async move {
        let Some(snapshot) = snapshot.await else {
            return row;
        };
        line_alignment::LineAlignment::between(&snapshot, &current)
            .and_then(|alignment| alignment.approximate_current_row(row))
            .unwrap_or(row)
    })
}

fn reveal_editor_range(
    editor: &mut EditorState,
    range: std::ops::Range<usize>,
    leading_block: Option<usize>,
    animate: bool,
    focus_window: Option<&mut Window>,
    cx: &mut Context<EditorState>,
) {
    use gpui_component::input::RopeExt as _;
    editor.unfold_at(editor.text().offset_to_position(range.start), cx);
    if !range.is_empty() {
        editor.unfold_at(editor.text().offset_to_position(range.end), cx);
    }
    editor.set_selected_range(range, cx);
    if let Some(window) = focus_window {
        editor.focus(window, cx);
    }
    editor.scroll_to_caret_with_context(EDITOR_JUMP_CONTEXT_LINES, leading_block, cx);
    if animate {
        editor.animate_pending_scroll();
    }
}

fn flash_editor_range(
    editor: &mut EditorState,
    range: std::ops::Range<usize>,
    cx: &mut Context<EditorState>,
) {
    use gpui_component::input::{RangeDecoration, RangeDecorationStyle};
    let accent = cx.theme().accent.opacity(0.4);
    let decoration = editor.create_range_decorations_collection(
        vec![
            RangeDecoration::new(range)
                .with_style(RangeDecorationStyle::Fill)
                .with_color(accent),
        ],
        cx,
    );
    cx.spawn(async move |_, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(700))
            .await;
        cx.update(|cx| decoration.dispose(cx));
    })
    .detach();
}

enum DocumentNavigation {
    Record(Option<crate::session::SourceLocation>),
    Replay {
        index: usize,
        location: crate::session::DocumentLocation,
    },
}

struct DocumentOpen {
    navigation: Option<DocumentNavigation>,
    path: PathBuf,
    fragment: Option<String>,
    position: Option<(std::ops::Range<usize>, [u8; 32])>,
}

type ReviewBufferCallback =
    Box<dyn FnOnce(&mut Workspace, Result<()>, &mut Window, &mut Context<Workspace>)>;

#[derive(Clone)]
struct FileBuffer {
    document: Document,
    text: Rope,
    saved: Rope,
    lsp_config: Option<Arc<crate::language::worktree::WorktreeLsp>>,
}

impl FileBuffer {
    fn new(mut document: Document) -> Self {
        let text = document.into_rope();
        let saved = if document.large_file {
            Rope::new()
        } else if document.restored {
            Rope::from(document.saved_text.as_str())
        } else {
            text.clone()
        };
        Self {
            document,
            text,
            saved,
            lsp_config: None,
        }
    }

    fn with_project(mut self, repo: &Repository, path: &Path) -> (Self, Option<ServerProject>) {
        let config = repo.worktree_lsp.read().unwrap().clone();
        let project = ServerProject::with_config(repo, path, &config, None);
        self.lsp_config = Some(config);
        (self, project)
    }
}

#[derive(Default)]
struct DraftWrite {
    revision: u64,
    result: Option<Result<bool>>,
}

struct OpenFile {
    path: PathBuf,
    document: Document,
    editor: Entity<EditorState>,
    language_override: Option<String>,
    committed: Rope,
    committed_invalid_utf8: Arc<Vec<InvalidUtf8>>,
    saved: Rope,
    draft_write: Arc<Mutex<DraftWrite>>,
    revision: u64,
    queued_revision: Option<u64>,
    draft_deferred: bool,
    _changes: Subscription,
    _editor_observer: Subscription,
    _input_edits: Subscription,
    newline: Option<crate::lsp::Newline>,
    newline_task: Task<()>,
    server_project: Option<ServerProject>,
    language_server: Option<Rc<EditorLsp>>,
    _lsp_resolve: Task<()>,
    _lsp_refresh: Task<()>,
    diagnostic_settler: Rc<RefCell<language_service::DiagnosticSettler>>,
    inlay_hints: inlay_hints::InlayHints,
    caret_hints: caret_hints::CaretHints,
    selection_highlight: selection_highlight::SelectionHighlight,
    dirty: bool,
    large_file: bool,
    wrap_may_lag: bool,
    saved_revision: u64,
    pending_draft: bool,
    unconfirmed_save: Option<(Rope, Arc<Vec<InvalidUtf8>>)>,
    external: Option<([u8; 32], Rope, Arc<Vec<InvalidUtf8>>)>,
    missing: bool,
    sync_revision: u64,
    wrap: bool,
    git: editor_git::EditorGit,
    conflict: conflict_editor::ConflictBufferState,
    restore_position: Option<FilePosition>,
    vim: vim::Source,
}

impl OpenFile {
    fn has_unsaved_changes(&self) -> bool {
        self.committed != self.saved
            || self.committed_invalid_utf8 != self.document.saved_invalid_utf8
    }

    fn is_dirty(&self) -> bool {
        if self.large_file {
            self.dirty || self.revision != self.saved_revision
        } else {
            self.dirty || (self.pending_draft && self.has_unsaved_changes())
        }
    }

    fn flush_draft(&mut self, repo: Option<&Repository>, store: &Store) -> Result<()> {
        if self.large_file {
            self.pending_draft = false;
            return Ok(());
        }
        if !self.pending_draft || untitled::is_untitled(&self.path) {
            return Ok(());
        }
        let mut write = self.draft_write.lock().unwrap();
        let dirty = match write
            .result
            .take()
            .filter(|_| write.revision == self.revision)
        {
            Some(Ok(dirty)) => dirty,
            _ => {
                let text = self.committed.to_string();
                let dirty = self.has_unsaved_changes();
                store.update_editor_buffer_draft(
                    repo,
                    &self.path,
                    self.document.edit_baseline(),
                    dirty.then_some(text.as_str()),
                    &self.committed_invalid_utf8,
                )?;
                dirty
            }
        };
        write.revision = self.revision;
        self.queued_revision = None;
        self.draft_deferred = false;
        self.dirty = dirty;
        self.pending_draft = false;
        Ok(())
    }

    fn apply_wrap(&mut self, wrap: bool, window: &mut Window, cx: &mut App) {
        if self.wrap != wrap {
            self.wrap = wrap;
            self.editor
                .update(cx, |editor, cx| editor.set_soft_wrap(wrap, window, cx));
        }
    }
}

const WRAP_SLOW_FILE_BYTES: usize = 16 * 1024 * 1024;
const WRAP_SLOW_ASCII_LINE_BYTES: usize = 2 * 1024 * 1024;

pub(in crate::workspace) fn compute_wrap_may_lag(
    large_file: bool,
    document: &Document,
    rope: &Rope,
) -> bool {
    if !large_file {
        return false;
    }
    if rope.len() > WRAP_SLOW_FILE_BYTES || document.max_line_bytes > WRAP_SLOW_ASCII_LINE_BYTES {
        return true;
    }
    if document.max_line_bytes > crate::repository::LONG_LINE_THRESHOLD_BYTES {
        let row = document.longest_row.min(
            rope.len_lines(gpui_base::input::LineType::LF)
                .saturating_sub(1),
        );
        if !rope
            .line(row, gpui_base::input::LineType::LF)
            .chunks()
            .all(|chunk| chunk.is_ascii())
        {
            return true;
        }
    }
    if rope.len() > crate::repository::LARGE_FILE_MODE_BYTES as usize
        && !rope.chunks().take(256).all(|chunk| chunk.is_ascii())
    {
        return true;
    }
    false
}

pub use crate::session::WorkspaceView;

#[derive(Clone)]
struct TreeRow {
    entry: Entry,
    depth: usize,
    parent: Option<usize>,
    subtree_end: usize,
    expanded: bool,
    dimmed: bool,
    guides: file_tree::TreeGuides,
}

pub struct Workspace {
    store: Arc<Store>,
    config: ConfigFile,
    vim: vim::WorkspaceState,
    _vim_key_interceptor: Subscription,
    ai: crate::ai::Service,
    settings: Option<SettingsWindow>,
    messages: Entity<toast::Messages>,
    startup_lsp: Lsp,
    lsp_window: AnyWindowHandle,
    editor_font: Option<SharedString>,
    terminal_font: Option<SharedString>,
    repository: Option<Arc<Repository>>,
    // Refresh the tree without replacing the active repository's identity for in-flight work.
    repository_snapshot: Option<Arc<Repository>>,
    recent_ssh_repositories: VecDeque<Arc<Repository>>,
    tree_status_task: Task<()>,
    tree_load_pending: BTreeSet<PathBuf>,
    tree_reveal: Option<repo_sync::TreeRevealTarget>,
    tree_operation_reveal: Option<repo_sync::TreeOperationReveal>,
    tree_selected: Option<PathBuf>,
    docs_tree_task: Task<()>,
    docs_tree_reveal: Option<repo_sync::TreeRevealTarget>,
    docs_tree_seeded: bool,
    docs_scan_pending: bool,
    docs_tree_complete: bool,
    recent_docs: VecDeque<documents::CachedDocs>,
    repository_watch_pending: bool,
    docs_tree_loading: bool,
    docs_tree_dirty: bool,
    workspace_refresh: Task<()>,
    workspace_refresh_pending: crate::git::watch::RepoChanges,
    workspace_refreshing: bool,
    tree_status: Rc<file_tree::TreeStatus>,
    tree_edit: Option<file_tree::TreeEdit>,
    tree_busy: bool,
    tree_focus: FocusHandle,
    tree_keyboard_path: PathBuf,
    tree_drop_target: Option<(PathBuf, bool)>,
    tree_clipboard: Option<tree_transfer::TreeClipboard>,
    system_files: system_files::SystemFiles,
    standalone: bool,
    standalone_home: Option<PathBuf>,
    untitled_titles: HashMap<PathBuf, String>,
    untitled_destinations: HashMap<PathBuf, PathBuf>,
    standalone_watched_dirs: BTreeSet<PathBuf>,
    language_picker: language_picker::LanguagePicker,
    editor_diagnostics: editor_diagnostics::EditorDiagnostics,
    #[cfg(not(target_os = "macos"))]
    app_menu: app_menu::InlineAppMenu,
    docs_tree_width: Pixels,
    editor_tree_width: Pixels,
    pub(crate) outline_width: Pixels,
    pub(crate) outline_visibility: Option<bool>,
    language_servers: HashMap<ServerKey, LanguageService>,
    worktree_language: WorktreeLanguageState,
    lsp_panel: Option<LanguageServicePanel>,
    language_action_groups: BTreeMap<u64, Vec<PathBuf>>,
    language_rename: Task<()>,
    language_format: Task<()>,
    expanded: BTreeSet<PathBuf>,
    rows: Rc<Vec<TreeRow>>,
    tree_scroll: UniformListScrollHandle,
    tree_horizontal: file_tree::TreeHorizontalScroll,
    tree_motion: std::cell::RefCell<tree_motion::TreeMotion<TreeRow>>,
    tabs: TabSession,
    source_caret: Option<(u64, crate::session::SourceLocation)>,
    source_click: Option<(u64, crate::session::SourceLocation)>,
    files: HashMap<PathBuf, OpenFile>,
    large_files: HashMap<PathBuf, Entity<large_file::LargeFileView>>,
    file_information_focus: FocusHandle,
    file_information: HashMap<PathBuf, FileInformation>,
    file_formats: Rc<HashMap<PathBuf, file_icons::KnownFormat>>,
    file_probes: file_probe::FileProbes,
    markdown_titles: markdown_titles::MarkdownTitles,
    tab_scroll: ScrollHandle,
    tab_viewport_width: Pixels,
    tabs_overflow: bool,
    open_files_list: bool,
    open_files_scroll: UniformListScrollHandle,
    close_queue: VecDeque<PathBuf>,
    confirming_close: bool,
    after_tab_close: Option<AfterTabClose>,
    view: WorkspaceView,
    git: Option<Entity<GitPanel>>,
    git_edit: HashSet<PathBuf>,
    git_history: git_history::GitHistory,
    commit_markers: editor_git::commits::CommitMarkers,
    git_watch: Task<()>,
    pub(in crate::workspace) conflict_session: Option<crate::git::ConflictSession>,
    pub(in crate::workspace) conflict_data: HashMap<PathBuf, crate::git::ConflictFileData>,
    conflict_data_loading: HashSet<PathBuf>,
    conflict_session_gen: u64,
    conflict_session_task: Task<()>,
    pub(in crate::workspace) conflict_busy: bool,
    pub(in crate::workspace) special_conflict_previews:
        HashMap<PathBuf, conflict_editor::SpecialConflictImages>,
    pub(in crate::workspace) conflict_status: conflict_status::ConflictStatusState,
    pub(in crate::workspace) conflict_status_open: bool,
    docs_tree: Rc<DocumentTree>,
    docs_expanded: BTreeSet<PathBuf>,
    doc: Option<Entity<DocReader>>,
    doc_loading: Option<DocumentOpen>,
    doc_open_failed: bool,
    doc_reload_warning: Option<SharedString>,
    doc_task: Task<()>,
    doc_sync: Task<()>,
    doc_refresh_after_open: Option<PathBuf>,
    open_documents_list: bool,
    open_documents_scroll: UniformListScrollHandle,
    document_list_selection: usize,
    document_list_trigger: FocusHandle,
    document_list_focus: FocusHandle,
    focus: FocusHandle,
    repository_ui: RepositoryUi,
    locator: locator::Locator,
    terminals: terminal::Terminals,
    file_task: Task<()>,
    image_preview: Option<Preview>,
    image_preview_focus: FocusHandle,
    image_viewer_focus: FocusHandle,
    image_preview_return_focus: Option<FocusHandle>,
    images: HashMap<PathBuf, image_tab::ImageTab>,
    editor_previews: EditorPreviews,
    document_translation: document_translation::DocumentTranslation,
    audio_preview: audio_preview::AudioPreview,
    review_loads: HashMap<PathBuf, Vec<ReviewBufferCallback>>,
    saving: BTreeSet<PathBuf>,
    connection_watch: Task<()>,
    worktree_watch: Task<()>,
    repository_watch: Task<()>,
    repository_watch_active: bool,
    loading_file: Option<(PathBuf, FileOpen)>,
    visible_editor: Option<EntityId>,
    draft_task: Task<()>,
    session: WorktreeSession,
    session_write: Arc<Mutex<session::SessionWriter>>,
    session_revision: u64,
    startup_view: Option<WorkspaceView>,
    saved_window: Option<(WindowSlot, WindowGeometry)>,
    pending_window: Option<(WindowSlot, WindowGeometry)>,
    window_write: Task<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepositoryOpen {
    Direct,
    Cli,
    Remembered,
    Start { remembered: bool },
    Recovery,
    Locator { remembered: bool },
}

enum AfterTabClose {
    Window,
    Repository {
        location: Location,
        directory: Option<PathBuf>,
        ssh: Option<crate::remote::SshSession>,
        open: RepositoryOpen,
    },
}

impl Workspace {
    #[doc(hidden)]
    pub fn window_options(config: &ConfigFile) -> WindowOptions {
        let mut options = TitleBar::window_options();
        if !config.current().appearance.throttle_inactive_windows {
            options.inactive_frame_interval = None;
        }
        options
    }

    pub fn new(
        store: Arc<Store>,
        view: WorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_config(store, ConfigFile::from_environment(), view, window, cx)
    }

    pub fn with_config(
        store: Arc<Store>,
        config: ConfigFile,
        view: WorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_startup_view(store, config, Some(view), window, cx)
    }

    pub fn with_startup_view(
        store: Arc<Store>,
        config: ConfigFile,
        view: Option<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_window(store, config, view, false, window, cx)
    }

    fn with_window(
        store: Arc<Store>,
        config: ConfigFile,
        view: Option<WorkspaceView>,
        standalone: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::language::resources::LanguageResources::initialize(cx);
        gpui_component::input::set_hover_markdown_extensions(
            cx,
            crate::docs::hover_markdown_extensions,
        );
        let repository_mode = !standalone;
        shortcuts::initialize(&config, cx);
        #[cfg(target_os = "linux")]
        if repository_mode && matches!(cx.compositor_name(), "Wayland" | "X11") {
            let probe = cx.background_spawn(async { system_files::SystemFiles::load() });
            cx.spawn(async move |workspace, cx| {
                let actions = probe.await;
                _ = workspace.update(cx, |workspace, cx| {
                    workspace.system_files = actions;
                    cx.notify();
                });
            })
            .detach();
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.on_app_quit(|this, cx| {
            this.audio_preview.stop();
            if let Err(error) = this.flush_session(cx) {
                eprintln!("{error:#}");
            }
            this.flush_inactive_terminal_sessions(cx);
            this.shutdown_terminals(cx);
            async {}
        })
        .detach();
        let weak = cx.weak_entity();
        window
            .observe_window_appearance(move |window, cx| {
                _ = weak.update(cx, |this, cx| {
                    if this.config.current().appearance.theme == ThemePreference::System {
                        this.apply_appearance(window, cx);
                    }
                });
            })
            .detach();
        let config = config_watch::subscribe(config, window, cx);
        let messages =
            toast::Messages::attach(config.current().notifications.do_not_disturb, window, cx);
        ui_scale::apply(config.current().appearance.ui_scale_percent, window, cx);
        let editor_font = Self::configured_editor_font(config.current(), cx);
        let terminal_font = Self::configured_terminal_font(config.current(), cx);
        let startup_lsp = config.current().lsp.clone();
        let ai = store.ai(&config);
        let vim_key_interceptor = Self::intercept_vim_keys(window, cx);
        let mut workspace = Self {
            ai,
            locator: locator::Locator::new(),
            repository_ui: RepositoryUi::new(repository_mode.then_some(store.as_ref()), window, cx),
            terminals: terminal::Terminals::new(repository_mode.then_some(store.as_ref())),
            store,
            config,
            vim: Default::default(),
            _vim_key_interceptor: vim_key_interceptor,
            settings: None,
            messages,
            startup_lsp,
            lsp_window: window.window_handle(),
            editor_font,
            terminal_font,
            repository: None,
            repository_snapshot: None,
            recent_ssh_repositories: VecDeque::new(),
            tree_status_task: Task::ready(()),
            tree_load_pending: BTreeSet::new(),
            tree_reveal: None,
            tree_operation_reveal: None,
            tree_selected: None,
            docs_tree_task: Task::ready(()),
            docs_tree_reveal: None,
            docs_tree_seeded: false,
            docs_scan_pending: false,
            docs_tree_complete: false,
            recent_docs: VecDeque::new(),
            repository_watch_pending: false,
            docs_tree_loading: false,
            docs_tree_dirty: true,
            workspace_refresh: Task::ready(()),
            workspace_refresh_pending: Default::default(),
            workspace_refreshing: false,
            tree_status: Rc::default(),
            tree_edit: None,
            tree_busy: false,
            tree_focus: cx.focus_handle(),
            tree_keyboard_path: PathBuf::new(),
            tree_drop_target: None,
            tree_clipboard: None,
            system_files: Default::default(),
            standalone,
            standalone_home: standalone
                .then(dirs::home_dir)
                .flatten()
                .filter(|home| home.is_absolute())
                .map(|home| home.canonicalize().unwrap_or(home)),
            untitled_titles: HashMap::new(),
            untitled_destinations: HashMap::new(),
            standalone_watched_dirs: BTreeSet::new(),
            language_picker: language_picker::LanguagePicker::new(cx),
            editor_diagnostics: editor_diagnostics::EditorDiagnostics::new(cx),
            #[cfg(not(target_os = "macos"))]
            app_menu: app_menu::InlineAppMenu::new(cx),
            docs_tree_width: px(240.),
            editor_tree_width: px(240.),
            outline_width: px(195.),
            outline_visibility: None,
            language_servers: HashMap::new(),
            worktree_language: WorktreeLanguageState::default(),
            lsp_panel: None,
            language_action_groups: BTreeMap::new(),
            language_rename: Task::ready(()),
            language_format: Task::ready(()),
            expanded: BTreeSet::new(),
            rows: Rc::default(),
            tree_scroll: UniformListScrollHandle::new(),
            tree_horizontal: Default::default(),
            tree_motion: Default::default(),
            tabs: TabSession::default(),
            source_caret: None,
            source_click: None,
            files: HashMap::new(),
            large_files: HashMap::new(),
            file_information_focus: cx.focus_handle(),
            file_information: HashMap::new(),
            file_formats: Rc::default(),
            file_probes: Default::default(),
            markdown_titles: Default::default(),
            tab_scroll: ScrollHandle::new(),
            tab_viewport_width: px(0.),
            tabs_overflow: false,
            open_files_list: false,
            open_files_scroll: UniformListScrollHandle::new(),
            close_queue: VecDeque::new(),
            confirming_close: false,
            after_tab_close: None,
            view: view.unwrap_or_default(),
            git: None,
            git_edit: HashSet::new(),
            git_history: Default::default(),
            commit_markers: Default::default(),
            git_watch: Task::ready(()),
            conflict_session: None,
            conflict_data: HashMap::new(),
            conflict_data_loading: HashSet::new(),
            conflict_session_gen: 0,
            conflict_session_task: Task::ready(()),
            conflict_busy: false,
            special_conflict_previews: HashMap::new(),
            conflict_status: Default::default(),
            conflict_status_open: false,
            docs_tree: Rc::default(),
            docs_expanded: BTreeSet::new(),
            doc: None,
            doc_loading: None,
            doc_open_failed: false,
            doc_reload_warning: None,
            doc_task: Task::ready(()),
            doc_sync: Task::ready(()),
            doc_refresh_after_open: None,
            open_documents_list: false,
            open_documents_scroll: UniformListScrollHandle::new(),
            document_list_selection: 0,
            document_list_trigger: cx.focus_handle(),
            document_list_focus: cx.focus_handle(),
            focus,
            file_task: Task::ready(()),
            image_preview: None,
            image_preview_focus: cx.focus_handle(),
            image_viewer_focus: cx.focus_handle(),
            image_preview_return_focus: None,
            images: HashMap::new(),
            editor_previews: EditorPreviews::default(),
            document_translation: Default::default(),
            audio_preview: audio_preview::AudioPreview::default(),
            review_loads: HashMap::new(),
            saving: BTreeSet::new(),
            connection_watch: Task::ready(()),
            worktree_watch: Task::ready(()),
            repository_watch: Task::ready(()),
            repository_watch_active: false,
            loading_file: None,
            visible_editor: None,
            draft_task: Task::ready(()),
            session: WorktreeSession::default(),
            session_write: Arc::default(),
            session_revision: 0,
            startup_view: view,
            saved_window: None,
            pending_window: None,
            window_write: Task::ready(()),
        };
        workspace.apply_appearance(window, cx);
        let mut mode = cx.theme().mode;
        cx.observe_global::<Theme>(move |workspace, cx| {
            let next = cx.theme().mode;
            if mode != next {
                mode = next;
                workspace.refresh_expanded_editor_hunks(cx);
                workspace.sync_all_conflict_decorations(cx);
            }
        })
        .detach();
        workspace.start_session_writer(cx);
        workspace.observe_window_geometry(window, cx);
        cx.observe_window_activation(window, |this, window, cx| {
            this.refresh_active_selection_highlight(window, cx);
            if !window.is_window_active() {
                app_coordinator::AppCoordinator::mark_inactive(window.window_handle(), cx);
                #[cfg(not(target_os = "macos"))]
                this.close_inline_menu_bar(false, window, cx);
                this.cancel_vim_keys(cx);
            }
            if window.is_window_active() {
                app_coordinator::AppCoordinator::mark_active(window.window_handle(), cx);
                if this.repository_watch_active {
                    this.sync_document_paths(this.files.keys().cloned().collect(), window, cx);
                    this.refresh_selected_document(window, cx);
                } else {
                    this.rescan_workspace(window, cx);
                }
            }
        })
        .detach();
        if workspace.standalone {
            workspace.watch_repository(window, cx);
        }
        workspace
    }

    pub fn restore_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store.location() {
            Ok(Some(location)) => self.open_recent_repository(location.root, window, cx),
            Ok(None) => self.show_repository_start(window, cx),
            Err(error) => {
                eprintln!("{error:#}");
                self.show_repository_start(window, cx);
            }
        }
    }

    fn open_recent_repository(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.repository_ui.close_path_completions();
        self.open_repository_inner(
            Location { root, file: None },
            None,
            RepositoryOpen::Remembered,
            window,
            cx,
        );
    }

    pub fn open_repository(
        &mut self,
        location: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_at_directory(location, None, RepositoryOpen::Direct, window, cx);
    }

    fn open_repository_at_directory(
        &mut self,
        location: Location,
        directory: Option<PathBuf>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_with_directory(location, directory, None, open, window, cx);
    }

    fn open_repository_with_ssh(
        &mut self,
        location: Location,
        ssh: Option<crate::remote::SshSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = if self.start_page_available() {
            RepositoryOpen::Start { remembered: false }
        } else {
            RepositoryOpen::Direct
        };
        self.open_repository_inner(location, ssh, open, window, cx);
    }

    fn open_repository_inner(
        &mut self,
        location: Location,
        ssh: Option<crate::remote::SshSession>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_with_directory(location, None, ssh, open, window, cx);
    }

    fn open_repository_with_directory(
        &mut self,
        mut location: Location,
        directory: Option<PathBuf>,
        ssh: Option<crate::remote::SshSession>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.confirming_close || self.repository_ui.opening.is_some() || !self.saving.is_empty()
        {
            return;
        }
        let from_start = matches!(open, RepositoryOpen::Start { .. });
        if from_start && self.focus_open_start_repository(&location.root, window, cx) {
            return;
        }
        if self.repository.as_ref().is_some_and(|repo| {
            repo.root != location.root || (repo.ssh.is_none() && location.file.is_some())
        }) {
            let dirty = self.dirty_untitled_tabs();
            if !dirty.is_empty() {
                self.after_tab_close = Some(AfterTabClose::Repository {
                    location,
                    directory,
                    ssh,
                    open,
                });
                self.close_tabs(dirty, window, cx);
                return;
            }
        }
        self.cancel_tree_operation_reveal();
        self.repository_ui.error = None;
        self.repository_ui.menu_error = None;
        let from_menu = self.repository_ui.menu_open;
        let from_locator = matches!(open, RepositoryOpen::Locator { .. });
        let remembered = matches!(
            open,
            RepositoryOpen::Remembered
                | RepositoryOpen::Start { remembered: true }
                | RepositoryOpen::Locator { remembered: true }
        );
        self.audio_preview.stop();
        self.repository_ui.opening = Some(location.root.clone());
        let store = self.store.clone();
        let current = self.repository.clone();
        let cached = self
            .recent_ssh_repositories
            .iter()
            .find(|repo| repo.root == location.root)
            .cloned();
        let cached_docs: BTreeSet<_> = self
            .recent_docs
            .iter()
            .map(|cached| (cached.root.clone(), cached.key.clone()))
            .collect();
        let startup_view = self.startup_view;
        let view = self.view;
        let lsp = self.startup_lsp.clone();
        let opening_store = store.clone();
        let opening_current = current.clone();
        let file = location.file.take();
        let has_file = file.is_some();
        let task = cx.background_spawn(async move {
            let mut resolved = false;
            if remembered
                && crate::remote::SshTarget::parse(&location.root)?.is_none()
                && let Some(root) = opening_store.resolve_saved_worktree(&location.root)?
            {
                resolved = root != location.root;
                location.root = root;
            }
            let mut restore_view = resolved || open == RepositoryOpen::Recovery;
            if let Some(repo) =
                cached.filter(|repo| repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none()))
            {
                let available = repo.worktree_state.clone().is_none_or(|mut state| {
                    opening_store
                        .check_worktree_location(&mut state, repo.ssh.as_ref())
                        .is_ok_and(|replacement| replacement.is_none())
                });
                if available {
                    let session = opening_store.session_for_open(&repo)?;
                    if repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none()) {
                        return Ok(Some(((*repo).clone(), Some(session), None, restore_view)));
                    }
                }
            }

            let mut repo = if let Some(target) = crate::remote::SshTarget::parse(&location.root)? {
                let mut path = target.path.clone();
                let ssh = match ssh {
                    Some(ssh)
                        if ssh.target().authority() == target.authority()
                            && ssh.failure().is_none() =>
                    {
                        ssh
                    }
                    _ => crate::remote::SshSession::connect(target)?,
                };
                if remembered
                    && let Some(replacement) =
                        opening_store.resolve_saved_ssh_worktree(&location.root, &ssh)?
                {
                    restore_view |= replacement != path;
                    path = replacement;
                }
                Repository::open_ssh(ssh, path)?
            } else {
                Repository::open(&location.root)?
            };
            let archived = match opening_store.bind_worktree(&mut repo) {
                Ok(archived) => archived,
                Err(error) => {
                    eprintln!("Could not identify worktree: {error:#}");
                    None
                }
            };
            if open == RepositoryOpen::Recovery
                && opening_current.as_ref().is_none_or(|current| {
                    current.common_dir != repo.common_dir
                        || (repo.worktree_state.is_some() && !current.same_worktree(&repo))
                })
            {
                anyhow::bail!(t!(
                    "repository.directory_not_found",
                    path = crate::paths::display(&repo.root)
                ));
            }
            if open != RepositoryOpen::Recovery
                && !has_file
                && repo.ssh.is_none()
                && opening_current.as_ref().is_some_and(|current| {
                    current.root == repo.root && current.same_worktree(&repo)
                })
            {
                return Ok::<_, anyhow::Error>(None);
            }
            Ok(Some((repo, None, archived, restore_view)))
        });
        self.repository_ui.open_task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some((mut repo, cached_session, archived, mut restore_view)) = task.await?
                else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let mut inherited = false;
                if let Some(archived) = archived {
                    let prompt = this.update_in(cx, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Info,
                            &t!("repository.restore_worktree_title"),
                            Some(&t!(
                                "repository.restore_worktree_detail",
                                path = crate::paths::display(&archived.root)
                            )),
                            &[
                                PromptButton::new(t!("repository.open_fresh_worktree")),
                                PromptButton::new(t!("repository.restore_worktree")),
                            ],
                            cx,
                        )
                    })?;
                    if prompt.await.ok() == Some(1) {
                        repo.worktree_state.as_mut().unwrap().inherit(archived);
                        inherited = true;
                        restore_view = true;
                    }
                }
                let reused = cached_session.is_some();
                cx.background_spawn(async move {
                    repo.language_resources();
                    let (baseline, mut session) = match cached_session {
                        Some(session) => session,
                        None => store.session_for_open(&repo)?,
                    };
                    if inherited {
                        // A recreated checkout may contain different language server commands.
                        session.worktree_lsp_trusted = false;
                    }
                    if lsp.enabled
                        && session.worktree_lsp_trusted
                        && let Ok(config) = language_service::read_worktree_lsp(&repo, &lsp)
                    {
                        *repo.worktree_lsp.write().unwrap() = Arc::new(config);
                    }
                    let target_view = startup_view.unwrap_or_else(|| {
                        if file.is_some() {
                            WorkspaceView::Editor
                        } else if !restore_view
                            && current
                                .as_ref()
                                .is_some_and(|current| current.common_dir == repo.common_dir)
                        {
                            view
                        } else {
                            session.view.unwrap_or_default()
                        }
                    });
                    let docs = (target_view == WorkspaceView::Docs
                        && (inherited
                            || !cached_docs
                                .contains(&(repo.root.clone(), repo.checkout_key().to_vec())))
                        && repo.supports_document_batches())
                    .then(|| {
                        repo.fast_document_paths()
                            .ok()
                            .map(DocumentTree::from_fast_paths)
                    })
                    .flatten();
                    Ok(Some((
                        repo,
                        baseline,
                        session,
                        file,
                        docs,
                        reused,
                        restore_view,
                    )))
                })
                .await
            }
            .await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.repository_ui.opening = None;
                let result = result.and_then(|target| {
                    if let Some((repo, baseline, mut session, file, docs, reused, restore_view)) =
                        target
                    {
                        if from_start && this.focus_open_start_repository(&repo.root, window, cx) {
                            return Ok(());
                        }
                        this.flush_drafts(cx)?;
                        this.flush_session(cx)?;
                        this.set_worktree_session_baseline(&repo, baseline);
                        if this.repository.as_ref().is_some_and(|current| {
                            current.root != repo.root && current.same_worktree(&repo)
                        }) {
                            session = this.session.clone();
                            this.store.restore_session_tabs(&repo, &mut session)?;
                        }
                        if this.repository.as_ref().is_some_and(|current| {
                            current.ssh.is_some()
                                && current.root == repo.root
                                && current.storage_key() == repo.storage_key()
                        }) {
                            this.reconnect_repository(repo, window, cx);
                            if let Some(path) = file {
                                if this.view == WorkspaceView::Docs {
                                    this.open_doc(path, None, window, cx);
                                } else if this.view == WorkspaceView::Editor {
                                    this.open_file(path, false, window, cx);
                                }
                            }
                        } else {
                            if restore_view
                                && this.startup_view.is_none()
                                && file.is_none()
                                && directory.is_none()
                            {
                                this.startup_view = Some(session.view.unwrap_or_default());
                            }
                            let draft = if open == RepositoryOpen::Cli
                                && let Some(path) = &file
                            {
                                this.cli_repository_draft(&repo, path)?
                            } else {
                                None
                            };
                            this.apply_repository_at_directory(
                                repo, session, file, directory, docs, draft, window, cx,
                            );
                            if reused && this.view != WorkspaceView::Docs {
                                this.rescan_workspace(window, cx);
                            }
                        }
                        this.flush_session(cx)?;
                        if let Some(repo) = &this.repository {
                            this.store.remember_repository(repo)?;
                            this.repository_ui.record_open(repo);
                            app_coordinator::AppCoordinator::update_window_metadata(
                                window.window_handle(),
                                false,
                                crate::repository::project_name(&repo.root, &repo.common_dir),
                                Some(repo.root.clone()),
                                cx,
                            );
                            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
                        }
                    } else {
                        if let Some(repo) = &this.repository
                            && !this.repository_ui.has_recent(repo)
                        {
                            this.store.remember_repository(repo)?;
                            this.repository_ui.record_open(repo);
                            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
                        }
                        this.dismiss_repository_picker(window, cx);
                        this.repository_ui.menu_open = false;
                        if from_locator && this.project_locator_active() {
                            this.close_locator(true, window, cx);
                        }
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    if from_locator {
                        this.locator_project_open_failed(error, window, cx);
                    } else if from_menu {
                        this.repository_ui.menu_error = Some(format!("{error:#}"));
                    } else {
                        this.repository_ui.error = Some(format!("{error:#}"));
                    }
                    if this.repository.is_none() {
                        this.show_repository_start(window, cx);
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn watch_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.worktree_watch = Task::ready(());
        if let Some(repo) = self.repository.clone()
            && let Some(mut state) = repo.worktree_state.clone()
        {
            let store = self.store.clone();
            self.worktree_watch = cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let store = store.clone();
                    let ssh = repo.ssh.clone();
                    let (updated, replacement) = cx
                        .background_spawn(async move {
                            let replacement = store
                                .check_worktree_location(&mut state, ssh.as_ref())
                                .ok()
                                .flatten();
                            (state, replacement)
                        })
                        .await;
                    state = updated;
                    let Some(root) = replacement else { continue };
                    if this
                        .update_in(cx, |this, window, cx| {
                            if this
                                .repository
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, &repo))
                            {
                                this.open_repository_inner(
                                    Location { root, file: None },
                                    None,
                                    RepositoryOpen::Recovery,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    }

    fn watch_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.worktree_language = WorktreeLanguageState::default();
        self.refresh_worktree_language(window, cx);
        self.connection_watch = Task::ready(());
        if self.view == WorkspaceView::Docs {
            self.repository_watch = Task::ready(());
            self.repository_watch_active = false;
            self.repository_watch_pending = true;
        } else {
            self.repository_watch_pending = false;
            self.watch_repository(window, cx);
        }
        self.watch_worktree(window, cx);
        let ssh = self.repository.as_ref().and_then(|repo| repo.ssh.clone());
        if ssh.is_none() && self.recent_ssh_repositories.is_empty() {
            return;
        }
        self.connection_watch = cx.spawn_in(window, async move |this, cx| {
            let mut ssh = ssh;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let error = ssh.as_ref().and_then(|ssh| ssh.failure());
                if error.is_some() {
                    ssh = None;
                }
                let keep_watching = this.update_in(cx, |this, window, cx| {
                    let count = this.recent_ssh_repositories.len();
                    this.recent_ssh_repositories.retain(|repo| {
                        repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none())
                    });
                    if count != this.recent_ssh_repositories.len() {
                        cx.notify();
                    }
                    if let Some(error) = error {
                        this.language_servers.retain(|key, _| !key.is_remote());
                        let paths = this
                            .files
                            .keys()
                            .filter(|path| !path.is_absolute())
                            .cloned()
                            .collect::<Vec<_>>();
                        for path in paths {
                            this.connect_file_to_language_service(&path, cx);
                        }
                        let message = t!("workspace.ssh_disconnected_detail", error = error);
                        if this.view == WorkspaceView::Docs {
                            toast::warning(window, cx, message);
                        } else {
                            toast::error(window, cx, message);
                        }
                        cx.notify();
                    }
                    ssh.is_some() || !this.recent_ssh_repositories.is_empty()
                });
                if !keep_watching.unwrap_or(false) {
                    break;
                }
            }
        });
    }

    fn reconnect_repository(
        &mut self,
        repo: Repository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_locator(window, cx);
        self.cancel_locator_warm();
        self.tree_scroll = UniformListScrollHandle::new();
        self.tree_horizontal = Default::default();
        self.cancel_file_open();
        self.audio_preview.stop();
        self.dismiss_repository_picker(window, cx);
        self.repository_ui.menu_open = false;
        self.repository_ui.reset_worktrees();
        self.cancel_document_open(window, cx);
        self.pause_document_images(false, cx);
        self.doc_open_failed = false;
        self.doc_reload_warning = None;
        self.open_documents_list = false;
        self.reset_workspace_tree(cx);
        self.seed_markdown_titles_from_session();
        if !self.session.worktree_lsp_trusted {
            *repo.worktree_lsp.write().unwrap() = Arc::default();
        }
        self.repository = Some(Arc::new(repo));
        self.refresh_worktrees(cx);
        self.git = None;
        self.git_edit.clear();
        self.git_history.busy = false;
        self.git_watch = Task::ready(());
        self.language_servers.retain(|key, _| !key.is_remote());
        self.rebuild_tree();
        self.watch_connection(window, cx);
        self.load_docs_tree(window, cx);
        if self.view == WorkspaceView::Editor {
            self.load_expanded_tree_directories(window, cx);
        }
        self.reveal_file_in_tree(window, cx);
        let paths = self
            .files
            .keys()
            .filter(|path| !path.is_absolute())
            .cloned()
            .collect::<Vec<_>>();
        let images: Vec<_> = self
            .images
            .keys()
            .filter(|path| !path.is_absolute())
            .cloned()
            .collect();
        for path in images {
            self.load_image_tab(path, window, cx);
        }
        self.sync_document_paths(paths.clone(), window, cx);
        for path in paths {
            self.resolve_file_language_service(&path, cx);
        }
        if self.view == WorkspaceView::Git {
            self.open_git_panel(window, cx);
        } else if self.view == WorkspaceView::Docs {
            if let Some(path) = self
                .doc
                .as_ref()
                .map(|doc| doc.read(cx).path.clone())
                .or_else(|| self.session.document.clone())
                .or_else(|| self.initial_document())
            {
                self.open_doc(path, None, window, cx);
            }
        } else {
            self.restore_active_file(window, cx);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn apply_repository(
        &mut self,
        repo: Repository,
        session: WorktreeSession,
        file: Option<PathBuf>,
        prepared_docs: Option<DocumentTree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_repository_at_directory(
            repo,
            session,
            file,
            None,
            prepared_docs,
            None,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_repository_at_directory(
        &mut self,
        repo: Repository,
        mut session: WorktreeSession,
        file: Option<PathBuf>,
        directory: Option<PathBuf>,
        prepared_docs: Option<DocumentTree>,
        draft: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cache_docs(cx);
        let cached_docs = self
            .recent_docs
            .iter()
            .position(|cached| cached.root == repo.root && cached.key == repo.checkout_key())
            .and_then(|index| self.recent_docs.remove(index));
        self.tree_status_task = Task::ready(());
        self.recent_ssh_repositories
            .retain(|cached| cached.root != repo.root);
        let previous = self
            .repository_snapshot
            .take()
            .or_else(|| self.repository.clone());
        if let Some(previous) = previous.filter(|previous| {
            previous.root != repo.root
                && !previous.same_worktree(&repo)
                && previous
                    .ssh
                    .as_ref()
                    .is_some_and(|ssh| ssh.failure().is_none())
        }) {
            self.recent_ssh_repositories.push_front(previous);
            self.recent_ssh_repositories
                .truncate(RECENT_REPOSITORY_LIMIT);
        }
        self.dismiss_locator(window, cx);
        self.cancel_locator_warm();
        self.tree_scroll = UniformListScrollHandle::new();
        self.tree_horizontal = Default::default();
        self.cancel_file_open();
        self.dismiss_repository_picker(window, cx);
        self.repository_ui.menu_open = false;
        self.repository_ui.reset_worktrees();
        let startup_view = self.startup_view.take();
        if draft.is_some() {
            self.view = WorkspaceView::Editor;
        } else if let Some(view) = startup_view {
            self.view = view;
        } else if file.is_some() || directory.is_some() {
            self.view = WorkspaceView::Editor;
        } else if self
            .repository
            .as_ref()
            .is_none_or(|current| current.common_dir != repo.common_dir)
        {
            self.view = session.view.unwrap_or_default();
        }
        if self
            .repository
            .as_ref()
            .is_some_and(|current| current.same_worktree(&repo))
        {
            // The target session was read before flushing the current UI state.
            session.commit_draft = self.session.commit_draft.take();
            session.panels = self.session.panels;
            session.editor_tree_expanded.clone_from(&self.expanded);
            session.docs_tree_expanded.clone_from(&self.docs_expanded);
            session.worktree_lsp_trusted = self.session.worktree_lsp_trusted;
            session.source_history = std::mem::take(&mut self.session.source_history);
            session.file_wraps = std::mem::take(&mut self.session.file_wraps);
            session.editor_previews = std::mem::take(&mut self.session.editor_previews);
            session.editor_markdown_split = self.session.editor_markdown_split;
            session.editor_svg_split = self.session.editor_svg_split;
        }
        session.source_history.normalize();
        self.source_caret = None;
        self.source_click = None;
        self.tabs = session.tabs.clone();
        self.session = session;
        self.restore_panel_preferences();
        self.session_revision += 1;
        self.files.clear();
        self.large_files.clear();
        self.untitled_titles.clear();
        self.untitled_destinations.clear();
        self.file_information.clear();
        self.file_formats = Rc::default();
        self.file_probes = Default::default();
        self.language_action_groups.clear();
        self.git_history = Default::default();
        self.language_rename = Task::ready(());
        self.language_format = Task::ready(());
        self.image_preview = None;
        self.image_preview_return_focus = None;
        for (_, mut image) in self.images.drain() {
            image.release(window);
        }
        self.editor_previews = EditorPreviews::default();
        self.document_translation = Default::default();
        self.audio_preview.stop();
        self.review_loads.clear();
        self.language_servers.clear();
        self.lsp_panel = None;
        self.tab_scroll = ScrollHandle::new();
        self.tab_viewport_width = px(0.);
        self.tabs_overflow = false;
        self.open_files_list = false;
        self.open_files_scroll = UniformListScrollHandle::new();
        self.close_queue.clear();
        self.expanded.clone_from(&self.session.editor_tree_expanded);
        self.git = None;
        self.git_edit.clear();
        self.git_watch = Task::ready(());
        self.conflict_session = None;
        self.conflict_data.clear();
        self.conflict_data_loading.clear();
        self.conflict_session_gen = self.conflict_session_gen.wrapping_add(1);
        self.conflict_session_task = Task::ready(());
        self.conflict_busy = false;
        self.special_conflict_previews.clear();
        self.conflict_status.clear();
        self.conflict_status_open = false;
        self.doc = None;
        self.cancel_document_open(window, cx);
        self.doc_open_failed = false;
        self.doc_reload_warning = None;
        self.open_documents_list = false;
        self.open_documents_scroll = UniformListScrollHandle::new();
        self.docs_expanded
            .clone_from(&self.session.docs_tree_expanded);
        self.focus.focus(window, cx);
        let title = if let Some(ssh) = &repo.ssh {
            format!("{} · {} · Stroll", repo.name, ssh.target().authority())
        } else {
            format!("{} · Stroll", repo.name)
        };
        window.set_window_title(&title);
        self.reset_workspace_tree(cx);
        self.seed_markdown_titles_from_session();
        if let Some(cached) = cached_docs {
            self.docs_tree = cached.tree;
            self.docs_tree_seeded = true;
            self.docs_tree_complete = cached.complete;
            if self.view == WorkspaceView::Docs {
                self.doc = cached.reader.filter(|reader| {
                    self.session.document.as_deref() == Some(&reader.read(cx).path)
                });
                if let Some(reader) = &self.doc {
                    reader.update(cx, |reader, cx| {
                        reader.set_typography(self.config.current().docs, cx);
                        reader.set_outline_layout(
                            self.outline_width,
                            self.outline_visibility,
                            false,
                        );
                    });
                }
                self.tree_scroll = cached.scroll;
            }
        } else if let Some(tree) = prepared_docs {
            self.docs_tree = Rc::new(tree);
            self.docs_tree_seeded = true;
        }
        if !self.session.worktree_lsp_trusted {
            *repo.worktree_lsp.write().unwrap() = Arc::default();
        }
        self.terminal_view_changed();
        self.repository = Some(Arc::new(repo));
        self.refresh_conflict_session(window, cx);
        self.refresh_worktrees(cx);
        self.restore_terminals(window, cx);
        self.watch_connection(window, cx);
        self.rebuild_tree();
        match self.view {
            WorkspaceView::Docs => {
                if let Some(path) = file
                    .or_else(|| self.session.document.clone())
                    .or_else(|| self.initial_document())
                {
                    self.open_doc(path, None, window, cx);
                }
                self.load_docs_tree(window, cx);
                self.focus_document_content(window, cx);
            }
            WorkspaceView::Git => self.open_git_panel(window, cx),
            WorkspaceView::Editor => {
                self.load_expanded_tree_directories(window, cx);
                if let Some(destination) = draft {
                    let key = self.named_draft(destination, window, cx);
                    self.request_file(key, FileOpen::Startup, window, cx);
                } else if let Some(file) = file {
                    self.request_file(file, FileOpen::Startup, window, cx);
                } else if let Some(directory) = directory {
                    self.restore_active_file_preserving_tree(window, cx);
                    self.reveal_in_file_tree(directory, true, true, true, window, cx);
                } else {
                    self.restore_active_file(window, cx);
                }
            }
        }
        self.schedule_locator_prewarm(window, cx);
    }

    fn rebuild_tree(&mut self) {
        fn visit<'a>(
            children_of: &impl Fn(&Path) -> Option<&'a [Entry]>,
            path: &Path,
            depth: usize,
            ignored_ancestor: bool,
            continuing_guides: u16,
            parent: Option<usize>,
            expanded: &BTreeSet<PathBuf>,
            rows: &mut Vec<TreeRow>,
        ) {
            if let Some(children) = children_of(path) {
                for (index, entry) in children.iter().enumerate() {
                    let guides = file_tree::TreeGuides::new(
                        continuing_guides,
                        depth,
                        index + 1 == children.len(),
                    );
                    let open = entry.directory && expanded.contains(&entry.path);
                    let row = rows.len();
                    rows.push(TreeRow {
                        entry: entry.clone(),
                        depth,
                        parent,
                        subtree_end: row + 1,
                        expanded: open,
                        dimmed: entry.ignored && !ignored_ancestor,
                        guides,
                    });
                    if open {
                        visit(
                            children_of,
                            &entry.path,
                            depth + 1,
                            ignored_ancestor || entry.ignored,
                            guides.continuing(),
                            Some(row),
                            expanded,
                            rows,
                        );
                        rows[row].subtree_end = rows.len();
                    }
                }
            }
        }
        let mut rows = Vec::new();
        if self.view == WorkspaceView::Docs {
            visit(
                &|path| self.docs_tree.children.get(path).map(Vec::as_slice),
                Path::new(""),
                0,
                false,
                0,
                None,
                &self.docs_expanded,
                &mut rows,
            );
        } else if let Some(repo) = self
            .repository_snapshot
            .as_ref()
            .or(self.repository.as_ref())
        {
            visit(
                &|path| repo.children.get(path).map(Vec::as_slice),
                Path::new(""),
                0,
                false,
                0,
                None,
                &self.expanded,
                &mut rows,
            );
        }
        self.rows = Rc::new(rows);
    }

    fn tree_click(
        &mut self,
        entry: Entry,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Docs
            || (self.view == WorkspaceView::Editor
                && (entry.directory || entry.symlink || !audio_preview::is_audio(&entry.path)))
        {
            if event.click_count() < 2 {
                self.focus_tree(entry.path.clone(), window, cx);
            } else if self.tree_focus.is_focused(window) {
                self.focus.focus(window, cx);
            }
        }
        if entry.directory {
            self.toggle_tree_directory(entry.path, window, cx);
        } else if entry.symlink {
        } else if self.view == WorkspaceView::Editor && audio_preview::is_audio(&entry.path) {
            if event.click_count() < 2 {
                self.preview_audio(entry.path, window, cx);
            }
        } else if self.view == WorkspaceView::Docs {
            self.navigate_document(entry.path, None, window, cx);
        } else {
            self.open_file(entry.path, preview_click(event), window, cx);
        }
    }

    fn toggle_tree_directory(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_motion.get_mut().start();
        let expanded = if self.view == WorkspaceView::Docs {
            &mut self.docs_expanded
        } else {
            &mut self.expanded
        };
        if !expanded.remove(&path) {
            expanded.insert(path.clone());
            if self.view == WorkspaceView::Editor {
                self.load_expanded_tree_directories(window, cx);
            }
        } else {
            let reveal = if self.view == WorkspaceView::Docs {
                &mut self.docs_tree_reveal
            } else {
                &mut self.tree_reveal
            };
            if reveal
                .as_ref()
                .is_some_and(|reveal| reveal.starts_with(&path))
            {
                *reveal = None;
            }
        }
        self.rebuild_tree();
        if self
            .tree_edit
            .as_ref()
            .is_some_and(|edit| edit.row(&self.rows).is_none())
            && !self.tree_busy
        {
            self.finish_tree_edit(window, cx);
        }
        cx.notify();
    }

    fn switch_view(&mut self, view: WorkspaceView, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_view_to(view, None, window, cx);
    }

    fn switch_view_shortcut(
        &mut self,
        action: &SwitchWorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository.is_none()
            || self.repository_overlay_open()
            || window.has_active_dialog(cx)
        {
            return;
        }
        match action.0 {
            WorkspaceView::Git => self.switch_view(WorkspaceView::Git, window, cx),
            view => self.switch_view_from_topbar(view, window, cx),
        }
    }

    fn switch_view_from_topbar(
        &mut self,
        view: WorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.view;
        let from =
            (previous != view && previous != WorkspaceView::Git && self.repository.is_some())
                .then(|| self.topbar_location(cx));
        self.switch_view(view, window, cx);
        let Some(from) = from.filter(|_| self.view == view) else {
            return;
        };
        if view == WorkspaceView::Docs {
            if let Some(pending) = &mut self.doc_loading {
                pending.navigation = Some(DocumentNavigation::Record(Some(from)));
                return;
            }
            if let Some(reader) = &self.doc
                && let Some(position) = self.session.documents.get(&reader.read(cx).path).copied()
            {
                reader.update(cx, |reader, cx| {
                    reader.restore_position(Some(position));
                    cx.notify();
                });
            }
            if self.doc.is_none() && self.doc_open_failed {
                return;
            }
        } else if let Some((_, FileOpen::Restore { from: pending, .. })) = &mut self.loading_file {
            *pending = Some(from);
            return;
        }
        self.record_navigation(Some(from), self.topbar_location(cx));
    }

    fn switch_view_to(
        &mut self,
        view: WorkspaceView,
        document: Option<(PathBuf, Option<Task<Result<docs::PreparedDocument>>>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view_with_tree_target(view, document, None, true, window, cx);
    }

    fn switch_view_with_tree_target(
        &mut self,
        view: WorkspaceView,
        document: Option<(PathBuf, Option<Task<Result<docs::PreparedDocument>>>)>,
        tree_target: Option<PathBuf>,
        restore_editor_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == view || self.confirming_close {
            return;
        }
        if self.repository_ui.picker_open || self.repository_ui.opening.is_some() {
            return;
        }
        self.cancel_vim_keys(cx);
        self.cancel_editor_preview_history();
        self.vim.forget_tree_origin();
        self.close_locator(false, window, cx);
        self.repository_ui.menu_open = false;
        self.language_rename = Task::ready(());
        self.language_format = Task::ready(());
        if let Some(file) = self.active_file() {
            file.editor.update(cx, |editor, cx| {
                editor.cancel_scroll_navigation();
                editor.dismiss_lsp_overlays(cx);
            });
        }
        self.queue_drafts(window, cx);
        self.capture_session(cx);
        self.cancel_document_navigation(window, cx);
        self.cancel_file_open();
        self.tree_scroll = UniformListScrollHandle::new();
        self.tree_horizontal = Default::default();
        self.tree_operation_reveal = None;
        if view != WorkspaceView::Docs
            && let Some(doc) = &self.doc
        {
            doc.update(cx, |doc, cx| doc.release_online_images(cx));
        }
        self.finish_tree_edit(window, cx);
        self.terminal_view_changed();
        self.view = view;
        if self.standalone {
            app_menu::sync_app_menus(cx);
        }
        self.git_watch = Task::ready(());
        self.lsp_panel = None;
        self.open_files_list = false;
        self.open_documents_list = false;
        self.rebuild_tree();
        if view == WorkspaceView::Docs {
            self.load_docs_tree(window, cx);
            self.resume_document_tree_reveal(window, cx);
            if let Some((path, prepared)) = document {
                self.open_doc_at(path, None, None, prepared, window, cx);
            } else if self.doc.is_none() && self.doc_loading.is_none() && !self.doc_open_failed {
                let path = self
                    .session
                    .document
                    .clone()
                    .or_else(|| {
                        (self.session.open_documents.is_none())
                            .then(|| {
                                self.tabs
                                    .active()
                                    .filter(|path| docs::is_markdown(path))
                                    .map(Path::to_owned)
                            })
                            .flatten()
                    })
                    .or_else(|| self.initial_document());
                if let Some(path) = path {
                    self.open_doc(path, None, window, cx);
                }
            }
            if self.doc.is_some() && self.doc_loading.is_none() {
                self.refresh_selected_document(window, cx);
            }
            self.focus_document_content(window, cx);
        } else if view == WorkspaceView::Git {
            self.open_git_panel(window, cx);
        } else {
            self.focus.focus(window, cx);
            self.load_expanded_tree_directories(window, cx);
            if let Some(path) = tree_target {
                self.reveal_in_file_tree(path, false, false, true, window, cx);
                self.restore_active_file_preserving_tree(window, cx);
            } else if restore_editor_file {
                self.restore_active_file(window, cx);
            }
        }
        cx.notify();
    }

    fn open_git_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = &self.repository else {
            self.focus.focus(window, cx);
            return;
        };
        if let Some(panel) = &self.git {
            if !self.repository_watch_active {
                panel.update(cx, |panel, cx| panel.refresh_worktree(window, cx));
            }
        } else {
            let repo = repo.clone();
            let workspace = cx.weak_entity();
            let config = self.config.current().git;
            let gradient_title_bar = self.config.current().appearance.gradient_title_bar;
            let inlay_hints = self.config.current().editor.inlay_hints;
            let vim_mode = self.config.current().keyboard.vim_mode;
            self.git = Some(cx.new(|cx| {
                let mut panel = GitPanel::new(repo, workspace, config, &self.session, window, cx);
                panel.set_project_gradient(gradient_title_bar, cx);
                panel.set_inlay_hints_enabled(inlay_hints, window, cx);
                panel.set_diff_vim(vim_mode, cx);
                panel
            }));
        }
        if let Some(panel) = &self.git {
            panel.update(cx, |panel, cx| {
                panel.focus(window, cx);
                panel.schedule_snapshot_alignment(cx);
            });
        }
    }

    fn focus_document_content(&self, window: &mut Window, cx: &mut App) {
        if let Some(doc) = &self.doc {
            doc.update(cx, |doc, cx| doc.focus_content(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
    }

    fn open_doc(
        &mut self,
        path: PathBuf,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_doc_at(path, fragment, None, None, window, cx);
    }

    /// Opens a Markdown file in the document view without requiring it to be
    /// listed in the repository's document tree.
    fn open_markdown_in_docs(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !docs::is_markdown(&path) {
            return;
        }
        self.navigate_document(path, None, window, cx);
    }

    pub(crate) fn navigate_document(
        &mut self,
        path: PathBuf,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = match self.view {
            WorkspaceView::Docs => self.document_history_location(cx),
            WorkspaceView::Editor => self.source_location(cx),
            WorkspaceView::Git => None,
        };
        self.open_doc_request(
            path,
            fragment,
            None,
            None,
            Some(DocumentNavigation::Record(source)),
            window,
            cx,
        );
    }

    fn open_history_document(
        &mut self,
        path: PathBuf,
        index: usize,
        location: crate::session::DocumentLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_file_open();
        self.open_doc_request(
            path,
            None,
            None,
            None,
            Some(DocumentNavigation::Replay { index, location }),
            window,
            cx,
        );
    }

    fn pause_document_images(&self, pause: bool, cx: &App) {
        if let Some(doc) = &self.doc {
            doc.read(cx).pause_ssh_images(pause, cx);
        }
    }

    fn cancel_document_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.doc_loading.take().is_some() {
            self.doc_task = Task::ready(());
            toast::set_document_loading(false, window, cx);
        }
    }

    fn cancel_document_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .doc_loading
            .as_ref()
            .is_some_and(|open| open.navigation.is_some())
        {
            self.cancel_document_open(window, cx);
            self.pause_document_images(false, cx);
            cx.notify();
        }
    }

    fn finish_document_navigation(
        &mut self,
        navigation: DocumentNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let animate = self.view == WorkspaceView::Docs;
        self.switch_view(WorkspaceView::Docs, window, cx);
        if self.view != WorkspaceView::Docs {
            return;
        }
        match navigation {
            DocumentNavigation::Record(source) => self.record_document_navigation(source, cx),
            DocumentNavigation::Replay { index, location } => {
                if let Some(reader) = &self.doc {
                    reader.update(cx, |reader, cx| {
                        reader.replay_history_location(location, animate, cx)
                    });
                }
                self.complete_navigation_replay(index);
            }
        }
    }

    fn update_document_title(&mut self, path: &Path, title: Option<&str>) {
        if !path.is_absolute() {
            self.markdown_titles
                .set_known(path.to_owned(), title.map(str::to_owned));
        }
        if let Some(entry) = self
            .session
            .open_documents
            .as_mut()
            .and_then(|docs| docs.iter_mut().find(|entry| entry.path == path))
            && entry.title.as_deref() != title
        {
            entry.title = title.map(str::to_owned);
            self.session_revision += 1;
        }
    }

    fn open_doc_at(
        &mut self,
        path: PathBuf,
        fragment: Option<String>,
        position: Option<(std::ops::Range<usize>, [u8; 32])>,
        prepared: Option<Task<Result<docs::PreparedDocument>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_doc_request(path, fragment, position, prepared, None, window, cx);
    }

    fn open_doc_request(
        &mut self,
        path: PathBuf,
        fragment: Option<String>,
        position: Option<(std::ops::Range<usize>, [u8; 32])>,
        prepared: Option<Task<Result<docs::PreparedDocument>>>,
        navigation: Option<DocumentNavigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository_ui.opening.is_some()
            || (navigation.is_some() && (self.repository_overlay_open() || self.confirming_close))
            || (self.repository.is_none()
                && !(self.standalone && (path.is_absolute() || untitled::is_untitled(&path))))
        {
            return;
        }
        if matches!(self.loading_file, Some((_, FileOpen::DocumentLink { .. }))) {
            self.cancel_file_open();
        }
        if prepared.is_none() {
            if let Some(pending) = &mut self.doc_loading
                && pending.path == path
            {
                if navigation.is_some() || fragment.is_some() || position.is_some() {
                    pending.fragment = fragment;
                    pending.position = position;
                    pending.navigation = navigation;
                }
                return;
            }
            if let Some(doc) = self.doc.clone()
                && doc.read(cx).path == path
            {
                if navigation.is_some() && self.doc_loading.is_some() {
                    self.cancel_document_open(window, cx);
                    self.pause_document_images(false, cx);
                    cx.notify();
                }
                let animate = self.view == WorkspaceView::Docs;
                let found = fragment.as_ref().is_none_or(|fragment| {
                    let found = doc.update(cx, |doc, cx| {
                        doc.jump_to_fragment_with_motion(fragment, animate, cx)
                    });
                    if !found {
                        toast::warning(
                            window,
                            cx,
                            t!("docs.fragment_missing", fragment = fragment),
                        );
                    }
                    found
                });
                if let Some((range, fingerprint)) = position {
                    doc.update(cx, |doc, cx| {
                        doc.locate_source(range, fingerprint, animate, cx)
                    });
                }
                if found && let Some(navigation) = navigation {
                    let entering_docs = self.view != WorkspaceView::Docs;
                    self.finish_document_navigation(navigation, window, cx);
                    if entering_docs && !path.is_absolute() {
                        self.docs_tree_reveal = Some(repo_sync::TreeRevealTarget::active_tab(path));
                        self.resume_document_tree_reveal(window, cx);
                    }
                }
                return;
            }
        }
        self.cancel_document_open(window, cx);
        let repo = self.repository.clone();
        let standalone = self.standalone;
        let local_text = self.local_document_text(&path);
        let store = self.store.clone();
        self.capture_document_position(cx);
        let saved_position = self.session.documents.get(&path).copied();
        self.pause_document_images(true, cx);
        if navigation.is_none() {
            if self.view == WorkspaceView::Docs
                && self
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).content_focused(window, cx))
            {
                self.focus.focus(window, cx);
            }
            self.session.select_document(&path);
            self.session_revision += 1;
            self.doc = None;
            self.doc_reload_warning = None;
        }
        self.doc_open_failed = false;
        let root = repo.as_ref().map_or_else(
            || path.parent().unwrap_or(Path::new("")).to_owned(),
            |repo| repo.root.clone(),
        );
        let mut load = prepared.unwrap_or_else(|| {
            let path = path.clone();
            cx.background_spawn(async move {
                Self::prepare_document(repo.as_deref(), &path, &store, local_text)
            })
        });
        self.doc_sync = Task::ready(());
        self.doc_refresh_after_open = None;
        self.doc_loading = Some(DocumentOpen {
            navigation,
            path,
            fragment,
            position,
        });
        let mut progress_delay = cx.background_executor().timer(Duration::from_millis(200));
        self.doc_task = cx.spawn_in(window, async move |this, cx| {
            let ready = poll_fn(|cx| match Pin::new(&mut load).poll(cx) {
                Poll::Ready(result) => Poll::Ready(Some(result)),
                Poll::Pending => Pin::new(&mut progress_delay).poll(cx).map(|()| None),
            })
            .await;
            let result = if let Some(result) = ready {
                result
            } else {
                _ = this.update_in(cx, |_, window, cx| {
                    toast::set_document_loading(true, window, cx);
                });
                load.await
            };
            _ = this.update_in(cx, move |this, window, cx| {
                let Some(DocumentOpen {
                    navigation,
                    path,
                    fragment,
                    position,
                }) = this.doc_loading.take()
                else {
                    return;
                };
                toast::set_document_loading(false, window, cx);
                let refresh = this.doc_refresh_after_open.take().as_ref() == Some(&path);
                match result {
                    Ok(document) => {
                        if let Some(fragment) = &fragment
                            && !document.has_fragment(fragment)
                        {
                            toast::warning(
                                window,
                                cx,
                                t!("docs.fragment_missing", fragment = fragment),
                            );
                            if navigation.is_some() {
                                this.doc_open_failed =
                                    this.view == WorkspaceView::Docs && this.doc.is_none();
                                this.pause_document_images(false, cx);
                                cx.notify();
                                return;
                            }
                        }
                        if navigation.is_some() {
                            this.session.select_document(&path);
                            this.session_revision += 1;
                        }
                        this.update_document_title(&path, document.title());
                        this.docs_tree_reveal = (!path.is_absolute())
                            .then(|| repo_sync::TreeRevealTarget::active_tab(path.clone()));
                        this.locator_visit(&path);
                        let workspace = cx.entity().downgrade();
                        let typography = this.config.current().docs;
                        let restore_position = fragment.is_none() && position.is_none();
                        let reader = cx.new(|cx| {
                            let mut reader = DocReader::new(
                                root, path, document, fragment, workspace, window, cx,
                            );
                            reader.set_find_history(this.file_find_history(), cx);
                            reader.set_typography(typography, cx);
                            reader.set_outline_layout(
                                this.outline_width,
                                this.outline_visibility,
                                standalone,
                            );
                            if restore_position {
                                reader.restore_position(saved_position);
                            }
                            if let Some((range, fingerprint)) = position {
                                reader.locate_source(range, fingerprint, false, cx);
                            }
                            reader
                        });
                        let focus_reader = this.view == WorkspaceView::Docs
                            && (this.focus.is_focused(window)
                                || this
                                    .doc
                                    .as_ref()
                                    .is_some_and(|doc| doc.read(cx).content_focused(window, cx)));
                        cx.observe(&reader, |_, _, cx| cx.notify()).detach();
                        this.doc = Some(reader);
                        this.doc_reload_warning = None;
                        if focus_reader {
                            this.focus_document_content(window, cx);
                        }
                        if let Some(navigation) = navigation {
                            this.finish_document_navigation(navigation, window, cx);
                        }
                        this.resume_document_tree_reveal(window, cx);
                    }
                    Err(error) => {
                        this.pause_document_images(false, cx);
                        if let Some(DocumentNavigation::Replay { index, .. }) = navigation
                            && error.chain().any(|cause| {
                                cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
                                    error.kind() == std::io::ErrorKind::NotFound
                                })
                            })
                        {
                            this.skip_missing_source(&path, index, window, cx);
                        } else {
                            this.doc_open_failed =
                                this.view == WorkspaceView::Docs && this.doc.is_none();
                            toast::file_failure(
                                this,
                                toast::FileOperation::OpenDocument,
                                &path,
                                error,
                                window,
                                cx,
                            );
                        }
                    }
                }
                if refresh {
                    this.refresh_selected_document(window, cx);
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(crate) fn follow_document_link(
        &mut self,
        from: &Path,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination =
            docs::destination(from, target).and_then(|destination| match destination {
                Destination::Local { path, fragment } if path.is_absolute() => {
                    Some(Destination::Local {
                        path: if let Some(repo) = &self.repository {
                            repo.local_file_key(&path).ok()?
                        } else {
                            path.canonicalize().ok()?
                        },
                        fragment,
                    })
                }
                destination => Some(destination),
            });
        match destination {
            Some(Destination::External(url)) => cx.open_url(url.as_str()),
            Some(Destination::Local { path, fragment }) if docs::is_markdown(&path) => {
                self.navigate_document(path, fragment, window, cx);
                if self.standalone {
                    self.sync_standalone_title(window, cx);
                    self.sync_standalone_watcher(window, cx);
                }
            }
            Some(Destination::Local { path, fragment }) => {
                let line = fragment.as_deref().and_then(docs::line_fragment);
                self.open_document_source_line(path, line, window, cx);
            }
            None => toast::warning(window, cx, t!("workspace.link_failed")),
        }
    }

    pub(crate) fn open_document_source(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_document_source_line(path, None, window, cx);
    }

    fn open_document_source_line(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Docs {
            if !self.confirming_close && !self.repository_overlay_open() {
                let from = self
                    .document_history_location(cx)
                    .unwrap_or_else(|| SourceLocation::empty(WorkspaceView::Docs));
                self.request_file(path, FileOpen::DocumentLink { from, line }, window, cx);
            }
        } else {
            self.open_document_source_at(path, None, window, cx);
        }
    }

    fn open_document_source_at(
        &mut self,
        path: PathBuf,
        position: Option<SourcePosition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view(WorkspaceView::Editor, window, cx);
        if self.view == WorkspaceView::Editor {
            if position.is_some() {
                self.request_file(
                    path,
                    FileOpen::Select {
                        preview: true,
                        position,
                    },
                    window,
                    cx,
                );
            } else {
                self.open_file(path, true, window, cx);
            }
            cx.notify();
        }
    }

    fn open_source_jump(
        &mut self,
        path: PathBuf,
        position: Option<SourcePosition>,
        from: SourceLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view(WorkspaceView::Editor, window, cx);
        if self.view == WorkspaceView::Editor {
            self.request_file(path, FileOpen::Jump { position, from }, window, cx);
        }
    }

    fn open_file(
        &mut self,
        path: PathBuf,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository_ui.opening.is_none() && !self.confirming_close {
            self.request_file(
                path,
                FileOpen::Select {
                    preview,
                    position: None,
                },
                window,
                cx,
            );
        }
    }

    fn cancel_file_open(&mut self) {
        self.file_task = Task::ready(());
        self.loading_file = None;
    }

    fn request_file(
        &mut self,
        path: PathBuf,
        request: FileOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(request, FileOpen::Startup | FileOpen::Restore { .. }) {
            if self
                .tree_operation_reveal
                .as_ref()
                .is_some_and(|reveal| reveal.path.as_ref() != path)
            {
                self.cancel_tree_operation_reveal();
            }
            self.cancel_document_navigation(window, cx);
        }
        if !matches!(request, FileOpen::Startup | FileOpen::Restore { .. })
            && !matches!(request, FileOpen::DocumentLink { .. })
            && self.terminal_maximized()
        {
            self.restore_terminal_split();
            cx.notify();
        }
        let is_svg = PreviewKind::for_path(&path) == Some(PreviewKind::Svg);
        if let Some((loading, pending)) = &mut self.loading_file
            && loading == &path
            && !(is_svg
                && matches!(pending, FileOpen::DocumentLink { .. })
                && matches!(request, FileOpen::DocumentLink { .. })
                && pending.is_image_browse() != request.is_image_browse())
        {
            match request {
                _ if matches!(pending, FileOpen::Background) => *pending = request,
                FileOpen::Select { .. } | FileOpen::Locate { .. }
                    if matches!(pending, FileOpen::History { .. }) =>
                {
                    *pending = request;
                }
                FileOpen::Select {
                    preview: true,
                    position: None,
                }
                | FileOpen::Startup
                | FileOpen::Restore { from: None, .. } => {}
                FileOpen::Tree { preview: true }
                    if matches!(pending, FileOpen::Tree { preview: false }) => {}
                FileOpen::Select {
                    preview: false,
                    position: None,
                } => match pending {
                    FileOpen::Select { preview, .. } => *preview = false,
                    FileOpen::Jump { .. } | FileOpen::Locate { .. } => {}
                    FileOpen::Tree { .. }
                    | FileOpen::ImageBrowse
                    | FileOpen::DocumentLink { .. }
                    | FileOpen::History { .. }
                    | FileOpen::Background
                    | FileOpen::Startup
                    | FileOpen::Restore { .. } => *pending = request,
                },
                _ => *pending = request,
            }
            return;
        }
        if self.loading_file.is_none()
            && self.tabs.active() == Some(&path)
            && (self.files.contains_key(&path)
                || (self.active_image_tab().is_some()
                    && (!is_svg || self.editor_preview_mode(&path) == EditorPreviewMode::Full)))
            && let FileOpen::Select {
                preview,
                position: None,
            } = request
        {
            if !preview {
                self.keep_tab(&path, cx);
            }
            if self.view == WorkspaceView::Editor {
                self.reveal_active_tab();
                cx.notify();
            }
            return;
        }
        self.cancel_file_open();
        if self.files.contains_key(&path) || self.large_files.contains_key(&path) {
            self.select_loaded_file(path, request, window, cx);
            return;
        }
        let image_format = crate::image_viewer::format(&path).filter(|_| {
            (self.repository.is_some() || path.is_absolute())
                && (!is_svg || request.is_image_browse())
        });
        if image_format.is_some() {
            if !matches!(request, FileOpen::DocumentLink { .. }) {
                self.file_information.remove(&path);
                if !self.images.contains_key(&path) {
                    self.load_image_tab(path.clone(), window, cx);
                }
                self.select_loaded_file(path, request, window, cx);
                return;
            }
            if self.images.get(&path).is_some_and(|tab| tab.has_image()) {
                self.select_loaded_file(path, request, window, cx);
                return;
            }
        }
        if self.repository.is_none()
            && !(self.standalone && (path.is_absolute() || untitled::is_untitled(&path)))
        {
            return;
        }
        let load = {
            let path = path.clone();
            let repo = self.repository.clone();
            let store = self.store.clone();
            let image = image_format.map(|format| (format, cx.svg_renderer()));
            cx.background_spawn(async move {
                if let Some((format, renderer)) = image {
                    image_tab::ImageData::read(format, repo.as_deref(), &path, None, renderer)
                        .map(EditorLoad::Image)
                } else {
                    EditorLoad::read(repo.as_deref(), &path, &store)
                }
            })
        };
        self.loading_file = Some((path, request));
        self.file_task = cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            _ = this.update_in(cx, |this, window, cx| {
                let Some((path, request)) = this.loading_file.take() else {
                    return;
                };
                match result {
                    Ok(load) => {
                        this.editor_previews.svg_source_errors.remove(&path);
                        this.install_editor_load(&path, load, window, cx);
                        this.select_loaded_file(path, request, window, cx);
                    }
                    Err(error) => {
                        if matches!(request, FileOpen::Background) {
                            cx.notify();
                            return;
                        }
                        if matches!(request, FileOpen::DocumentLink { .. }) {
                            toast::file_failure(
                                this,
                                toast::FileOperation::OpenDocument,
                                &path,
                                error,
                                window,
                                cx,
                            );
                            cx.notify();
                            return;
                        }
                        let missing = error.chain().any(|cause| {
                            cause
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        });
                        if let FileOpen::History { index, .. } = &request
                            && missing
                        {
                            this.skip_missing_source(&path, *index, window, cx);
                            cx.notify();
                            return;
                        }
                        if !missing && PreviewKind::for_path(&path) == Some(PreviewKind::Svg) {
                            this.editor_previews.svg_source_errors.insert(
                                path.clone(),
                                t!(
                                    "editor_preview.svg_source_failed",
                                    detail = format!("{error:#}")
                                )
                                .into_owned()
                                .into(),
                            );
                            this.select_loaded_file(path, request, window, cx);
                            return;
                        }
                        match request {
                            FileOpen::Restore {
                                from,
                                preserve_tree,
                            } => {
                                if this
                                    .repository
                                    .as_ref()
                                    .and_then(|repo| repo.ssh.as_ref())
                                    .is_none_or(|ssh| ssh.failure().is_none())
                                {
                                    this.tabs.close(&path);
                                    this.forget_editor_preview(&path);
                                    this.restore_active_file_with_options(
                                        from,
                                        preserve_tree,
                                        window,
                                        cx,
                                    );
                                }
                            }
                            FileOpen::Startup => this.restore_active_file(window, cx),
                            FileOpen::Select { .. }
                            | FileOpen::Tree { .. }
                            | FileOpen::ImageBrowse
                            | FileOpen::Jump { .. }
                            | FileOpen::Locate { .. }
                            | FileOpen::DocumentLink { .. }
                            | FileOpen::Background
                            | FileOpen::History { .. } => {}
                        }
                        toast::file_failure(
                            this,
                            toast::FileOperation::Open,
                            &path,
                            error,
                            window,
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        });
        cx.notify();
    }

    fn select_loaded_file(
        &mut self,
        path: PathBuf,
        mut request: FileOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(request, FileOpen::Background) {
            cx.notify();
            return;
        }
        if matches!(request, FileOpen::DocumentLink { .. }) {
            self.switch_view_with_tree_target(WorkspaceView::Editor, None, None, false, window, cx);
            if self.view != WorkspaceView::Editor {
                return;
            }
        }
        let navigate = self.view == WorkspaceView::Editor
            && !matches!(
                request,
                FileOpen::Startup | FileOpen::Restore { from: None, .. }
            );
        let source_jump = matches!(&request, FileOpen::Jump { .. });
        let explicit_jump = source_jump || matches!(&request, FileOpen::Locate { .. });
        let paged_line = match &request {
            FileOpen::Locate { paged_line, .. } => *paged_line,
            FileOpen::DocumentLink { line, .. } => *line,
            _ => None,
        };
        let reveal_tree = !matches!(
            request,
            FileOpen::Restore {
                preserve_tree: true,
                ..
            }
        );
        let source = match &request {
            FileOpen::DocumentLink { from, .. } | FileOpen::Jump { from, .. } => Some(from.clone()),
            FileOpen::Restore { from, .. } | FileOpen::Locate { from, .. } => from.clone(),
            _ => navigate.then(|| self.source_location(cx)).flatten(),
        };
        let same_file = self.tabs.active() == Some(path.as_path());
        let should_jump_to_conflict = !same_file
            && !matches!(request, FileOpen::Startup | FileOpen::Restore { .. })
            && !explicit_jump;
        let animate = same_file
            && self.view == WorkspaceView::Editor
            && self
                .files
                .get(&path)
                .is_some_and(|file| Some(file.editor.entity_id()) == self.visible_editor);
        if (source_jump || !animate)
            && self.files.contains_key(&path)
            && let FileOpen::Select { position, .. } | FileOpen::Jump { position, .. } =
                &mut request
            && let Some(SourcePosition::Diff(source)) = position
            && let Some(snapshot) = source.snapshot.take()
        {
            let row = source.row;
            self.prepare_file_diff_position(path, request, row, snapshot, window, cx);
            return;
        }
        let tree_preview = match &request {
            FileOpen::Tree { preview } => Some(*preview),
            _ => None,
        };
        let open_as_image =
            request.is_image_browse() && PreviewKind::for_path(&path) == Some(PreviewKind::Svg);
        let (preview, position, location, replay) = match request {
            FileOpen::Select { preview, position } => (preview, position, None, None),
            FileOpen::Tree { preview } => (preview, None, None, None),
            FileOpen::Jump { position, .. } => (true, position, None, None),
            FileOpen::ImageBrowse => (true, None, None, None),
            FileOpen::DocumentLink { line, .. } => (
                true,
                line.map(|line| SourcePosition::Lsp(lsp_types::Position::new(line, 0))),
                None,
                None,
            ),
            FileOpen::Locate { position, .. } => (false, None, position, None),
            FileOpen::History {
                index,
                position,
                editor_preview,
            } => (true, None, None, Some((index, position, editor_preview))),
            FileOpen::Startup | FileOpen::Restore { .. } => (true, None, None, None),
            FileOpen::Background => unreachable!("Background opens do not select files"),
        };
        let should_jump_to_conflict =
            should_jump_to_conflict && position.is_none() && location.is_none() && replay.is_none();
        self.remember_editor_preview(&path);
        if let Some((_, _, Some(preview))) = &replay {
            self.set_editor_preview_mode(&path, preview.mode);
        } else if open_as_image {
            self.set_editor_preview_mode(&path, EditorPreviewMode::Full);
        } else if ((source_jump && self.files.contains_key(&path))
            || position.is_some()
            || location.is_some()
            || replay
                .as_ref()
                .is_some_and(|(_, position, _)| position.is_some()))
            && self.editor_preview_mode(&path) == EditorPreviewMode::Full
        {
            self.set_editor_preview_mode(&path, EditorPreviewMode::Split);
        }
        self.select_file_tab(&path, preview, tree_preview, reveal_tree, window, cx);
        if let Some(line) = paged_line
            && let Some(file) = self.large_files.get(&path)
        {
            file.update(cx, |view, cx| view.locate_line(u64::from(line) + 1, cx));
        }
        if let Some(position) = position
            && let Some(file) = self.files.get(&path)
        {
            use gpui_component::input::RopeExt as _;
            let text = file.editor.read(cx).text();
            let offset = match position {
                SourcePosition::Lsp(position) => lsp::editor_position(text, position)
                    .map(|position| text.position_to_offset(&position)),
                SourcePosition::Terminal(position) => match position {
                    Some(mut position) => {
                        position.line =
                            position.line.min(text.lines_len().saturating_sub(1) as u32);
                        Some(text.position_to_offset(&position))
                    }
                    None => {
                        file.editor
                            .update(cx, |editor, cx| editor.focus(window, cx));
                        None
                    }
                },
                SourcePosition::MarkdownFragment(fragment) => {
                    let offset = docs::fragment_source_offset(&text.to_string(), &fragment);
                    if offset.is_none() {
                        toast::info(window, cx, t!("docs.fragment_missing", fragment = fragment));
                    }
                    offset
                }
                SourcePosition::Diff(source) => {
                    self.reveal_diff_source(path.clone(), source, animate, window, cx);
                    None
                }
            };
            if let Some(offset) = offset {
                let file = self.files.get_mut(&path).unwrap();
                file.restore_position = None;
                file.editor.update(cx, |editor, cx| {
                    reveal_editor_range(editor, offset..offset, None, animate, Some(window), cx);
                });
            }
        }
        if source_jump && let Some(file) = self.files.get_mut(&path) {
            let modal = self.config.current().keyboard.vim_mode;
            file.editor.update(cx, |editor, cx| {
                if modal {
                    file.vim.locate(editor, editor.cursor(), window, cx);
                }
                editor.focus(window, cx);
            });
        }
        if let Some((range, fingerprint)) = location
            && let Some(file) = self.files.get_mut(&path)
        {
            file.restore_position = None;
            let modal = self.config.current().keyboard.vim_mode;
            let applied = file.editor.update(cx, |editor, cx| {
                let text = editor.text();
                if crate::locator::fingerprint(&text.to_string()) != fingerprint
                    || range.end > text.len()
                {
                    return false;
                }
                if modal {
                    file.vim.locate(editor, range.start, window, cx);
                    let caret = editor.cursor();
                    reveal_editor_range(editor, caret..caret, None, animate, Some(window), cx);
                    if !range.is_empty() {
                        flash_editor_range(editor, range, cx);
                    }
                } else {
                    reveal_editor_range(editor, range, None, animate, Some(window), cx);
                }
                true
            });
            if !applied {
                toast::info(window, cx, t!("locator.stale"));
            }
        }
        if let Some((index, position, preview)) = replay {
            self.complete_source_replay(&path, index, position, source, animate, cx);
            if let Some(preview) = preview {
                self.restore_editor_preview_history(path.clone(), preview, window, cx);
            }
        } else if explicit_jump && navigate {
            self.record_source_jump(source, cx);
        } else if navigate {
            self.record_source_navigation(source, cx);
        }
        if should_jump_to_conflict
            && let Some(line) = self.files.get(&path).and_then(|file| {
                file.conflict.active.then(|| {
                    file.conflict.parse.as_ref().and_then(|p| {
                        p.conflicts
                            .first()
                            .map(|c| c.opening_line)
                            .or_else(|| p.malformed_marker_lines.first().copied())
                    })
                })?
            })
        {
            self.jump_to_conflict_line(&path, line, window, cx);
        }
        self.locator_visit(&path);
    }

    fn prepare_file_diff_position(
        &mut self,
        path: PathBuf,
        request: FileOpen,
        row: usize,
        snapshot: Task<Option<Rope>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.files[&path].editor.clone();
        let revision = editor.read(cx).document_revision();
        let mapping = map_diff_source_row(row, snapshot, editor.read(cx).text().clone(), cx);
        self.loading_file = Some((path, request));
        self.file_task = cx.spawn_in(window, async move |this, cx| {
            let mapped = mapping.await;
            _ = this.update_in(cx, |this, window, cx| {
                let Some((path, mut request)) = this.loading_file.take() else {
                    return;
                };
                if let FileOpen::Select { position, .. } | FileOpen::Jump { position, .. } =
                    &mut request
                    && let Some(SourcePosition::Diff(source)) = position
                    && source.snapshot.is_none()
                    && source.row == row
                    && this
                        .files
                        .get(&path)
                        .is_some_and(|file| file.editor == editor)
                    && editor.read(cx).document_revision() == revision
                {
                    source.row = mapped;
                }
                this.select_loaded_file(path, request, window, cx);
            });
        });
        cx.notify();
    }

    fn reveal_diff_source(
        &mut self,
        path: PathBuf,
        source: DiffSource,
        record_delayed_jump: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = self.files.get_mut(&path).unwrap();
        let DiffSource { row, snapshot } = source;
        let Some(snapshot) = snapshot else {
            Self::reveal_diff_row(file, row, record_delayed_jump, window, cx);
            return;
        };
        let editor = file.editor.clone();
        let current = editor.read(cx);
        let revision = current.document_revision();
        let selection = current.selected_range();
        let current = current.text().clone();
        let mapping = map_diff_source_row(row, snapshot, current, cx);
        self.file_task = cx.spawn_in(window, async move |this, cx| {
            let mapped = mapping.await;
            _ = this.update_in(cx, |this, window, cx| {
                if this.view != WorkspaceView::Editor || this.tabs.active() != Some(path.as_path())
                {
                    return;
                }
                let source = record_delayed_jump
                    .then(|| this.source_location(cx))
                    .flatten();
                let Some(file) = this
                    .files
                    .get_mut(&path)
                    .filter(|file| file.editor == editor)
                else {
                    return;
                };
                let state = editor.read(cx);
                if state.selected_range() != selection || !state.focus_handle(cx).is_focused(window)
                {
                    return;
                }
                let target = if state.document_revision() == revision {
                    mapped
                } else {
                    row
                };
                Self::reveal_diff_row(file, target, record_delayed_jump, window, cx);
                if record_delayed_jump {
                    this.record_source_navigation(source, cx);
                }
            });
        });
    }

    fn reveal_diff_row(
        file: &mut OpenFile,
        row: usize,
        animate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_component::input::RopeExt as _;

        file.restore_position = None;
        file.editor.update(cx, |editor, cx| {
            let text = editor.text();
            let offset = text.line_start_offset(row.min(text.lines_len().saturating_sub(1)));
            reveal_editor_range(editor, offset..offset, None, animate, Some(window), cx);
        });
    }

    fn select_file_tab(
        &mut self,
        path: &Path,
        preview: bool,
        tree_preview: Option<bool>,
        reveal_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_active_file_position(cx);
        let previous = self.tabs.active().map(Path::to_owned);
        let preview = preview && !path.is_absolute() && !self.tab_is_dirty(path);
        if let Some(replaced) = self.tabs.open(path.to_owned(), preview) {
            self.files.remove(&replaced);
            self.large_files.remove(&replaced);
            self.file_information.remove(&replaced);
            self.remove_image_tab(&replaced, window);
            self.forget_editor_preview(&replaced);
        }
        self.finish_tab_selection_with_options(
            previous.as_deref(),
            tree_preview.unwrap_or(self.tree_keyboard_path == path),
            reveal_tree,
            window,
            cx,
        );
    }

    fn load_file_buffer(
        &self,
        repo: Arc<Repository>,
        path: PathBuf,
        cx: &App,
    ) -> Task<Result<(FileBuffer, Option<ServerProject>)>> {
        let store = self.store.clone();
        cx.background_spawn(async move {
            let buffer = FileBuffer::new(Document::open(&repo, &path, &store)?);
            Ok(buffer.with_project(&repo, &path))
        })
    }

    fn ensure_review_buffer(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
        complete: impl FnOnce(&mut Self, Result<()>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if let Some(file) = self.files.get(&path) {
            let result = if !file.document.saved_invalid_utf8.is_empty()
                || !file.committed_invalid_utf8.is_empty()
            {
                Err(crate::repository::FileReadIssue::UnsupportedEncoding.into())
            } else {
                Ok(())
            };
            complete(self, result, window, cx);
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let pending = self.review_loads.entry(path.clone()).or_default();
        pending.push(Box::new(complete));
        if pending.len() > 1 {
            return;
        }
        let load = self.load_file_buffer(repo.clone(), path.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                let completions = this.review_loads.remove(&path).unwrap_or_default();
                let result = result.map(|(buffer, project)| {
                    if !this.files.contains_key(&path) {
                        this.install_file(&path, buffer, project, window, cx);
                    }
                });
                let error = result.err().map(|error| format!("{error:#}"));
                for complete in completions {
                    complete(
                        this,
                        error
                            .as_ref()
                            .map_or(Ok(()), |error| Err(anyhow::anyhow!("{error}"))),
                        window,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn document_repository(&self) -> Option<Arc<Repository>> {
        self.repository.clone()
    }

    fn source_resources(&self, path: &Path) -> &crate::language::resources::LanguageResources {
        crate::language::resources::LanguageResources::for_file(self.repository.as_deref(), path)
    }

    fn source_language(&self, path: &Path, source: &Rope) -> SharedString {
        self.source_resources(path)
            .for_path(path)
            .unwrap_or_else(|| language_for_source(path, source).into())
    }

    fn associated_highlight(&self, path: &Path) -> Option<(&str, SharedString)> {
        associated_highlight(
            &self.config.file_associations,
            self.source_resources(path),
            path,
        )
    }

    fn path_highlight_override(&self, path: &Path) -> Option<SharedString> {
        self.associated_highlight(path)
            .map(|(_, syntax)| syntax)
            .or_else(|| self.source_resources(path).for_path(path))
            .or_else(|| {
                let language = language_for(path);
                (language != "text")
                    .then(|| self.source_resources(path).syntax_for_language(language))
            })
    }

    fn source_syntax_override(&self, path: &Path, language: &str) -> Option<SharedString> {
        self.associated_highlight(path)
            .map(|(_, syntax)| syntax)
            .or_else(|| self.source_resources(path).scoped_syntax(language))
    }

    fn install_large_file(
        &mut self,
        path: &Path,
        target: file_details::LargeFileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_information.remove(path);
        self.files.remove(path);
        Rc::make_mut(&mut self.file_formats).insert(path.to_owned(), file_icons::KnownFormat::Text);
        let font = self.source_font(cx);
        let font_size = self.config.current().editor.font_size as f32;
        let line_height = self.config.current().editor.line_height as f32;
        match large_file::PagedFileEngine::open(&target.resolved_path) {
            Ok(engine) => {
                let entity = cx.new(|cx| {
                    large_file::LargeFileView::from_engine(
                        path.to_owned(),
                        target.resolved_path,
                        engine,
                        target.size,
                        target.readonly,
                        font,
                        font_size,
                        line_height,
                        window,
                        cx,
                    )
                });
                self.large_files.insert(path.to_owned(), entity);
            }
            Err(error) => {
                self.show_error(error.into(), window, cx);
            }
        }
    }

    fn active_large_file(&self) -> Option<(&Path, &Entity<large_file::LargeFileView>)> {
        let path = self.tabs.active()?;
        Some((path, self.large_files.get(path)?))
    }

    fn install_file(
        &mut self,
        path: &Path,
        buffer: FileBuffer,
        project: Option<ServerProject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_information.remove(path);
        self.large_files.remove(path);
        let format = if buffer.document.disk_issue == Some(crate::repository::FileReadIssue::Binary)
        {
            file_icons::KnownFormat::Binary
        } else {
            file_icons::KnownFormat::Text
        };
        Rc::make_mut(&mut self.file_formats).insert(path.to_owned(), format);
        let large_file = buffer.document.large_file;
        let longest_row = buffer.document.longest_row;
        let max_line_bytes = buffer.document.max_line_bytes;
        let lexical_kind = large_file
            .then(|| viewport_highlight::LexicalKind::for_path(path))
            .flatten();
        let use_syntax = !large_file
            || (lexical_kind.is_none()
                && buffer.text.len() <= crate::repository::MAX_FILE_BYTES as usize);
        let language = if untitled::is_untitled(path) {
            SharedString::from("text")
        } else if let Some(kind) = lexical_kind {
            SharedString::from(kind.language_id())
        } else {
            self.source_language(path, &buffer.text)
        };
        let syntax = if untitled::is_untitled(path) || !use_syntax {
            None
        } else {
            self.source_syntax_override(path, &language)
        };
        if !untitled::is_untitled(path) && !large_file {
            self.source_resources(path).configure_editor(path, cx);
        }
        if self.standalone && !untitled::is_untitled(path) {
            match self.store.standalone_session(path) {
                Ok(session) => {
                    self.session.file_wraps.remove(path);
                    self.session
                        .file_wraps
                        .extend(session.file_wrap.map(|wrap| (path.to_owned(), wrap)));
                }
                Err(error) => self.show_error(error, window, cx),
            }
        }
        let wrap = self
            .session
            .file_wraps
            .get(path)
            .copied()
            .unwrap_or(if large_file {
                false
            } else {
                self.config.current().editor.soft_wrap
            });
        let line_numbers = self.config.current().editor.line_numbers;
        let vim_mode = self.config.current().keyboard.vim_mode;
        let stale_project = large_file
            || self.repository.as_ref().is_some_and(|repo| {
                if path.is_absolute() || untitled::is_untitled(path) {
                    return false;
                }
                let current = repo.worktree_lsp.read().unwrap();
                buffer
                    .lsp_config
                    .as_ref()
                    .map_or(!current.is_empty(), |loaded| !Arc::ptr_eq(loaded, &current))
            });
        let project = if stale_project { None } else { project };
        let FileBuffer {
            mut document,
            text,
            saved,
            ..
        } = buffer;
        let committed_invalid_utf8 = document.take_editor_invalid_utf8();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .progressive_wrap()
                .line_clipboard()
                .line_commands()
                .navigable_overview_ruler()
                .language(language)
                .folding(!large_file)
                .soft_wrap(wrap)
                .line_number(line_numbers)
                .default_file_text_with_longest(text, longest_row, max_line_bytes)
        });
        if !large_file {
            Editor::set_search_history(&editor, self.file_find_history(), cx);
        }
        let restore_position = self.session.files.get(path).copied();
        let history = (!large_file).then(|| self.history_handler(path, cx));
        editor.update(cx, |editor, cx| {
            editor.set_file_invalid_utf8(committed_invalid_utf8.clone(), cx);
            editor.set_modal_editing(vim_mode, cx);
            if !large_file
                && docs::is_markdown(path)
                && let Some(handler) = markdown_editing::newline_edit_handler()
            {
                editor.set_newline_edit_handler(handler);
            }
            if let Some(history) = history {
                editor.set_grouped_history_handler(history);
                if let Err(error) = self.restore_editor_history(path, &document, editor) {
                    eprintln!("Could not load editor history: {error:#}");
                }
            }
            if let Some(position) = restore_position {
                session::restore_file_selection(editor, position, cx);
            }
            if let Some(kind) = lexical_kind {
                let factory: gpui_base::input::InputHighlighterFactory = Rc::new(move |_| {
                    Some(Box::new(
                        viewport_highlight::ViewportLexicalHighlighter::new(kind),
                    ))
                });
                editor.ensure_highlighter_factory(factory);
            } else if use_syntax {
                editor.ensure_highlighter_factory(source_highlighter_factory(syntax));
            } else {
                editor.ensure_highlighter_factory(Rc::new(|_| None));
            }
            editor.set_search_compiler(find::compile);
            if use_syntax || lexical_kind.is_some() {
                editor.prepare_language(window, cx);
            }
        });
        let caret_hints = editor.update(cx, |editor, cx| caret_hints::CaretHints::new(editor, cx));
        let selection_highlight = editor.update(cx, selection_highlight::SelectionHighlight::new);
        let git = editor_git::EditorGit::new(&editor, cx);
        let conflict = conflict_editor::ConflictBufferState::new(&editor, cx);
        let inlay_hints = inlay_hints::InlayHints::new(&editor, cx);
        inlay_hints.set_enabled(!large_file && self.config.current().editor.inlay_hints, cx);
        let changes = cx.subscribe_in(
            &editor,
            window,
            move |this, editor, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.editor_changed(editor.clone(), window, cx),
                InputEvent::Focus if this.config.current().keyboard.vim_mode => cx.notify(),
                InputEvent::Blur if this.config.current().keyboard.vim_mode => {
                    this.cancel_vim_keys(cx);
                    cx.notify();
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    this.indent_source_newline(&editor, window, cx);
                }
                InputEvent::GutterClick(action) => {
                    if let Some(path) = this
                        .files
                        .values()
                        .find(|file| &file.editor == editor)
                        .map(|file| file.path.clone())
                    {
                        this.toggle_editor_git(&path, *action, cx);
                    }
                }
                _ => {}
            },
        );
        let editor_observer = self.observe_source_editor(&editor, window, cx);
        let input_edits = self.track_editor_edits(&editor, window, cx);
        let committed = editor.read(cx).text().clone();
        let wrap_may_lag = compute_wrap_may_lag(large_file, &document, &committed);
        let dirty = document.restored;
        let missing = document.missing;
        self.files.insert(
            path.to_owned(),
            OpenFile {
                path: path.to_owned(),
                document,
                editor,
                language_override: None,
                committed,
                committed_invalid_utf8,
                saved,
                draft_write: Arc::default(),
                revision: 1,
                queued_revision: None,
                draft_deferred: false,
                _changes: changes,
                _editor_observer: editor_observer,
                _input_edits: input_edits,
                newline: None,
                newline_task: Task::ready(()),
                server_project: project,
                language_server: None,
                _lsp_resolve: Task::ready(()),
                _lsp_refresh: Task::ready(()),
                diagnostic_settler: Rc::default(),
                inlay_hints,
                caret_hints,
                selection_highlight,
                dirty,
                large_file,
                wrap_may_lag,
                saved_revision: 1,
                pending_draft: false,
                unconfirmed_save: None,
                external: None,
                missing,
                sync_revision: 0,
                wrap,
                git,
                conflict,
                restore_position,
                vim: Default::default(),
            },
        );
        if !large_file {
            if conflict_editor::session_entry(
                self.conflict_session.as_ref(),
                self.repository.as_deref(),
                path,
            )
            .is_some()
            {
                self.ensure_conflict_file_data(path, window, cx);
            }
            self.sync_conflict_decorations(path, cx);
            self.refresh_file_language_service(path, cx);
            if stale_project {
                self.resolve_file_language_service(path, cx);
            }
        }
        if self.standalone && !untitled::is_untitled(path) {
            self.sync_standalone_watcher(window, cx);
        }
    }

    fn restore_active_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_active_file_with_options(None, false, window, cx);
    }

    pub(super) fn restore_active_file_preserving_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_active_file_with_options(None, true, window, cx);
    }

    fn restore_active_file_with_options(
        &mut self,
        from: Option<SourceLocation>,
        preserve_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only the selected buffer is needed at startup, even for large tab sets.
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.request_file(
                path,
                FileOpen::Restore {
                    from,
                    preserve_tree,
                },
                window,
                cx,
            );
        } else {
            self.finish_tab_selection_with_options(None, preserve_tree, !preserve_tree, window, cx);
            if let Some(from) = from {
                self.record_navigation(Some(from), SourceLocation::empty(WorkspaceView::Editor));
            }
        }
    }

    fn language_source_path(
        repo: Option<&Repository>,
        uri: &str,
        local_source: bool,
    ) -> Option<PathBuf> {
        if !local_source {
            return repo?.source_path(uri);
        }
        let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
        if let Some(repo) = repo {
            repo.local_file_key(&path).ok()
        } else {
            crate::repository::canonical_local_file(&path).ok()
        }
    }

    fn open_definition(
        &mut self,
        params: lsp_types::ShowDocumentParams,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.view, WorkspaceView::Editor | WorkspaceView::Git)
            || self.repository_ui.opening.is_some()
            || self.repository_ui.picker_open
        {
            return;
        }
        let uri = params.uri.as_str();
        let has_position = params
            .selection
            .is_some_and(|range| range != lsp_types::Range::default());
        let fragment = params
            .uri
            .fragment()
            .filter(|_| !has_position)
            .map(|fragment| fragment.as_str())
            .and_then(|fragment| {
                percent_encoding::percent_decode_str(fragment)
                    .decode_utf8()
                    .ok()
            })
            .filter(|fragment| !fragment.is_empty());
        let local_source = self.view == WorkspaceView::Editor
            && self
                .active_file()
                .is_some_and(|file| file.path.is_absolute());
        let repo = self.repository.as_deref();
        let path = Self::language_source_path(repo, uri, local_source).or_else(|| {
            let repo = repo.filter(|repo| !local_source && repo.ssh.is_none())?;
            Self::language_source_path(Some(repo), uri, true)
        });
        let Some(path) = path else {
            toast::info(window, cx, t!("workspace.external_definition"));
            return;
        };
        if !has_position && self.standalone && self.standalone_active_path() != Some(path.as_path())
        {
            self.open_local_window(path, fragment.map(|value| value.into_owned()), window, cx);
            return;
        }
        if self.view == WorkspaceView::Git {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }

        let position = fragment
            .and_then(|fragment| {
                if docs::is_markdown(&path) {
                    Some(SourcePosition::MarkdownFragment(fragment.into_owned()))
                } else {
                    let (line, column) = match fragment.split_once(',') {
                        Some((line, column)) => (
                            docs::single_line_fragment(line)?,
                            column.parse::<u32>().ok()?.checked_sub(1)?,
                        ),
                        None => (docs::line_fragment(&fragment)?, 0),
                    };
                    Some(SourcePosition::Lsp(lsp_types::Position::new(line, column)))
                }
            })
            .or_else(|| {
                params
                    .selection
                    .map(|range| SourcePosition::Lsp(range.start))
            });
        self.request_file(
            path,
            FileOpen::Select {
                preview: false,
                position,
            },
            window,
            cx,
        );
    }

    fn editor_changed(
        &mut self,
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, file)) = self
            .files
            .iter_mut()
            .find(|(_, file)| file.editor == editor)
        else {
            return;
        };
        let editor_state = editor.read(cx);
        let markers_changed = file.committed_invalid_utf8 != *editor_state.invalid_utf8();
        if &file.committed == editor_state.text() && !markers_changed {
            return;
        }
        file.committed = editor_state.text().clone();
        if markers_changed {
            file.committed_invalid_utf8 = editor_state.invalid_utf8().clone();
        }
        if file.large_file {
            file.revision += 1;
            file.dirty = true;
            let active = self.tabs.active() == Some(path);
            let path = path.clone();
            self.tabs.keep(&path);
            if active {
                self.reveal_active_tab();
            }
            cx.notify();
            return;
        }
        let resync = (file.document.conflict
            && (!file.has_unsaved_changes()
                || file.external.as_ref().is_some_and(|(_, disk, markers)| {
                    disk == &file.committed && markers == &file.committed_invalid_utf8
                })))
        .then(|| path.clone());
        if let Some(server) = &file.language_server {
            server.document.changed(file.committed.clone());
            language_service::DiagnosticSettler::note_edit(
                &file.diagnostic_settler,
                &file.editor,
                cx,
            );
        }
        if self.standalone {
            file.dirty = file.has_unsaved_changes();
            file.revision += 1;
            file.pending_draft = true;
            if let Some(path) = resync {
                self.sync_document_paths(vec![path], window, cx);
            }
            self.schedule_draft_write(window, cx);
            cx.notify();
            return;
        }
        file.git.clear_hunk(&editor, cx);
        file.revision += 1;
        file.pending_draft = true;
        let changed_local_doc = path.is_absolute()
            && self
                .doc
                .as_ref()
                .is_some_and(|doc| doc.read(cx).path == *path);
        if let Some(panel) = &self.git {
            let text = file.committed.clone();
            let saved = !file.has_unsaved_changes();
            panel.update(cx, |panel, cx| {
                panel.refresh_edited_source_inlay_hints(path, &text, cx);
                if saved {
                    panel.schedule_snapshot_alignment(cx);
                }
                if self.view == WorkspaceView::Git {
                    panel.buffer_changed(path, text, saved, window, cx);
                }
            });
        }
        let active = self.tabs.active() == Some(path);
        let path = path.clone();
        self.tabs.keep(&path);
        if active {
            self.reveal_active_tab();
        }
        if changed_local_doc {
            self.refresh_selected_document(window, cx);
        }
        if active && self.view == WorkspaceView::Editor {
            self.refresh_editor_git_marks(&path, window, cx);
            self.refresh_editor_commit_markers(&path, window, cx);
        }
        self.sync_conflict_decorations(&path, cx);
        if let Some(path) = resync {
            self.sync_document_paths(vec![path], window, cx);
        }
        self.schedule_draft_write(window, cx);
        cx.notify();
    }

    fn schedule_draft_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(220))
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                let recovered = this
                    .files
                    .values()
                    .filter(|file| {
                        file.pending_draft
                            && file.document.conflict
                            && file.document.edit_baseline() != file.document.draft_baseline()
                    })
                    .map(|file| file.path.clone())
                    .collect();
                this.sync_document_paths(recovered, window, cx);
                this.queue_drafts(window, cx);
            });
        });
    }

    fn flush_before_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.saving.is_empty() {
            return false;
        }
        match self.flush_drafts(cx).and_then(|()| self.flush_session(cx)) {
            Ok(()) => {
                self.flush_inactive_terminal_sessions(cx);
                self.shutdown_terminals(cx);
                true
            }
            Err(error) => {
                self.show_error(error, window, cx);
                cx.notify();
                false
            }
        }
    }

    fn save(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository_ui.picker_open
            || self.repository_ui.opening.is_some()
            || self.confirming_close
        {
            return;
        }
        if self.view == WorkspaceView::Git {
            let path = self
                .git
                .as_ref()
                .and_then(|panel| panel.read(cx).editing_path(window, cx));
            if let Some(path) = path {
                self.start_save(path, false, window, cx);
            }
            return;
        }
        if self.view == WorkspaceView::Editor
            && self.active_file_information().is_none()
            && let Some(path) = self.tabs.active().map(Path::to_owned)
        {
            self.keep_tab(&path, cx);
            if untitled::is_untitled(&path) {
                self.save_new_file(path, false, window, cx);
            } else {
                self.start_save(path, false, window, cx);
            }
        }
    }

    fn save_as(&mut self, _: &SaveFileAs, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository_ui.picker_open
            || self.repository_ui.opening.is_some()
            || self.confirming_close
            || self.view != WorkspaceView::Editor
            || self.active_file_information().is_some()
        {
            return;
        }
        if let Some(path) = self.tabs.active().map(Path::to_owned)
            && self.files.contains_key(&path)
        {
            self.keep_tab(&path, cx);
            self.start_save_as(path, false, window, cx);
        }
    }

    fn start_save_as(
        &mut self,
        source_path: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy
            || self.saving.contains(&source_path)
            || self.git_edit.contains(&source_path)
        {
            return;
        }
        if !self.files.contains_key(&source_path) {
            return;
        }
        if untitled::is_untitled(&source_path) {
            self.prompt_untitled_destination(source_path, close_after, window, cx);
            return;
        }
        let (directory, suggested) = if source_path.is_absolute() {
            let dir = source_path
                .parent()
                .map(Path::to_path_buf)
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("."));
            (dir, file_name(&source_path).to_owned())
        } else if let Some(repo) = &self.repository {
            let full = repo.root.join(&source_path);
            let dir = full
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| repo.root.clone());
            (dir, file_name(&source_path).to_owned())
        } else {
            return;
        };

        let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = prompt.await else {
                _ = this.update_in(cx, |this, window, cx| {
                    if close_after && this.confirming_close {
                        this.cancel_tab_close(window, cx);
                    }
                });
                return;
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.finish_save_as(source_path, dest, close_after, window, cx);
            });
        })
        .detach();
    }

    fn finish_save_as(
        &mut self,
        source_path: PathBuf,
        dest: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(&source_path) else {
            return;
        };
        let encoded = file
            .document
            .encode_editor_buffer(&file.committed, &file.committed_invalid_utf8);
        let write_dest = dest.clone();
        let write_task = cx.background_spawn(async move {
            if let Some(parent) = write_dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&write_dest, encoded)?;
            Ok::<PathBuf, anyhow::Error>(
                crate::repository::canonical_local_file(&write_dest).unwrap_or(write_dest),
            )
        });

        self.saving.insert(source_path.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = write_task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&source_path);
                let saved_path = match result {
                    Ok(path) => path,
                    Err(error) => {
                        toast::file_failure(
                            this,
                            toast::FileOperation::Save,
                            &dest,
                            error,
                            window,
                            cx,
                        );
                        if close_after && this.confirming_close {
                            this.cancel_tab_close(window, cx);
                        }
                        return;
                    }
                };

                if this.standalone {
                    let _ = this.store.record_standalone_opened(&saved_path);
                }

                if !close_after {
                    if this.standalone {
                        this.open_files_in_standalone(vec![saved_path], None, None, window, cx);
                    } else if cx.has_global::<app_coordinator::AppCoordinator>() {
                        let handle = window.window_handle();
                        cx.defer(move |cx| {
                            let _ = app_coordinator::AppCoordinator::open_local_files(
                                vec![saved_path],
                                Some(handle),
                                false,
                                None,
                                None,
                                false,
                                cx,
                            );
                        });
                    } else {
                        this.open_chosen_local_file(saved_path, window, cx);
                    }
                } else {
                    let previous = this.tabs.active().map(Path::to_path_buf);
                    this.remove_tab(&source_path, window, cx);
                    if this.confirming_close {
                        this.drain_close_queue(previous.as_deref(), window, cx);
                    }
                }
                app_menu::sync_app_menus(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn auto_detected_language_id(&self, path: &Path, source: &Rope) -> String {
        if untitled::is_untitled(path) {
            return "text".to_owned();
        }
        if let Some((id, _)) = self.associated_highlight(path) {
            return id.to_owned();
        }
        if let Some(id) = self.source_resources(path).for_path(path) {
            return id.to_string();
        }
        language_for_source(path, source).to_owned()
    }

    pub(super) fn auto_detected_language_display(
        &self,
        path: &Path,
        source: &Rope,
    ) -> SharedString {
        if untitled::is_untitled(path) {
            return "Plain Text".into();
        }
        if let Some((id, _)) = self.associated_highlight(path) {
            return SharedString::from(id.to_owned());
        }
        if let Some(name) = self.source_resources(path).display_name_for_path(path) {
            return name;
        }
        self.source_resources(path)
            .display_name_for_id(language_for_source(path, source))
    }

    fn effective_language_display(&self, file: &OpenFile) -> SharedString {
        let path = &file.path;
        if let Some(override_id) = &file.language_override {
            return self.source_resources(path).display_name_for_id(override_id);
        }
        if untitled::is_untitled(path) {
            return "Plain Text".into();
        }
        self.associated_highlight(path)
            .map(|(id, _)| SharedString::from(id.to_owned()))
            .or_else(|| self.source_resources(path).display_name_for_path(path))
            .unwrap_or_else(|| {
                self.source_resources(path)
                    .display_name_for_id(language_for(path))
            })
    }

    pub(super) fn is_effective_markdown(&self, path: &Path) -> bool {
        if let Some(override_id) = self
            .files
            .get(path)
            .and_then(|file| file.language_override.as_deref())
        {
            return override_id == "markdown";
        }
        !untitled::is_untitled(path) && docs::is_markdown(path)
    }

    fn preview_kind_for(&self, path: &Path) -> Option<editor_preview::PreviewKind> {
        if let Some(override_id) = self
            .files
            .get(path)
            .and_then(|file| file.language_override.as_deref())
        {
            return match override_id {
                "markdown" => Some(editor_preview::PreviewKind::Markdown),
                "svg" => Some(editor_preview::PreviewKind::Svg),
                _ => None,
            };
        }
        if untitled::is_untitled(path) {
            return None;
        }
        editor_preview::PreviewKind::for_path(path)
    }

    pub(super) fn set_file_language(
        &mut self,
        path: &Path,
        language_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let language_changed = file.language_override != language_override;
        let target_id = match &language_override {
            Some(id) => id.clone(),
            None => self.auto_detected_language_id(path, file.editor.read(cx).text()),
        };
        let resources = self.source_resources(path);
        let syntax = if language_override.is_some() {
            resources.configure_editor_for_id(&target_id, cx);
            Some(resources.syntax_for_language(&target_id))
        } else {
            if !untitled::is_untitled(path) {
                resources.configure_editor(path, cx);
            }
            if untitled::is_untitled(path) {
                Some(SharedString::from("text"))
            } else {
                self.source_syntax_override(path, &target_id)
            }
        };
        let is_md = language_override.as_deref().map_or_else(
            || !untitled::is_untitled(path) && docs::is_markdown(path),
            |id| id == "markdown",
        );
        let editor = file.editor.clone();
        editor.update(cx, |editor, cx| {
            if is_md {
                if let Some(handler) = markdown_editing::newline_edit_handler() {
                    editor.set_newline_edit_handler(handler);
                }
            } else {
                editor.set_newline_edit_handler(|_, _| None);
            }
            editor.set_highlighter_factory(source_highlighter_factory(syntax), cx);
            editor.set_highlighter(target_id, cx);
            editor.apply_highlighter_fold_candidates(Vec::new(), cx);
        });
        if let Some(file) = self.files.get_mut(path) {
            file.language_override = language_override;
        }
        if language_changed {
            self.resolve_file_language_service(path, cx);
        }
        self.refresh_active_editor_preview(window, cx);
        cx.notify();
    }

    pub(super) fn display_file_name(&self, path: &Path) -> String {
        if let Some(destination) = self.untitled_destinations.get(path) {
            return file_name(destination).to_owned();
        }
        if let Some(title) = self.untitled_titles.get(path) {
            return title.clone();
        }
        if untitled::is_untitled(path) {
            return untitled::title(path, &self.untitled_titles)
                .map(str::to_owned)
                .unwrap_or_else(|| "Untitled".to_owned());
        }
        file_name(path).to_owned()
    }

    pub(super) fn display_file_path(&self, path: &Path) -> String {
        if let Some(destination) = self.untitled_destinations.get(path) {
            paths::display(destination)
        } else if untitled::is_untitled(path) {
            self.display_file_name(path)
        } else {
            paths::display(path)
        }
    }

    pub(super) fn tab_labels(&self) -> Vec<String> {
        let paths = self.tabs.paths();
        if self.untitled_titles.is_empty() && self.untitled_destinations.is_empty() {
            return crate::tabs::labels(paths);
        }
        let real: Vec<PathBuf> = paths
            .iter()
            .filter(|path| !untitled::is_untitled(path))
            .cloned()
            .collect();
        let real_labels = crate::tabs::labels(&real);
        let mut real_iter = real_labels.into_iter();
        paths
            .iter()
            .map(|path| {
                if untitled::is_untitled(path) {
                    self.display_file_name(path)
                } else {
                    real_iter
                        .next()
                        .unwrap_or_else(|| self.display_file_name(path))
                }
            })
            .collect()
    }

    pub(super) fn open_location_in_current_repository(
        &mut self,
        file: Option<PathBuf>,
        directory: Option<PathBuf>,
        view: Option<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.repository_ui.menu_open = false;
        self.repository_ui.picker_open = false;
        let Some(file) = file else {
            if let Some(directory) = directory {
                let target_view = view.unwrap_or(WorkspaceView::Editor);
                self.switch_view(target_view, window, cx);
                if target_view != WorkspaceView::Git {
                    self.reveal_in_file_tree(directory, true, true, true, window, cx);
                }
                return;
            }
            if let Some(view) = view {
                self.switch_view(view, window, cx);
            }
            return;
        };
        let target_view = view.unwrap_or_else(|| {
            if docs::is_markdown(&file) {
                WorkspaceView::Docs
            } else {
                WorkspaceView::Editor
            }
        });
        if target_view == WorkspaceView::Docs && docs::is_markdown(&file) {
            self.open_markdown_in_docs(file, window, cx);
        } else {
            self.switch_view(WorkspaceView::Editor, window, cx);
            if self.tabs.index(&file).is_some() {
                self.activate_tab(&file, window, cx);
            } else {
                self.open_file(file, false, window, cx);
            }
        }
    }

    fn cycle_theme_action(&mut self, _: &CycleTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_theme_step(window, cx);
    }

    fn open_containing_repository(
        &mut self,
        _: &OpenContainingRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self
            .standalone
            .then(|| self.standalone_active_path())
            .flatten()
            .filter(|path| !untitled::is_untitled(path) && path.is_absolute())
            .map(Path::to_path_buf)
        else {
            return;
        };
        let ws = cx.weak_entity();
        let handle = window.window_handle();
        cx.defer(move |cx| {
            if let Err(error) =
                app_coordinator::AppCoordinator::open_containing_repository(path, cx)
            {
                _ = handle.update(cx, |_, window, cx| {
                    _ = ws.update(cx, |this, cx| this.show_error(error, window, cx));
                });
            }
        });
    }

    fn start_save(
        &mut self,
        path: PathBuf,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_buffer(path, close, None, window, cx);
    }

    fn save_buffer(
        &mut self,
        path: PathBuf,
        close: bool,
        overwrite: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || self.saving.contains(&path) || self.git_edit.contains(&path) {
            return;
        }
        if let Some(issue) = self
            .files
            .get(&path)
            .and_then(|file| file.document.disk_issue)
        {
            toast::info(window, cx, file_details::reason(issue));
            return;
        }
        if self
            .files
            .get(&path)
            .is_some_and(|file| !file.missing && file.document.conflict && overwrite.is_none())
        {
            self.prompt_conflict(path, window, cx);
            return;
        }
        let repo = self.repository.clone();
        if repo.is_none() && !self.standalone {
            return;
        }
        let origin = repo.clone();
        let editor_id = self.files.get(&path).map(|file| file.editor.entity_id());
        let close_from_dialog = close && self.confirming_close;
        // Save the committed text independently of draft and undo-history persistence.
        let buffer = self.files.get(&path).map(|file| {
            (
                file.document.clone(),
                file.committed.clone(),
                file.committed_invalid_utf8.clone(),
                if file.large_file {
                    file.is_dirty()
                } else {
                    file.has_unsaved_changes()
                },
                file.missing,
            )
        });
        let store = self.store.clone();
        let target = path.clone();
        let open_paths = self.tabs.paths().iter().cloned().collect::<HashSet<_>>();
        enum SaveOutcome {
            Renamed(PathBuf),
            Finished {
                document: Document,
                text: Rope,
                invalid_utf8: Arc<Vec<InvalidUtf8>>,
                revision: Option<u64>,
                wrote: bool,
                recreate: bool,
                result: Result<()>,
                external: Option<Document>,
            },
        }
        let revision = self.files.get(&path).map(|file| file.revision);
        let task = cx.background_spawn(async move {
            let (mut document, text, invalid_utf8, dirty, missing) = match buffer {
                Some(buffer) => buffer,
                None => {
                    let repo = repo
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("Missing editor buffer"))?;
                    let mut document = Document::open(repo, &target, &store)?;
                    let dirty = !document.large_file && document.text != document.saved_text;
                    let missing = document.missing;
                    let text = document.into_rope();
                    (document, text, Arc::default(), dirty, missing)
                }
            };
            let read_disk = || Document::read_for_editor_sync(repo.as_deref(), &target);
            let renamed_sibling = || {
                document
                    .renamed_sibling(repo.as_deref(), &target)
                    .filter(|to| !open_paths.contains(to))
            };
            let inspected = (missing || editor_id.is_some() && (overwrite.is_some() || !dirty))
                .then(read_disk)
                .transpose()?;
            let mut wrote = dirty || missing || overwrite.is_some();
            let mut recreate = matches!(inspected, Some(None));
            let mut result = if recreate {
                if let Some(to) = renamed_sibling() {
                    return Ok(SaveOutcome::Renamed(to));
                }
                wrote = true;
                document.recreate_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)
            } else if let Some(Some(mut disk)) = inspected
                && (overwrite.is_some()
                    || missing
                    || disk.mixed_newlines && disk.matches_editor_buffer(&text, &invalid_utf8))
            {
                if disk.draft_baseline() == overwrite.unwrap_or_else(|| document.draft_baseline())
                    || (overwrite.is_none() && disk.matches_editor_buffer(&text, &invalid_utf8))
                {
                    if overwrite.is_some() {
                        disk.retain_buffer_line_ending(&document);
                    }
                    wrote = true;
                    let result =
                        disk.save_rope_target(repo.as_deref(), &target, &text, &invalid_utf8);
                    if result.is_ok() {
                        document = disk;
                    } else if disk.conflict {
                        document.conflict = true;
                    }
                    result
                } else {
                    document.conflict = true;
                    Err(anyhow::anyhow!(t!("storage.changed_on_disk")))
                }
            } else if dirty {
                document.save_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)
            } else {
                Ok(())
            };
            // The watcher can report the deletion after the save command.
            let external = if result.is_err() && editor_id.is_some() {
                match read_disk() {
                    Ok(None) if !recreate => {
                        if let Some(to) = document
                            .renamed_sibling(repo.as_deref(), &target)
                            .filter(|to| !open_paths.contains(to))
                        {
                            return Ok(SaveOutcome::Renamed(to));
                        }
                        recreate = true;
                        result = document.recreate_rope_target(
                            repo.as_deref(),
                            &target,
                            &text,
                            &invalid_utf8,
                        );
                        wrote = true;
                        if result.is_err() && document.conflict {
                            read_disk().ok().flatten()
                        } else {
                            None
                        }
                    }
                    Ok(disk) if document.conflict => disk,
                    _ => None,
                }
            } else {
                None
            };
            Ok::<_, anyhow::Error>(SaveOutcome::Finished {
                document,
                text,
                invalid_utf8,
                revision,
                wrote,
                recreate,
                result,
                external,
            })
        });
        self.saving.insert(path.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.saving.remove(&path);
                match editor_id {
                    Some(id)
                        if this
                            .files
                            .get(&path)
                            .is_none_or(|file| file.editor.entity_id() != id) =>
                    {
                        return;
                    }
                    None if this
                        .repository
                        .as_ref()
                        .zip(origin.as_ref())
                        .is_none_or(|(current, origin)| !Arc::ptr_eq(current, origin)) =>
                    {
                        return;
                    }
                    _ => {}
                }
                if let Ok(SaveOutcome::Renamed(to)) = result {
                    if this.tabs.index(&to).is_some() || this.files.contains_key(&to) {
                        this.show_error(
                            anyhow::anyhow!(t!("workspace.tree_destination_exists")),
                            window,
                            cx,
                        );
                    } else {
                        let affected = this.files_for_external_rename(&path);
                        this.relocate_tree_path(&path, &to, affected, window, cx);
                        if !to.is_absolute()
                            && let Some(parent) = to.parent()
                        {
                            this.refresh_tree_paths([parent.to_owned()], window, cx);
                        }
                        this.save_buffer(to, close, overwrite, window, cx);
                    }
                    cx.notify();
                    return;
                }
                // The write itself detects a file that changed on disk, so the
                // conflict can surface on the very first save. It then belongs
                // to the prompt, not to an error toast next to a dialog.
                let mut conflicted = false;
                let result = result.and_then(|outcome| {
                    let SaveOutcome::Finished {
                        document,
                        text,
                        invalid_utf8,
                        revision,
                        wrote,
                        recreate,
                        result,
                        external,
                    } = outcome
                    else {
                        unreachable!("Rename outcome is handled before updating the save result")
                    };
                    let repo = this.repository.as_ref();
                    if let Some(file) = this.files.get_mut(&path) {
                        file.document = document;
                        conflicted = file.document.conflict
                            && (external.is_some() || !file.missing && !recreate);
                        if result.is_ok() || external.is_some() {
                            file.missing = false;
                        } else if recreate && !file.missing {
                            file.missing = true;
                            file.pending_draft = true;
                            file.revision += 1;
                        }
                        file.external = external.map(|mut disk| {
                            let ext = if disk.large_file {
                                Rope::new()
                            } else {
                                disk.into_rope()
                            };
                            (disk.draft_baseline(), ext, disk.saved_invalid_utf8)
                        });
                        if let Err(error) = result {
                            if !path.is_absolute()
                                && repo.is_some_and(|repo| repo.ssh.is_some())
                                && !file.document.conflict
                            {
                                file.unconfirmed_save = Some((text, invalid_utf8));
                            }
                            return Err(error);
                        }
                        file.unconfirmed_save = None;
                        if file.large_file {
                            file.saved = Rope::new();
                            file.saved_revision = revision.unwrap_or(file.revision);
                            file.dirty = file.revision != file.saved_revision;
                            file.pending_draft = false;
                        } else {
                            file.saved = text.clone();
                            file.dirty = file.has_unsaved_changes();
                            if wrote {
                                file.pending_draft = true;
                                file.revision += 1;
                            }
                        }
                        if let Some(server) = &file.language_server {
                            server.document.saved(text);
                            language_service::DiagnosticSettler::flush(
                                &file.diagnostic_settler,
                                &file.editor,
                                cx,
                            );
                        }
                    } else {
                        result?;
                        if let Some(repo) = repo
                            && let Err(error) = this.store.discard_draft(repo, &path)
                        {
                            this.show_error(error, window, cx);
                        }
                    }
                    Ok((wrote, recreate))
                });
                this.queue_drafts(window, cx);
                if conflicted {
                    if this.tabs.active() == Some(&path) {
                        this.language_format = Task::ready(());
                    }
                    if close_from_dialog && this.confirming_close {
                        // The close was already being confirmed. A conflict is a
                        // new decision, so drop the pending close rather than
                        // stacking a second dialog on top of it.
                        this.cancel_tab_close(window, cx);
                        window.close_dialog(cx);
                    }
                    this.prompt_conflict(path, window, cx);
                } else {
                    match result {
                        Ok((wrote, recreate)) => {
                            if recreate && this.standalone && this.tabs.index(&path).is_some() {
                                this.sync_standalone_watcher(window, cx);
                            }
                            if wrote && !path.is_absolute() {
                                if docs::is_markdown(&path) {
                                    if let Some(file) = this.files.get(&path) {
                                        let title = markdown_titles::extract_rope_markdown_title(
                                            &file.saved,
                                        );
                                        this.markdown_titles.set_known(path.clone(), title);
                                    } else {
                                        this.markdown_titles
                                            .invalidate(|candidate| candidate == path.as_path());
                                    }
                                    this.invalidate_locator_titles(|candidate| {
                                        candidate == path.as_path()
                                    });
                                }
                                this.refresh_git_after_save(&path, window, cx);
                            }
                            if this.session.document.as_ref() == Some(&path) {
                                this.refresh_selected_document(window, cx);
                            }
                            if close && !this.tab_is_dirty(&path) {
                                if close_from_dialog {
                                    if this.confirming_close {
                                        this.finish_tab_close(&path, window, cx);
                                    }
                                } else {
                                    this.close_tabs(vec![path], window, cx);
                                }
                            }
                        }
                        Err(error) => toast::file_failure(
                            this,
                            toast::FileOperation::Save,
                            &path,
                            error,
                            window,
                            cx,
                        ),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Ask what to do with a draft that can no longer be saved over the file.
    ///
    /// The conflict is a state, not an event: the tab badge marks it, and this
    /// prompt is the only message it gets. Saving therefore never answers with
    /// an error toast next to a dialog, and the first save already asks, even
    /// when the write itself is what discovered the change on disk.
    fn prompt_conflict(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        let file = self.files.get(&path);
        let overwrite = file.filter(|file| !file.missing).and_then(|file| {
            file.external
                .as_ref()
                .map(|(digest, _, _)| *digest)
                .or_else(|| {
                    (file.document.edit_baseline() != file.document.draft_baseline())
                        .then(|| file.document.draft_baseline())
                })
        });
        window.open_dialog(cx, move |dialog, _, _| {
            let reload = workspace.clone();
            let reload_path = path.clone();
            let save = workspace.clone();
            let save_path = path.clone();
            dialog
                .centered()
                .width(px(480.))
                .close_button(false)
                .title(t!("workspace.conflict_title"))
                .on_ok(|_, _, _| true)
                .child(div().child(paths::display(&path)))
                .child(div().text_sm().child(t!("workspace.draft_conflict")))
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("keep-draft")
                                .primary()
                                .label(t!("workspace.keep_draft")),
                            false,
                            |window, cx| window.close_dialog(cx),
                        ))
                        .child(dialog_action_button(
                            action_button("reload-from-disk")
                                .secondary()
                                .label(t!("workspace.reload_from_disk")),
                            false,
                            move |window, cx| {
                                _ = reload.update(cx, |this, cx| {
                                    this.reload_from_disk(&reload_path, window, cx)
                                });
                                window.close_dialog(cx);
                            },
                        ))
                        .when_some(overwrite, |footer, expected| {
                            footer.child(
                                dialog_action_button(
                                    action_button("overwrite-disk")
                                        .secondary()
                                        .label(t!("workspace.overwrite_disk")),
                                    false,
                                    move |window, cx| {
                                        window.close_dialog(cx);
                                        _ = save.update(cx, |this, cx| {
                                            this.save_buffer(
                                                save_path.clone(),
                                                false,
                                                Some(expected),
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                )
                                .debug_selector(|| "overwrite-disk".into()),
                            )
                        }),
                )
        });
    }

    /// Drop the draft for `path` and load what is on disk now.
    fn reload_from_disk(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving.contains(path) {
            return;
        }
        let repo = self.repository.clone();
        if repo.is_none() && !self.standalone {
            return;
        }
        let Some(file) = self.files.get(path) else {
            return;
        };
        let editor = file.editor.clone();
        let revision = editor.read(cx).document_revision();
        let before = editor.read(cx).text().clone();
        let invalid_utf8 = editor.read(cx).invalid_utf8().clone();
        let target = path.to_owned();
        self.saving.insert(target.clone());
        cx.spawn_in(window, async move |this, cx| {
            let read_path = target.clone();
            let result = cx
                .background_spawn(async move {
                    let disk = Document::read_for_editor_sync(repo.as_deref(), &read_path)?
                        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
                    let reload = (!disk.large_file
                        && !disk.matches_editor_buffer(&before, &invalid_utf8))
                    .then(|| repo_sync::ReloadEdits::new(before, &disk.saved_text));
                    let reload_large = disk.large_file;
                    Ok::<_, anyhow::Error>((disk, reload, reload_large))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&target);
                let Some(file) = this
                    .files
                    .get_mut(&target)
                    .filter(|file| file.editor == editor)
                else {
                    return;
                };
                if editor.read(cx).document_revision() != revision || editor.read(cx).is_composing()
                {
                    this.sync_document_paths(vec![target], window, cx);
                    return;
                }
                let (disk, reload, reload_large) = match result {
                    Ok(document) => document,
                    Err(error) => {
                        toast::error(window, cx, format!("{error:#}"));
                        return;
                    }
                };
                file.apply_synced_document(disk, reload, reload_large, window, cx);
                this.queue_drafts(window, cx);
                if this.standalone
                    && this
                        .doc
                        .as_ref()
                        .is_some_and(|doc| doc.read(cx).path == target)
                {
                    this.capture_document_position(cx);
                    this.doc = None;
                    if this.view == WorkspaceView::Docs {
                        this.open_doc(target.clone(), None, window, cx);
                    }
                }
                if this.view == WorkspaceView::Editor && this.tabs.active() == Some(&target) {
                    this.watch_editor_git(window, cx);
                } else {
                    this.refresh_editor_commit_markers(&target, window, cx);
                }
                if let Some(panel) = &this.git {
                    panel.update(cx, |panel, cx| panel.repository_source_changed(target, cx));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_wrap(&mut self, _: &ToggleWrap, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == WorkspaceView::Git {
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| panel.toggle_wrap(window, cx));
            }
            return;
        }
        if self.view == WorkspaceView::Editor
            && let Some(file) = self.active_file()
        {
            let path = file.path.clone();
            self.set_file_wrap(&path, Some(!file.wrap), window, cx);
        }
    }

    fn set_file_wrap(
        &mut self,
        path: &Path,
        wrap: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || self.tabs.active() != Some(path)
            || !self.files.contains_key(path)
        {
            return;
        }
        let previous = self.session.file_wraps.get(path).copied();
        if previous == wrap {
            return;
        }
        let update_override = |overrides: &mut BTreeMap<PathBuf, bool>, value| {
            if let Some(value) = value {
                overrides.insert(path.to_owned(), value);
            } else {
                overrides.remove(path);
            }
        };
        update_override(&mut self.session.file_wraps, wrap);
        let saved = if self.standalone {
            if untitled::is_untitled(path) {
                Ok(())
            } else {
                self.store.set_standalone_file_wrap(path, wrap)
            }
        } else {
            self.session_revision += 1;
            self.flush_session(cx)
        };
        if let Err(error) = saved {
            update_override(&mut self.session.file_wraps, previous);
            self.show_error(error, window, cx);
            return;
        }
        let mut warn_slow_wrap = false;
        if let Some(file) = self.files.get_mut(path) {
            let was_wrapped = file.wrap;
            let default_wrap = if file.large_file {
                false
            } else {
                self.config.current().editor.soft_wrap
            };
            let next_wrap = wrap.unwrap_or(default_wrap);
            file.apply_wrap(next_wrap, window, cx);
            warn_slow_wrap = !was_wrapped && next_wrap && file.wrap_may_lag;
        }
        if warn_slow_wrap {
            let hint = shortcuts::hint(
                t!("workspace.wrap_slow_warning").as_ref(),
                "editor.toggle_wrap",
                cx,
            );
            toast::warning(window, cx, hint);
        }
        cx.notify();
    }

    fn active_file(&self) -> Option<&OpenFile> {
        self.tabs.active().and_then(|path| self.files.get(path))
    }

    fn file_editor_locked(&self, file: &OpenFile) -> bool {
        self.git_edit.contains(&file.path)
    }

    fn tab_is_dirty(&self, path: &Path) -> bool {
        if self.untitled_destinations.contains_key(path) {
            return true;
        }
        if let Some(file) = self.files.get(path) {
            file.is_dirty()
        } else {
            self.repository
                .as_ref()
                .is_some_and(|repo| self.store.has_draft(repo, path))
        }
    }

    /// Whether the tab needs attention because its disk state changed.
    fn tab_needs_attention(&self, path: &Path) -> bool {
        self.files.get(path).is_some_and(|file| {
            file.document.conflict || file.missing || file.document.disk_issue.is_some()
        })
    }

    fn activate_tab(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.index(path).is_some() {
            self.open_file(path.to_owned(), true, window, cx);
        }
    }

    fn finish_tab_selection(
        &mut self,
        previous: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_tab_selection_with_options(
            previous,
            self.tabs.active() == Some(self.tree_keyboard_path.as_path()),
            true,
            window,
            cx,
        );
    }

    fn finish_tab_selection_with_options(
        &mut self,
        previous: Option<&Path>,
        keep_tree_focus: bool,
        reveal_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.remember_editor_preview(&path);
        }
        let changed = self.tabs.active() != previous;
        if changed {
            self.cancel_vim_keys(cx);
            self.cancel_editor_preview_history();
            if let Some(file) = previous.and_then(|path| self.files.get_mut(path)) {
                file.vim.reset(&file.editor, cx);
                file.editor.update(cx, |editor, cx| {
                    editor.set_modal_editing(self.config.current().keyboard.vim_mode, cx);
                });
            }
            self.reset_markdown_scroll_follow(cx);
            self.language_rename = Task::ready(());
            self.language_format = Task::ready(());
            self.lsp_panel = None;
            if let Some(file) = previous.and_then(|path| self.files.get(path)) {
                file.editor.update(cx, |editor, cx| {
                    editor.cancel_scroll_navigation();
                    editor.dismiss_lsp_overlays(cx);
                });
            }
        }
        let active = self.tabs.active();
        if self.view == WorkspaceView::Editor && !self.confirming_close {
            let explicit_tree_focus = self
                .tree_reveal
                .as_ref()
                .is_some_and(|reveal| !reveal.from_active_tab && reveal.focus_tree);
            let keep_focus = self.locator.open
                || self.repository_overlay_open()
                || self.terminal_focused(window, cx)
                || explicit_tree_focus
                || (keep_tree_focus && self.tree_focus.is_focused(window))
                || (!reveal_tree && self.tree_focus.is_focused(window));
            if !keep_focus {
                self.focus_workspace_content(None, window, cx);
            }
            if active.is_some() {
                self.reveal_active_tab();
            }
            if reveal_tree {
                self.reveal_file_in_tree(window, cx);
            } else {
                self.tree_selected = active
                    .filter(|path| !path.is_absolute() && !untitled::is_untitled(path))
                    .map(Path::to_owned);
            }
            self.watch_editor_git(window, cx);
        }
        if let Some(active_path) = self.tabs.active().map(Path::to_owned)
            && conflict_editor::session_entry(
                self.conflict_session.as_ref(),
                self.repository.as_deref(),
                &active_path,
            )
            .is_some()
        {
            self.ensure_conflict_file_data(&active_path, window, cx);
        }
        cx.notify();
    }

    pub(super) fn reveal_in_file_tree(
        &mut self,
        path: PathBuf,
        directory: bool,
        expand_target: bool,
        focus_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository.is_none() || self.standalone || path.is_absolute() {
            return;
        }
        if self.view == WorkspaceView::Git {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        self.set_file_tree_visible(true);
        self.cancel_tree_operation_reveal();
        let target =
            repo_sync::TreeRevealTarget::explicit(path, directory, expand_target, focus_tree);
        if self.view == WorkspaceView::Docs {
            self.docs_tree_reveal = Some(target);
        } else {
            self.tree_reveal = Some(target);
        }
        self.resume_tree_reveal(window, cx);
        cx.notify();
    }

    fn focus_workspace_content(
        &self,
        fallback: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reading = self.active_editor_preview_mode() == EditorPreviewMode::Full;
        if self.active_file_information().is_some() {
            self.file_information_focus.focus(window, cx);
        } else if let Some((_, large)) = self.active_large_file() {
            large.read(cx).focus_handle(cx).focus(window, cx);
        } else if let Some(file) = self.active_file().filter(|_| !reading) {
            file.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        } else if self.tabs.active().is_some_and(|path| {
            self.images.contains_key(path)
                || (reading && self.preview_kind_for(path) == Some(PreviewKind::Svg))
        }) {
            self.image_viewer_focus.focus(window, cx);
        } else if reading && let Some(doc) = self.active_markdown_preview() {
            doc.update(cx, |doc, cx| doc.focus_content(window, cx));
        } else if let Some(fallback) = fallback.filter(|focus| self.focus.contains(focus, window)) {
            fallback.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    fn reveal_active_tab(&self) {
        if let Some(index) = self.tabs.active().and_then(|path| self.tabs.index(path)) {
            self.tab_scroll.scroll_to_item(index);
        }
    }

    fn keep_tab(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.tabs.keep(path) {
            cx.notify();
        }
    }

    fn cycle_tabs(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.active().and_then(|path| self.tabs.index(path)) {
            let count = self.tabs.paths().len();
            let next = if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            };
            let path = self.tabs.paths()[next].clone();
            self.activate_tab(&path, window, cx);
        }
    }

    fn close_active_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.close_tabs(vec![path], window, cx);
        }
    }

    fn show_error(&mut self, error: anyhow::Error, window: &mut Window, cx: &mut Context<Self>) {
        toast::error(window, cx, format!("{error:#}"));
    }

    fn close_tabs(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tabs_preferring(paths, None, window, cx);
    }

    fn close_tabs_preferring(
        &mut self,
        paths: Vec<PathBuf>,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.confirming_close || self.repository_ui.opening.is_some() {
            return;
        }
        self.vim.close_preference = preferred.and_then(|preferred| {
            self.tabs
                .active()
                .map(|active| (active.to_owned(), preferred))
        });
        if self
            .loading_file
            .as_ref()
            .is_some_and(|(path, _)| paths.contains(path))
        {
            self.cancel_file_open();
        }
        self.close_queue = paths
            .into_iter()
            .filter(|path| !self.saving.contains(path))
            .collect();
        let previous = self.tabs.active().map(Path::to_owned);
        self.drain_close_queue(previous.as_deref(), window, cx);
    }

    fn drain_close_queue(
        &mut self,
        previous: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut pending = None;
        while let Some(path) = self.close_queue.pop_front() {
            if self.tab_is_dirty(&path) {
                pending = Some(path);
                break;
            }
            self.remove_tab(&path, window, cx);
        }
        if let Some(path) = pending {
            self.confirm_tab_close(path, window, cx);
        } else if let Some(after) = self.after_tab_close.take() {
            match after {
                AfterTabClose::Window => {
                    if self.request_window_close(window, cx) {
                        window.remove_window();
                        return;
                    }
                }
                AfterTabClose::Repository {
                    location,
                    directory,
                    ssh,
                    open,
                } => {
                    self.restore_active_file(window, cx);
                    self.open_repository_with_directory(location, directory, ssh, open, window, cx);
                }
            }
        } else {
            if self.standalone {
                self.sync_standalone_title(window, cx);
                self.sync_standalone_watcher(window, cx);
                if self.tabs.paths().is_empty() {
                    if self.session.document.is_some() {
                        self.terminal_view_changed();
                        self.view = WorkspaceView::Docs;
                        app_menu::sync_app_menus(cx);
                    } else if self.request_window_close(window, cx) {
                        window.remove_window();
                        return;
                    }
                }
            }
            if previous != self.tabs.active()
                || (self.active_file().is_none()
                    && self.active_image_tab().is_none()
                    && self.active_file_information().is_none())
            {
                self.restore_active_file(window, cx);
            }
        }
        if self.tabs.paths().is_empty() {
            self.open_files_list = false;
        }
        self.reveal_active_tab();
        cx.notify();
    }

    fn remove_tab(&mut self, path: &Path, window: &mut Window, cx: &App) {
        if self.tabs.active() == Some(path) {
            self.language_format = Task::ready(());
            self.capture_active_file_position(cx);
        }
        self.tabs.close(path);
        if self
            .vim
            .close_preference
            .as_ref()
            .is_some_and(|(closing, _)| closing == path)
            && let Some((_, preferred)) = self.vim.close_preference.take()
            && self.tabs.index(&preferred).is_some()
        {
            self.tabs.open(preferred, true);
        }
        self.files.remove(path);
        self.large_files.remove(path);
        self.untitled_titles.remove(path);
        self.untitled_destinations.remove(path);
        self.file_information.remove(path);
        self.remove_image_tab(path, window);
        self.forget_editor_preview(path);
    }

    fn confirm_tab_close(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_file_open();
        self.confirming_close = true;
        if let Some(file) = self.active_file() {
            file.editor
                .update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
        }
        self.open_files_list = false;
        let workspace = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let locked = workspace
                .read_with(cx, |this, _| {
                    this.files.get(&path).is_some_and(|file| {
                        file.document.conflict || file.document.disk_issue.is_some()
                    })
                })
                .unwrap_or_default();
            let cancel = workspace.clone();
            let confirm = workspace.clone();
            let confirm_path = path.clone();
            let discard = workspace.clone();
            let save = workspace.clone();
            let discard_path = path.clone();
            let save_path = path.clone();
            dialog
                .centered()
                .width(px(480.))
                .close_button(false)
                .title(t!("workspace.unsaved_changes"))
                .on_ok(move |_, window, cx| {
                    if !locked {
                        _ = confirm.update(cx, |this, cx| {
                            this.resolve_tab_close(&confirm_path, true, window, cx)
                        });
                    }
                    false
                })
                .on_cancel(move |_, window, cx| {
                    _ = cancel.update(cx, |this, cx| this.cancel_tab_close(window, cx));
                    true
                })
                .child(
                    div().child(
                        workspace
                            .read_with(cx, |this, _| this.display_file_path(&path))
                            .unwrap_or_else(|_| paths::display(&path)),
                    ),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-tab-close")
                                .secondary()
                                .label(t!("common.cancel")),
                            false,
                            {
                                let workspace = workspace.clone();
                                move |window, cx| {
                                    _ = workspace
                                        .update(cx, |this, cx| this.cancel_tab_close(window, cx));
                                    window.close_dialog(cx);
                                }
                            },
                        ))
                        .child(dialog_action_button(
                            action_button("discard-tab")
                                .danger()
                                .label(t!("workspace.discard_changes")),
                            false,
                            move |window, cx| {
                                _ = discard.update(cx, |this, cx| {
                                    this.resolve_tab_close(&discard_path, false, window, cx)
                                });
                            },
                        ))
                        .child(dialog_action_button(
                            action_button("save-and-close-tab")
                                .primary()
                                .label(t!("workspace.save_and_close")),
                            locked,
                            move |window, cx| {
                                _ = save.update(cx, |this, cx| {
                                    this.resolve_tab_close(&save_path, true, window, cx)
                                });
                            },
                        )),
                )
        });
    }

    fn cancel_tab_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirming_close = false;
        self.vim.close_preference = None;
        self.after_tab_close = None;
        self.close_queue.clear();
        if self.active_file().is_none()
            && self.active_image_tab().is_none()
            && self.active_file_information().is_none()
        {
            self.restore_active_file(window, cx);
        }
        cx.notify();
    }

    fn resolve_tab_close(
        &mut self,
        path: &Path,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving.contains(path) {
            return;
        }
        if save {
            if untitled::is_untitled(path) {
                self.save_new_file(path.to_owned(), true, window, cx);
            } else {
                self.start_save(path.to_owned(), true, window, cx);
            }
            return;
        }
        let result = {
            let mut draft = self
                .files
                .get(path)
                .map(|file| (file.revision, file.draft_write.lock().unwrap()));
            let result = if untitled::is_untitled(path) {
                Ok(())
            } else {
                self.repository.as_ref().map_or_else(
                    || self.store.discard_local_editor_draft(path),
                    |repo| self.store.discard_draft(repo, path),
                )
            };
            if result.is_ok()
                && let Some((revision, write)) = draft.as_mut()
            {
                write.revision = *revision;
                write.result = None;
            }
            result
        };
        if let Err(error) = result {
            self.show_error(error, window, cx);
            cx.notify();
            return;
        }
        self.finish_tab_close(path, window, cx);
    }

    fn finish_tab_close(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.confirming_close = false;
        window.close_dialog(cx);
        let previous = self.tabs.active().map(Path::to_owned);
        self.remove_tab(path, window, cx);
        self.drain_close_queue(previous.as_deref(), window, cx);
    }

    fn topbar(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        project_gradient: bool,
    ) -> impl IntoElement {
        let actions = self.topbar_actions(cx, colors);
        let row = if self.repository.is_some() {
            centered_topbar(cx.entity(), actions, colors).into_any_element()
        } else {
            let row = h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .pr_2()
                .child(self.repository_trigger(window, cx, colors, None));
            #[cfg(not(target_os = "macos"))]
            let row = row.child(self.titlebar_app_menu(cx, colors));
            row.child(div().flex_1()).child(actions).into_any_element()
        };
        TitleBar::new()
            .on_close_window(cx.listener(|this, _, window, cx| {
                if this.request_window_close(window, cx) {
                    window.remove_window();
                }
            }))
            .h(TOPBAR_HEIGHT)
            .bg(if project_gradient {
                colors.titlebar.opacity(0.)
            } else {
                colors.titlebar
            })
            .border_0()
            .child(row)
    }

    fn topbar_navigation(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        subtitles: bool,
    ) -> Div {
        topbar_segments(colors)
            .child(
                nav_item(
                    "nav-docs",
                    t!("common.docs"),
                    subtitles.then(|| "Markdown".into()),
                    self.view == WorkspaceView::Docs,
                    window,
                    cx,
                    colors,
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_view_from_topbar(WorkspaceView::Docs, window, cx)
                })),
            )
            .child(
                nav_item(
                    "nav-workspace",
                    t!("common.workspace"),
                    subtitles.then(|| t!("workspace.code").into()),
                    self.view == WorkspaceView::Editor,
                    window,
                    cx,
                    colors,
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_view_from_topbar(WorkspaceView::Editor, window, cx)
                })),
            )
            .child(
                nav_item(
                    "nav-git",
                    "Git",
                    subtitles.then(|| t!("git.history_nav").into()),
                    self.view == WorkspaceView::Git,
                    window,
                    cx,
                    colors,
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.switch_view(WorkspaceView::Git, window, cx)
                })),
            )
    }

    fn topbar_actions(&self, cx: &Context<Self>, colors: Palette) -> Div {
        titlebar_actions()
            .debug_selector(|| "workspace-topbar-actions".into())
            .gap(px(4.))
            .when(self.repository.is_some(), |tools| {
                tools
                    .child(
                        icon_button(
                            "quick-locate",
                            Icon::new(IconName::LocateFixed).text_color(colors.locator_icon),
                            shortcuts::hint(
                                t!("locator.action").as_ref(),
                                "workspace.open_locator",
                                cx,
                            ),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.open_locator(window, cx))),
                    )
                    .child(self.theme_button(cx, colors))
            })
            .child(self.messages_button(cx, colors))
    }

    pub(super) fn theme_button(&self, cx: &Context<Self>, colors: Palette) -> Button {
        let theme = self.config.current().appearance.theme;
        icon_button(
            "theme",
            theme.icon().text_color(colors.topbar_action_icon),
            t!("settings.theme_label", theme = theme.label()).into_owned(),
        )
        .tooltip(
            t!(
                "settings.theme_switch",
                current = theme.label(),
                next = theme.next().label()
            )
            .into_owned(),
        )
        .on_click(cx.listener(Self::cycle_theme))
    }

    fn file_find_history(
        &self,
    ) -> Rc<dyn gpui_component::input::SearchHistory<gpui_component::input::FindHistoryEntry>> {
        self.store.search_history(
            self.repository.as_ref().map(|repo| repo.storage_key()),
            "file_find",
        )
    }

    fn find(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == WorkspaceView::Git {
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| panel.find(window, cx));
            }
        } else if self.view == WorkspaceView::Docs {
            if let Some(doc) = &self.doc {
                doc.update(cx, |doc, cx| doc.find(window, cx));
            }
        } else if self.active_editor_preview_mode() == EditorPreviewMode::Full {
            if let Some(doc) = self.active_markdown_preview() {
                doc.update(cx, |doc, cx| doc.find(window, cx));
            }
        } else if let Some(file) = self.active_file() {
            file.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
            window.dispatch_action(Box::new(Search), cx);
        }
    }

    fn navigate_find_match(&self, previous: bool, window: &Window, cx: &mut Context<Self>) {
        if let Some(reader) = self
            .active_markdown_preview()
            .filter(|reader| reader.read(cx).content_focused(window, cx))
        {
            reader.update(cx, |reader, cx| reader.step_find_match(previous, cx));
            return;
        }
        let Some(file) = self.active_file().filter(|file| {
            let editor = file.editor.read(cx);
            editor.focus_handle(cx).is_focused(window)
        }) else {
            cx.propagate();
            return;
        };
        file.editor.update(cx, |editor, cx| {
            if !editor.navigate_search_from_editor(previous, cx) {
                cx.propagate();
            }
        });
    }

    fn sidebar(
        &self,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        gradient: Option<PaneGradient>,
        corner: Pixels,
    ) -> impl IntoElement {
        let rows = self.rows.clone();
        let in_workspace = self.view == WorkspaceView::Editor;
        let drag_repo = self
            .repository
            .as_ref()
            .filter(|_| self.tree_drag_available())
            .cloned();
        let repository = self.repository.clone();
        let associations = self.config.file_associations.clone();
        let status = self.tree_status.clone();
        let inline = self.tree_edit.as_ref().and_then(|edit| {
            let (index, depth, replace) = edit.row(&rows)?;
            let guides = if replace {
                rows[index].guides
            } else if depth == 0 {
                file_tree::TreeGuides::default()
            } else {
                let has_children = rows.get(index).is_some_and(|row| row.depth == depth);
                file_tree::TreeGuides::new(
                    rows[index - 1].guides.continuing(),
                    depth,
                    !has_children,
                )
            };
            Some((index, depth, replace, guides))
        });
        let row_count = rows.len() + usize::from(inline.is_some_and(|(_, _, replace, _)| !replace));
        let tree_focused = self.tree_focus.is_focused(window);
        let keyboard_info = tree_focused
            .then(|| self.vim.tree_info_card(&self.tree_keyboard_path))
            .flatten();
        let active = if tree_focused {
            Some(self.tree_keyboard_path.clone())
        } else if self.view == WorkspaceView::Docs {
            self.session.document.clone()
        } else {
            self.tabs.active().map(Path::to_owned)
        };
        let weak = cx.entity().downgrade();
        let root_menu = weak.clone();
        let drop_hover: tree_transfer::DropHover = Rc::default();
        let active_drop_target = if in_workspace && cx.has_active_drag() {
            self.tree_drop_target.as_ref().map(|(dir, _)| dir.clone())
        } else {
            None
        };
        let repo_name = self
            .repository
            .as_ref()
            .map(|repo| repo.name.clone())
            .unwrap_or_default();
        let frame = self.tree_motion.borrow_mut().frame(
            &rows,
            |row| row.entry.path.clone(),
            inline.is_none(),
            window,
            cx,
        );
        self.tree_motion.borrow_mut().apply_collapse_reveal(
            frame.as_deref(),
            row_count,
            &self.tree_scroll,
        );
        // Keep the inline create/rename field clear of the overlay while it has focus.
        let sticky_enabled =
            self.config.current().appearance.file_tree_sticky_scroll && inline.is_none();
        let sticky = sticky_enabled.then(|| {
            tree_sticky_scroll::overlay(
                rows.clone(),
                frame.clone(),
                self.tree_scroll.0.borrow().base_handle.clone(),
                weak.clone(),
                active.clone(),
                in_workspace,
                drop_hover.clone(),
                active_drop_target.clone(),
                colors,
                gradient.clone(),
            )
        });
        let row_height = tree_motion::row_height(window);
        let reveal_row = self
            .tree_motion
            .borrow_mut()
            .row_to_reveal(&self.tree_scroll, frame.is_some())
            .and_then(|index| {
                let row = match &frame {
                    Some(frame) => frame.row_span(index)?,
                    None => (row_height * index, row_height),
                };
                let content_height = frame
                    .as_ref()
                    .map_or(row_height * row_count, |frame| frame.height());
                Some((row, content_height, rows.get(index)?.depth))
            });
        let reveal_scroll = self.tree_scroll.0.borrow().base_handle.clone();
        let rows = frame.as_ref().map_or(rows, |frame| frame.rows.clone());
        let show_doc_titles =
            self.view == WorkspaceView::Docs && self.session.panels.docs_tree_titles;
        let horizontal =
            self.config.current().appearance.file_tree_horizontal_scroll && inline.is_none();
        let content_width = if horizontal {
            width.max(self.tree_horizontal.content_width(
                &rows,
                show_doc_titles.then_some((
                    self.markdown_titles.cache.as_ref(),
                    self.markdown_titles.version,
                )),
                window,
                cx,
            ))
        } else {
            width
        };
        let scrollbar_height = if content_width > width {
            px(10.)
        } else {
            px(0.)
        };
        let formats = self.file_formats.clone();
        let doc_titles = self.markdown_titles.cache.clone();
        let tree_hover_edge = Rc::new(Cell::new(None));
        let hover_edge = tree_hover_edge.clone();
        let viewport_geometry = canvas(
            move |bounds, _, _| {
                tree_hover_edge.set(Some(bounds));
                if let Some((row, content_height, depth)) = reveal_row {
                    let height = bounds.size.height;
                    let sticky_rows = if sticky_enabled {
                        tree_sticky_scroll::row_limit(height, row_height).min(depth)
                    } else {
                        0
                    };
                    let (top, row_size) = row;
                    let context = row_height * 2.;
                    scroll_row_with_context(
                        &reveal_scroll,
                        top..top + row_size,
                        height,
                        (content_height - height).max(px(0.)),
                        row_height * sticky_rows,
                        (context, context),
                    );
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0();

        let probe_paths = Rc::new(RefCell::new(Vec::new()));
        let probed = self.file_probes.checked.clone();
        let title_probe_paths = Rc::new(RefCell::new(Vec::new()));
        let font_size = px(file_name_font_size(cx));
        let row_drop_hover = drop_hover.clone();
        let row_drop_target = active_drop_target.clone();
        let list = tree_motion::tree_list(
            cx.entity(),
            "file-tree",
            row_count,
            &self.tree_scroll,
            horizontal,
            frame,
            move |index, visual, cx| {
                let mut row_index = index;
                let mut editing = false;
                if let Some((edit_index, depth, replace, guides)) = inline {
                    editing = index == edit_index;
                    if editing && !replace {
                        return weak
                            .read_with(cx, |this, _| {
                                this.tree_edit.as_ref().map(|edit| {
                                    edit.element(
                                        file_tree::tree_row_base(
                                            "workspace-tree-edit".into(),
                                            depth,
                                            guides,
                                            colors.muted,
                                        ),
                                        colors,
                                        font_size,
                                        this.tree_busy,
                                        weak.clone(),
                                    )
                                })
                            })
                            .ok()
                            .flatten();
                    }
                    if index > edit_index && !replace {
                        row_index -= 1;
                    }
                }
                let row = &rows[row_index];
                let entry = row.entry.clone();
                let directory = entry.directory;
                if in_workspace
                    && !editing
                    && !directory
                    && !entry.symlink
                    && !visual.exiting
                    && !formats.contains_key(&entry.path)
                    && !probed.borrow().contains(&entry.path)
                    && language_for(&entry.path) == "text"
                    && !crate::image_viewer::is_image(&entry.path)
                    && !audio_preview::is_audio(&entry.path)
                    && let Some(repo) = &repository
                {
                    let mut paths = probe_paths.borrow_mut();
                    if paths.is_empty() {
                        let pending = probe_paths.clone();
                        let repo = repo.clone();
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let paths = std::mem::take(&mut *pending.borrow_mut());
                            _ = weak.update(cx, |this, cx| {
                                if this
                                    .repository
                                    .as_ref()
                                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                                {
                                    this.probe_visible_files(paths, cx);
                                }
                            });
                        });
                    }
                    paths.push(entry.path.clone());
                }
                if show_doc_titles
                    && !editing
                    && !directory
                    && !entry.symlink
                    && !visual.exiting
                    && docs::is_markdown(&entry.path)
                    && !doc_titles.contains_key(&entry.path)
                    && let Some(repo) = &repository
                {
                    let mut paths = title_probe_paths.borrow_mut();
                    if paths.is_empty() {
                        let pending = title_probe_paths.clone();
                        let repo = repo.clone();
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let paths = std::mem::take(&mut *pending.borrow_mut());
                            _ = weak.update(cx, |this, cx| {
                                if this
                                    .repository
                                    .as_ref()
                                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                                {
                                    this.probe_visible_markdown_titles(paths, cx);
                                }
                            });
                        });
                    }
                    paths.push(entry.path.clone());
                }
                let selected = active.as_ref() == Some(&entry.path);
                let dimmed = row.dimmed && !selected;
                let view = weak.clone();
                let clicked = entry.clone();
                let row_id = format!("workspace-tree-row:{}", paths::display(&entry.path));
                let name = if show_doc_titles && !directory && !entry.symlink {
                    doc_titles
                        .get(&entry.path)
                        .and_then(|title| title.as_ref())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| file_name(&entry.path).to_owned())
                } else {
                    file_name(&entry.path).to_owned()
                };
                let status_color = in_workspace
                    .then(|| status.decoration_color(&entry, colors, cx))
                    .flatten();
                let directory_color = file_tree::directory_icon_color(row, selected, colors);
                let entry_icon = if directory {
                    folder_icons::folder_icon(&entry.path, row.expanded, directory_color, colors)
                } else if entry.symlink {
                    icon(
                        IconName::Link,
                        if selected {
                            colors.accent
                        } else {
                            colors.muted
                        },
                        file_tree::TREE_ICON_SIZE,
                    )
                    .into_any_element()
                } else {
                    file_type_icon(
                        repository.as_deref(),
                        &associations,
                        &entry.path,
                        formats.get(&entry.path).copied(),
                        colors,
                        file_tree::TREE_ICON_SIZE,
                    )
                    .into_any_element()
                };
                if editing {
                    return weak
                        .read_with(cx, |this, _| {
                            this.tree_edit.as_ref().map(|edit| {
                                let row = file_tree::tree_row_base(
                                    "workspace-tree-edit".into(),
                                    row.depth,
                                    row.guides,
                                    colors.muted,
                                )
                                .child(entry_icon);
                                edit.element(row, colors, font_size, this.tree_busy, weak.clone())
                            })
                        })
                        .ok()
                        .flatten();
                }
                let element = file_tree::tree_row(row_id, row, selected, colors)
                    .cursor_pointer()
                    .when(
                        in_workspace
                            && !directory
                            && !entry.symlink
                            && audio_preview::is_audio(&entry.path),
                        |row| {
                            row.on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                        },
                    )
                    .on_click(move |event, window, cx| {
                        _ = view.update(cx, |this, cx| {
                            this.tree_click(clicked.clone(), event, window, cx)
                        });
                    })
                    .child(entry_icon)
                    .child(
                        div()
                            .min_w_0()
                            .when(horizontal, |name| name.whitespace_nowrap().flex_shrink_0())
                            .when(!horizontal, |name| name.truncate())
                            .text_size(font_size)
                            .when(dimmed, |name| name.text_color(colors.muted))
                            .when_some(status_color, |name, color| name.text_color(color))
                            .child(name),
                    );
                let info = (!directory).then(|| {
                    hover_info::FileInfo::new(weak.clone(), entry.path.clone())
                        .at_tree_edge(hover_edge.clone())
                });
                let element = if let Some(card) = &keyboard_info {
                    if let Some(info) = info.filter(|_| selected && !visual.exiting) {
                        info.attach_keyboard(element, card.clone())
                    } else {
                        element
                    }
                } else if in_workspace
                    && !directory
                    && !entry.symlink
                    && crate::image_viewer::is_image(&entry.path)
                    && let Some(repo) = repository.clone()
                {
                    let path = entry.path.clone();
                    image_preview::hover_image(
                        element,
                        None,
                        move || {
                            let cache = crate::resource_cache::ResourceCache::for_desktop();
                            repo.read_workspace_image(&path, false, cache.as_ref())
                        },
                        entry.path.clone(),
                        info,
                    )
                } else if let Some(info) = info {
                    info.attach(element, Placement::Right)
                } else {
                    element
                };
                Some(if in_workspace {
                    let drop_dir = if entry.directory {
                        entry.path.clone()
                    } else {
                        entry.path.parent().unwrap_or(Path::new("")).to_owned()
                    };
                    let parent_drop_highlight =
                        entry.directory && row_drop_target.as_ref() == Some(&entry.path);
                    let element = element.when(parent_drop_highlight, |row| {
                        row.bg(colors.accent.opacity(0.18))
                    });
                    let element =
                        tree_transfer::tree_drag_source(element, &entry, drag_repo.as_ref());
                    let drop_zone = if entry.directory {
                        tree_transfer::DropZone::Directory
                    } else {
                        tree_transfer::DropZone::File
                    };
                    let element = tree_transfer::tree_drop_target(
                        element,
                        drop_dir,
                        drop_zone,
                        row_drop_hover.clone(),
                        weak.clone(),
                        colors,
                    );
                    file_tree::tree_menu(element, Some(entry), weak.clone())
                } else {
                    file_tree::document_tree_menu(element, Some(entry), weak.clone())
                })
            },
        );
        v_flex()
            .id("workspace-file-tree-pane")
            .relative()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .track_focus(&self.tree_focus)
            .key_context(
                match (in_workspace, self.config.current().keyboard.vim_mode) {
                    (true, true) => "FileTree WorkspaceFileTree VimTree",
                    (false, true) => "FileTree VimTree",
                    (true, false) => "FileTree WorkspaceFileTree",
                    (false, false) => "FileTree",
                },
            )
            .on_action(
                cx.listener(|this, action: &file_tree::OpenTreeFile, window, cx| {
                    this.open_tree_file(action.preview, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &file_tree::NavigateTree, window, cx| {
                    this.navigate_tree(*action, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &file_tree::CopyTreeRelativePath, window, cx| {
                    this.copy_tree_relative_path(window, cx);
                }),
            )
            .when(in_workspace, |pane| {
                pane.on_action(
                    cx.listener(|this, _: &file_tree::RenameTreeEntry, window, cx| {
                        this.tree_key_action(file_tree::TreeAction::Rename, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &file_tree::DeleteTreeEntry, window, cx| {
                        this.tree_key_action(file_tree::TreeAction::Delete, window, cx);
                    }),
                )
                .on_action(cx.listener(|this, _: &file_tree::RefreshTree, window, cx| {
                    this.tree_key_action(file_tree::TreeAction::Refresh, window, cx);
                }))
                .on_drop(|_: &ExternalPaths, _, _| {})
                .on_action(
                    cx.listener(|this, _: &tree_transfer::CopyTreeEntry, window, cx| {
                        this.tree_key_copy(false, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &tree_transfer::CutTreeEntry, window, cx| {
                        this.tree_key_copy(true, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &tree_transfer::PasteTreeEntry, window, cx| {
                        this.tree_key_paste(false, window, cx);
                    }),
                )
                .on_action(cx.listener(
                    |this, _: &tree_transfer::MoveTreeClipboard, window, cx| {
                        this.tree_key_paste(true, window, cx);
                    },
                ))
            })
            .child({
                let header = h_flex()
                    .id("workspace-tree-header")
                    .h(px(40.))
                    .px_3()
                    .child(div().flex_1().font_semibold().text_size(px(12.5)).child(
                        if self.view == WorkspaceView::Docs {
                            t!("common.docs")
                        } else {
                            t!("common.workspace")
                        },
                    ))
                    .when(
                        self.view == WorkspaceView::Docs
                            && self.docs_tree_loading
                            && !self.docs_tree_complete,
                        |header| {
                            header.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(colors.muted)
                                    .child(t!("docs.loading_tree")),
                            )
                        },
                    )
                    .when(self.view == WorkspaceView::Docs, |header| {
                        header.child(
                            icon_button(
                                "toggle-docs-tree-titles",
                                IconName::Type,
                                if show_doc_titles {
                                    t!("docs.show_file_names")
                                } else {
                                    t!("docs.show_titles")
                                },
                            )
                            .debug_selector(|| "toggle-docs-tree-titles".into())
                            .selected(show_doc_titles)
                            .when(show_doc_titles, |button| {
                                button
                                    .text_color(colors.accent)
                                    .bg(colors.accent.alpha(0.15))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session.panels.docs_tree_titles =
                                    !this.session.panels.docs_tree_titles;
                                this.session_revision += 1;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        icon_button(
                            "collapse",
                            IconName::ListCollapse,
                            t!("workspace.collapse_all"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tree_motion.get_mut().start();
                            if this.view == WorkspaceView::Docs {
                                this.docs_expanded.clear();
                                this.docs_tree_reveal = None;
                            } else {
                                this.expanded.clear();
                                this.tree_reveal = None;
                                this.cancel_tree_operation_reveal();
                            }
                            this.rebuild_tree();
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_button(
                            "hide-file-tree",
                            IconName::PanelLeftClose,
                            t!("workspace.hide_file_tree"),
                        )
                        .debug_selector(|| "hide-file-tree".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_file_tree_visible(false);
                            cx.notify();
                        })),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus_tree(PathBuf::new(), window, cx);
                    }));
                if in_workspace {
                    let header = tree_transfer::tree_drop_target(
                        header,
                        PathBuf::new(),
                        tree_transfer::DropZone::Directory,
                        drop_hover.clone(),
                        root_menu.clone(),
                        colors,
                    );
                    file_tree::tree_menu(header, None, root_menu.clone())
                } else {
                    file_tree::document_tree_menu(header, None, root_menu.clone())
                }
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb(scrollbar_height)
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(viewport_geometry)
                            .child(
                                div()
                                    .id("workspace-file-tree-viewport")
                                    .debug_selector(|| "workspace-file-tree-viewport".into())
                                    .size_full()
                                    .when(horizontal, |viewport| {
                                        viewport
                                            .overflow_x_scroll()
                                            .restrict_scroll_to_axis()
                                            .track_scroll(&self.tree_horizontal.handle)
                                    })
                                    .child(
                                        div()
                                            .relative()
                                            .w(content_width)
                                            .h_full()
                                            .flex_shrink_0()
                                            // Scale wheel input before it reaches the viewport scroller.
                                            .when(scrollbar_height > px(0.), |content| {
                                                content.on_scroll(
                                                    cx.listener(Self::scroll_tree_with_wheel),
                                                )
                                            })
                                            .child(if in_workspace {
                                                let root_area = tree_transfer::tree_drop_target(
                                                    div()
                                                        .id("workspace-tree-root-menu")
                                                        .size_full()
                                                        .when(
                                                            active_drop_target.as_deref()
                                                                == Some(Path::new("")),
                                                            |el| {
                                                                el.bg(colors.accent.opacity(0.06))
                                                                    .border_1()
                                                                    .border_color(
                                                                        colors.accent.opacity(0.35),
                                                                    )
                                                            },
                                                        )
                                                        .child(list),
                                                    PathBuf::new(),
                                                    tree_transfer::DropZone::RootContainer,
                                                    drop_hover.clone(),
                                                    root_menu.clone(),
                                                    colors,
                                                );
                                                file_tree::tree_menu(
                                                    root_area,
                                                    None,
                                                    root_menu.clone(),
                                                )
                                            } else {
                                                list.into_any_element()
                                            })
                                            .children(sticky),
                                    ),
                            )
                            .when(in_workspace, |pane| {
                                pane.child(tree_transfer::drop_indicator_overlay(
                                    drop_hover,
                                    self.tree_drop_target.clone(),
                                    repo_name,
                                    root_menu,
                                    colors,
                                    cx,
                                ))
                            })
                            .child(
                                div().absolute().inset_0().child(
                                    pane_scrollbar(&self.tree_scroll)
                                        .id("workspace-file-tree-scroll")
                                        .viewport_from_layout(),
                                ),
                            ),
                    )
                    .when(scrollbar_height > px(0.), |body| {
                        body.child(
                            div().absolute().inset_0().child(
                                pane_scrollbar(&self.tree_horizontal.handle)
                                    .id("workspace-file-tree-horizontal-scroll")
                                    .axis(ScrollbarAxis::Horizontal)
                                    .mode(ScrollbarMode::Always)
                                    .viewport_from_layout(),
                            ),
                        )
                    }),
            )
            .child(panel_resize(
                "workspace-tree-resize",
                HandleEdge::Trailing,
                FILE_TOOLBAR_HEIGHT,
            ))
            .when(gradient.is_some(), |pane| {
                pane.child(project_gradient::pane_divider(
                    corner,
                    colors.border,
                    cx.theme().mode,
                ))
            })
            .when(gradient.is_none(), |pane| {
                pane.child(pane_edge(
                    HandleEdge::Trailing,
                    FILE_TOOLBAR_HEIGHT,
                    cx.theme().mode,
                ))
            })
    }

    fn editor_font_family(&self, cx: &App) -> SharedString {
        self.editor_font
            .clone()
            .unwrap_or_else(|| cx.theme().mono_font_family.clone())
    }

    fn source_font(&self, cx: &App) -> Font {
        let mut font = gpui::font(self.editor_font_family(cx));
        font.features = code_font_features(self.config.current().editor.ligatures);
        font
    }

    fn content(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        corner: Pixels,
    ) -> Stateful<Div> {
        let editor_background =
            code_theme::surface(self.config.current().appearance.code_theme, cx.theme().mode);
        let maximum = terminal::maximum_height(window);
        let mut terminal = self.terminal_panel(maximum, colors, corner, cx);
        let maximized = self.terminal_maximized();
        let mut main = v_flex().relative().flex_1().min_w_0().min_h_0().h_full();
        if let Some(conflict_path) = self.active_special_conflict().map(Path::to_owned) {
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(conflict_editor::render_special_conflict_view(
                    self,
                    &conflict_path,
                    conflict_editor::ConflictToolbarHost::Workspace,
                    Default::default(),
                    colors,
                    cx,
                ))
                .children(if maximized { None } else { terminal.take() });
        } else if let Some((path, image)) = self.active_image_tab()
            && self.preview_kind_for(path) != Some(editor_preview::PreviewKind::Svg)
        {
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.image_tab_content(path, image, cx, colors));
        } else if let Some((path, details)) = self.active_file_information() {
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.file_information_content(path, details, cx, colors))
                .children(if maximized { None } else { terminal.take() });
        } else if let Some((_, large)) = self.active_large_file() {
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(div().flex_1().min_h_0().w_full().child(large.clone()))
                .children(if maximized { None } else { terminal.take() });
        } else if let Some(file) = self.active_file() {
            let path = &file.path;
            let name = file_name(path).to_owned();
            let language_server = file
                .language_server
                .as_ref()
                .filter(|_| !file.missing)
                .map(|server| Arc::downgrade(&server.document));
            let locked = self.file_editor_locked(file);
            let is_conflicted = file.conflict.active;
            let source =
                editor_scroll_viewport(&file.editor, editor_background, !self.locator.open)
                    .debug_selector(|| "workspace-editor".into())
                    .when(is_conflicted, |pane| {
                        pane.key_context("ConflictEditor")
                            .on_action(cx.listener(Self::next_conflict_action))
                            .on_action(cx.listener(Self::previous_conflict_action))
                            .on_action(cx.listener(Self::mark_active_conflict_resolved_action))
                    })
                    .when(
                        !locked && !maximized && self.tree_drag_available(),
                        |pane| pane.on_drop(cx.listener(Self::drop_tree_path_in_editor)),
                    )
                    .capture_any_mouse_down(cx.listener(Self::begin_source_click))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::end_source_click))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_source_click))
                    .on_action(CopyPathAndLine::copy)
                    .on_action(cx.listener(Self::copy_code_screenshot))
                    .on_action(cx.listener(Self::close_editor_git_hunk))
                    .on_action(cx.listener(|this, _: &ClearCommitMarkers, _, cx| {
                        this.clear_editor_commit_markers(cx);
                    }))
                    .on_action(cx.listener(|this, _: &ViewFileGitHistory, window, cx| {
                        this.open_editor_git_history(false, window, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &ViewSelectionGitHistory, window, cx| {
                            this.open_editor_git_history(true, window, cx);
                        }),
                    )
                    .on_action(cx.listener(Self::show_signature_help))
                    .on_action(cx.listener(Self::next_diagnostic))
                    .on_action(cx.listener(Self::previous_diagnostic))
                    .capture_key_down(cx.listener(Self::dismiss_signature_help))
                    .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                        if !action.secondary && !action.shift {
                            this.block_pending_completion_acceptance(window, cx);
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                        this.block_pending_completion_acceptance(window, cx);
                    }))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        Editor::new(&file.editor)
                            .text_size(px(self.config.current().editor.font_size as f32))
                            .line_height(relative(self.config.current().editor.line_height as f32))
                            .font_family(self.editor_font_family(cx))
                            .font_features(code_font_features(
                                self.config.current().editor.ligatures,
                            ))
                            .appearance(false)
                            .bordered(false)
                            .readonly(locked)
                            .size_full()
                            .aria_label(name)
                            .map(|editor| {
                                let workspace = cx.weak_entity();
                                let git = self.repository.is_some() && !file.path.is_absolute();
                                let path = file.path.clone();
                                let editor_state = file.editor.clone();
                                editor.extend_context_menu(move |menu, window, app| {
                                    let editor = editor_state.read(app);
                                    let mut menu = if language_server
                                        .as_ref()
                                        .and_then(|document| document.upgrade())
                                        .is_some_and(|document| document.supports_references())
                                    {
                                        menu.menu_with_icon(
                                            t!("lsp.find_references"),
                                            IconName::Search,
                                            Box::new(FindReferences),
                                        )
                                    } else {
                                        menu
                                    };
                                    if git {
                                        let mut actions = NativeMenu::new()
                                            .menu(
                                                t!("git.view_file_history"),
                                                Box::new(ViewFileGitHistory),
                                            )
                                            .menu_with_disabled(
                                                t!("git.view_selection_history"),
                                                editor.selected_range().is_empty()
                                                    || editor.is_composing(),
                                                Box::new(ViewSelectionGitHistory),
                                            );
                                        if workspace
                                            .read_with(app, |workspace, _| {
                                                workspace.commit_markers.active()
                                            })
                                            .unwrap_or(false)
                                        {
                                            actions = actions.separator().menu(
                                                t!("git.editor_clear_commit_markers"),
                                                Box::new(ClearCommitMarkers),
                                            );
                                        }
                                        menu = menu.separator().submenu("Git", actions);
                                    }
                                    menu = match editor_row_at_point(
                                        editor,
                                        window.mouse_position(),
                                    ) {
                                        Some(row) if !untitled::is_untitled(&path) => {
                                            CopyPathAndLine::new(&path, row + 1).menu(menu)
                                        }
                                        _ => menu,
                                    };
                                    code_screenshot::CopyCodeScreenshot(editor_state.entity_id())
                                        .menu(menu, editor)
                                })
                            }),
                    )
                    .children(file.caret_hints.popup(&file.editor, window, cx))
                    .when(!maximized, |pane| {
                        pane.children(editor_git::blame::hint(
                            file,
                            cx.weak_entity(),
                            px(self.config.current().editor.font_size as f32),
                            self.editor_font_family(cx),
                            colors,
                            cx,
                        ))
                    })
                    .when(file.missing, |pane| {
                        pane.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .px_2()
                                .text_sm()
                                .text_color(colors.warning)
                                .child(t!("workspace.tree_file_missing")),
                        )
                    })
                    .into_any_element();
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .when_some(file.document.disk_issue, |main, issue| {
                    main.child(
                        v_flex()
                            .px_3()
                            .py_2()
                            .text_sm()
                            .text_color(colors.warning)
                            .child(t!("file_details.disk_changed"))
                            .child(file_details::reason(issue)),
                    )
                })
                .child({
                    let body = self.editor_tab_body(path, source, cx, colors);
                    if is_conflicted {
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .w_full()
                            .child(conflict_editor::render_conflict_toolbar(
                                self,
                                path,
                                conflict_editor::ConflictToolbarHost::Workspace,
                                Default::default(),
                                colors,
                                cx,
                            ))
                            .child(body)
                            .into_any_element()
                    } else {
                        body
                    }
                })
                .children(if maximized { None } else { terminal.take() });
        } else if let Some(path) = self.tabs.active()
            && self.preview_kind_for(path) == Some(editor_preview::PreviewKind::Svg)
        {
            let source = self
                .editor_previews
                .svg_source_errors
                .get(path)
                .map_or_else(
                    || {
                        Self::preview_status(
                            t!("workspace.opening_file").into_owned().into(),
                            colors.muted,
                        )
                    },
                    |error| Self::preview_status(error.clone(), colors.warning),
                );
            main = main
                .when(!self.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.editor_tab_body(path, source, cx, colors));
        } else {
            main = main
                .when(!self.standalone && !self.tabs.paths().is_empty(), |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .when(!self.standalone && self.tabs.paths().is_empty(), |main| {
                    main.child(
                        h_flex()
                            .justify_end()
                            .h(FILE_TOOLBAR_HEIGHT)
                            .w_full()
                            .bg(colors.bg)
                            .rounded_tl(corner)
                            .px_2()
                            .children(self.show_file_tree_button(cx))
                            .child(div().flex_1())
                            .child(self.workspace_actions(cx)),
                    )
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .justify_center()
                        .text_color(colors.muted)
                        .child(icon(IconName::FolderOpen, colors.accent, 30.))
                        .child(if self.loading_file.is_some() {
                            t!("workspace.opening_file")
                        } else {
                            t!("workspace.select_file")
                        }),
                );
        }
        self.terminal_column(
            if maximized {
                v_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(main.invisible())
                    .children(terminal)
            } else {
                main.children(terminal)
            },
            maximum,
            cx,
        )
    }

    fn status_bar(&self, window: &Window, cx: &Context<Self>, colors: Palette) -> impl IntoElement {
        let radii = window_corner_radii(window, cx);
        let status_size = text_base_size(cx) - 0.5;
        let file = self.active_file().filter(|_| !self.terminal_maximized());
        let large_view = self
            .active_large_file()
            .filter(|_| !self.terminal_maximized())
            .map(|(_, view)| view.read(cx).status_summary());
        let path = self
            .tabs
            .active()
            .or_else(|| self.loading_file.as_ref().map(|(path, _)| path.as_path()));
        let locked = file.is_some_and(|file| self.file_editor_locked(file))
            || self.active_file_information().is_some()
            || large_view.is_some();
        let (vim_status, vim_min_width) = self.vim_status(file, window, cx, colors, status_size);
        let left = h_flex()
            .h_full()
            .flex_1()
            .min_w(vim_min_width)
            .relative()
            .overflow_hidden()
            .gap_3()
            .children(self.measure_vim_status(cx, status_size))
            .child(vim_status)
            .when_some(path, |bar, path| {
                let label = if self.standalone && path.is_absolute() {
                    paths::display_from_home(path, self.standalone_home.as_deref())
                } else {
                    self.display_file_path(path)
                };
                bar.child(
                    baseline_aligned(cx, status_size, status_size, div().truncate().child(label))
                        .min_w_0()
                        .debug_selector(|| "status-file-path".into()),
                )
            })
            .children(
                file.and_then(|file| self.language_service_progress(file, status_size, colors, cx)),
            );
        let right = h_flex()
            .min_w_0()
            .overflow_hidden()
            .justify_end()
            .gap_3()
            .when_some(
                file.filter(|file| self.is_effective_markdown(&file.path)),
                |bar, file| {
                    bar.child(
                        h_flex()
                            .id("status-file-actions")
                            .debug_selector(|| "status-file-actions".into())
                            .flex_shrink_0()
                            .gap_1()
                            .mr_1()
                            .child(self.document_translation_button(
                                cx.entity(),
                                TranslationView::Editor,
                                &file.path,
                                colors,
                            )),
                    )
                },
            )
            .when_some(
                self.status_conflict_indicator(colors, cx),
                |bar, indicator| bar.child(indicator),
            )
            .when_some(file, |bar, file| {
                let caret = file.editor.read(cx).cursor_position();
                let position = format!("Ln {}:{}", caret.line + 1, caret.character + 1);
                let invalid_utf8 = !file.committed_invalid_utf8.is_empty();
                bar.children(self.status_diagnostics(file, window, cx, colors))
                    .child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div()
                                .min_w(px(status_size * 5.5))
                                .text_right()
                                .child(position.clone()),
                        )
                        .debug_selector(|| format!("status-file-position: {position}")),
                    )
                    .child(self.status_language_button(file, status_size, cx, colors))
                    .child(
                        baseline_aligned(cx, status_size, status_size, "UTF-8")
                            .id(if invalid_utf8 {
                                "status-file-encoding-invalid"
                            } else {
                                "status-file-encoding"
                            })
                            .debug_selector(|| "status-file-encoding".into())
                            .when(invalid_utf8, |encoding| {
                                encoding.managed_tooltip(|window, cx| {
                                    Tooltip::element(|_, _| {
                                        div()
                                            .debug_selector(|| {
                                                "status-file-encoding-tooltip".into()
                                            })
                                            .child(t!("file_details.invalid_utf8"))
                                    })
                                    .build(window, cx)
                                })
                            }),
                    )
                    .when(file.large_file, |bar| {
                        bar.child(baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div()
                                .id("status-file-large")
                                .debug_selector(|| "status-file-large".into())
                                .text_color(colors.warning)
                                .managed_tooltip(|window, cx| {
                                    Tooltip::new(t!("workspace.large_file_hint").into_owned())
                                        .build(window, cx)
                                })
                                .child(t!("workspace.large_file")),
                        ))
                    })
            })
            .when_some(large_view, |bar, (line, col, size, _, _)| {
                let position = format!("Ln {line}:{col}");
                let size_text = format_binary_size(size);
                bar.child(
                    baseline_aligned(
                        cx,
                        status_size,
                        status_size,
                        div()
                            .min_w(px(status_size * 5.5))
                            .text_right()
                            .child(position.clone()),
                    )
                    .debug_selector(|| format!("status-file-position: {position}")),
                )
                .child(baseline_aligned(cx, status_size, status_size, size_text))
                .child(
                    baseline_aligned(cx, status_size, status_size, "UTF-8")
                        .debug_selector(|| "status-file-encoding".into()),
                )
                .child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    div()
                        .id("status-file-read-only-paged")
                        .debug_selector(|| "status-file-read-only".into())
                        .text_color(colors.warning)
                        .managed_tooltip(|window, cx| {
                            Tooltip::new(t!("large_file.banner").into_owned()).build(window, cx)
                        })
                        .child(t!("large_file.read_only_paged")),
                ))
            })
            .when(self.loading_file.is_some(), |bar| {
                bar.child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    t!("workspace.opening_file"),
                ))
            })
            .when(locked && large_view.is_none(), |bar| {
                bar.child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    div()
                        .text_color(colors.warning)
                        .debug_selector(|| "status-file-read-only".into())
                        .child(t!("workspace.read_only")),
                ))
            })
            .when_some(file, |bar, file| {
                let line_ending = file.document.line_ending_label();
                bar.child(
                    h_flex()
                        .debug_selector(|| "status-file-controls".into())
                        .flex_shrink_0()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap(px(4.))
                                .child(
                                    baseline_aligned(cx, status_size, status_size, line_ending)
                                        .debug_selector(|| {
                                            format!("status-file-line-ending: {line_ending}")
                                        }),
                                )
                                .child(self.status_wrap_button(file, colors, cx)),
                        ),
                )
            })
            .when(
                self.repository.is_some()
                    || !self.language_servers.is_empty()
                    || self
                        .files
                        .values()
                        .any(|file| file.server_project.is_some()),
                |bar| {
                    bar.child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            self.language_service_status(px(status_size), colors, cx),
                        )
                        .debug_selector(|| "status-language-service".into())
                        .flex_shrink_0(),
                    )
                },
            );
        h_flex()
            .h(px(vim::STATUS_HEIGHT))
            .debug_selector(|| "workspace-status".into())
            .flex_shrink_0()
            .bg(colors.soft)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .pr_3()
            .gap_3()
            .text_size(px(status_size))
            .text_color(colors.muted)
            .child(left)
            .child(right)
    }

    fn status_wrap_button(
        &self,
        file: &OpenFile,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (icon, label, color) = if file.wrap {
            (
                include_bytes!("workspace/icons/wrap-on.svg").as_slice(),
                if file.wrap_may_lag {
                    t!("workspace.wrap_status_on_slow")
                } else {
                    t!("workspace.wrap_status_on")
                },
                if file.wrap_may_lag {
                    colors.warning
                } else {
                    colors.accent
                },
            )
        } else {
            (
                include_bytes!("workspace/icons/wrap-off.svg").as_slice(),
                if file.wrap_may_lag {
                    t!("workspace.wrap_status_off_slow")
                } else {
                    t!("workspace.wrap_status_off")
                },
                colors.muted,
            )
        };
        let path = file.path.clone();
        let label = shortcuts::hint(label.as_ref(), "editor.toggle_wrap", cx);
        let wrap = self.session.file_wraps.get(&path).copied();
        let workspace = cx.weak_entity();
        div()
            .id("editor-wrap-context")
            .flex_shrink_0()
            .debug_selector(|| "status-editor-wrap".into())
            .child(
                quiet_button("editor-wrap")
                    .with_size(STATUS_BUTTON_HEIGHT)
                    .size(STATUS_BUTTON_HEIGHT)
                    .p_0()
                    .icon_size(px(14.))
                    .icon(Icon::default().data(icon).text_color(color))
                    .toggled(file.wrap)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_wrap(&ToggleWrap, window, cx);
                    })),
            )
            .context_menu(move |mut menu, _, _| {
                for (choice, label) in [
                    (None, t!("workspace.wrap_follow_global")),
                    (Some(true), t!("workspace.wrap_on")),
                    (Some(false), t!("workspace.wrap_off")),
                ] {
                    let workspace = workspace.clone();
                    let path = path.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(wrap == choice).on_click(
                        move |_, window, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                this.set_file_wrap(&path, choice, window, cx);
                            });
                        },
                    ));
                }
                menu
            })
    }

    fn show_file_tree_button(&self, cx: &Context<Self>) -> Option<Button> {
        let visible = if self.view == WorkspaceView::Docs {
            self.session.panels.docs_tree
        } else {
            self.session.panels.editor_tree
        };
        (!visible && !self.standalone).then(|| {
            icon_button(
                "show-file-tree",
                IconName::PanelLeftOpen,
                t!("workspace.show_file_tree"),
            )
            .debug_selector(|| "show-file-tree".into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.set_file_tree_visible(true);
                this.resume_tree_reveal(window, cx);
                cx.notify();
            }))
        })
    }

    fn set_file_tree_visible(&mut self, visible: bool) {
        let state = if self.view == WorkspaceView::Docs {
            &mut self.session.panels.docs_tree
        } else {
            &mut self.session.panels.editor_tree
        };
        if *state != visible {
            *state = visible;
            self.session_revision += 1;
        }
    }

    fn file_tree_width_limit(width: Pixels) -> Pixels {
        (width * 0.42).max(FILE_TREE_MIN_WIDTH)
    }

    fn visible_file_tree_width(&self, width: Pixels) -> Option<Pixels> {
        let (visible, tree_width) = match self.view {
            WorkspaceView::Docs => (self.session.panels.docs_tree, self.docs_tree_width),
            WorkspaceView::Editor => (self.session.panels.editor_tree, self.editor_tree_width),
            WorkspaceView::Git => return None,
        };
        (!self.standalone && visible).then(|| tree_width.min(Self::file_tree_width_limit(width)))
    }

    fn set_file_tree_width(&mut self, width: Pixels, available: Pixels, cx: &mut Context<Self>) {
        let current = match self.view {
            WorkspaceView::Docs => &mut self.docs_tree_width,
            WorkspaceView::Editor => &mut self.editor_tree_width,
            WorkspaceView::Git => return,
        };
        *current = width.clamp(FILE_TREE_MIN_WIDTH, Self::file_tree_width_limit(available));
        cx.notify();
    }

    fn workspace_body(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        gradient: Option<ProjectGradient>,
    ) -> impl IntoElement {
        let docs = self.view == WorkspaceView::Docs;
        let viewport_width = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(viewport_width);
        let tree_gradient = tree_width
            .and(gradient)
            .map(|gradient| PaneGradient::new(gradient, colors.bg));
        let corner = if tree_gradient.is_some() {
            project_gradient::EDITOR_CORNER
        } else {
            px(0.)
        };
        let tree_colors = if tree_gradient.is_some() {
            ProjectGradient::controls(colors, cx.theme().mode)
        } else {
            colors
        };
        v_flex().flex_1().min_h_0().w_full().child(
            h_flex()
                .id("workspace-panes")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .on_drag_move(
                    cx.listener(move |this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                        if event.drag(cx).edge != HandleEdge::Trailing {
                            return;
                        }
                        let pointer =
                            event.event.position.x - event.bounds.left() - event.drag(cx).offset();
                        this.set_file_tree_width(pointer, viewport_width, cx);
                    }),
                )
                .when_some(
                    tree_width.zip(tree_gradient.clone()),
                    |row, (tree_width, gradient)| {
                        row.child(gradient.background(tree_width, corner))
                    },
                )
                .when_some(tree_width, |row, tree_width| {
                    row.child(self.sidebar(
                        tree_width,
                        window,
                        cx,
                        tree_colors,
                        tree_gradient,
                        corner,
                    ))
                })
                .child(if docs {
                    self.file_drop_area(self.docs_content(window, cx, colors, corner), cx, colors)
                        .into_any_element()
                } else {
                    self.file_drop_area(self.content(window, cx, colors, corner), cx, colors)
                        .into_any_element()
                }),
        )
    }

    /// The menu at the right edge of the tab bar.
    ///
    /// Save and Find act on the open file, so they only appear while one is
    /// open: the same trigger labels the empty editor state, where both entries
    /// would do nothing. Entries keep their icon so the menu still reads like
    /// the row of buttons it replaced.
    fn workspace_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let editor = self
            .active_file()
            .map(|file| file.editor.read(cx).focus_handle(cx));
        let standalone = self.standalone;
        div()
            .debug_selector(|| "workspace-actions-trigger".into())
            .flex_shrink_0()
            .child(
                tab_bar_icon_button(
                    "workspace-actions",
                    IconName::Ellipsis,
                    t!("workspace.actions"),
                )
                .tooltip_placement(Placement::Bottom)
                .dropdown_menu_with_anchor(
                    Anchor::TopRight,
                    move |mut menu, window, _| {
                        let view = view.clone();
                        let action_icon = |name| {
                            Icon::new(name)
                                .with_size(rems(0.75).to_pixels(window.rem_size()) + px(2.))
                        };
                        if let Some(editor) = &editor {
                            menu = menu.action_context(editor.clone());
                            let save = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("common.save"))
                                    .icon(action_icon(IconName::Save))
                                    .action(Box::new(SaveFile))
                                    .on_click(move |_, window, cx| {
                                        _ = save.update(cx, |this, cx| {
                                            this.save(&SaveFile, window, cx)
                                        });
                                    }),
                            );
                            let find = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("common.find"))
                                    .icon(action_icon(IconName::Search))
                                    .action(Box::new(Search))
                                    .on_click(move |_, window, _| {
                                        // Let the menu restore its own focus before
                                        // the editor takes it for the search field.
                                        let find = find.clone();
                                        window.on_next_frame(move |window, cx| {
                                            _ = find.update(cx, |this, cx| this.find(window, cx));
                                        });
                                    }),
                            );
                            if !standalone {
                                menu = menu.separator();
                            }
                        }
                        if standalone {
                            return menu;
                        }
                        menu.item(
                            PopupMenuItem::new(t!("workspace.toggle_terminal"))
                                .icon(action_icon(IconName::Terminal))
                                .action(Box::new(ToggleTerminal))
                                .on_click(move |_, window, _| {
                                    // Let the menu restore its own focus before the terminal takes it.
                                    let view = view.clone();
                                    window.on_next_frame(move |window, cx| {
                                        _ = view.update(cx, |this, cx| {
                                            this.toggle_terminal_menu(window, cx)
                                        });
                                    });
                                }),
                        )
                    },
                ),
            )
    }

    fn docs_content(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        corner: Pixels,
    ) -> Stateful<Div> {
        v_flex()
            .id("docs")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .when(corner > px(0.), |pane| {
                pane.bg(colors.bg)
                    .rounded_tl(corner)
                    .rounded_br(window_corner_radii(window, cx).bottom_right)
            })
            .when(!self.standalone, |pane| {
                pane.child(self.document_toolbar(window, cx, colors))
            })
            .when_some(self.doc.clone(), |el, reader| {
                el.child(reader.cached(div().w_full().flex_1().min_w_0().min_h_0().style().clone()))
            })
            .when(
                !self.standalone
                    && self.doc.is_none()
                    && self.doc_loading.is_none()
                    && !self.docs_tree_loading,
                |el| {
                    el.child(
                        h_flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .text_color(colors.muted)
                            .child(if self.docs_tree.initial.is_some() {
                                t!("docs.select_from_tree")
                            } else {
                                t!("workspace.no_docs")
                            }),
                    )
                },
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.editor_previews.split_drag = None;
        }
        self.sync_editor_preview_menu();
        self.refresh_active_editor_preview(window, cx);
        self.sync_document_translation(window, cx);
        self.visible_editor = if self.view == WorkspaceView::Editor
            && !self.terminal_maximized()
            && self.active_editor_preview_mode() != EditorPreviewMode::Full
        {
            self.active_file().map(|file| file.editor.entity_id())
        } else {
            None
        };
        self.sync_diagnostic_list(window, cx);
        self.restore_file_viewport(window, cx);
        let scan = self.docs_scan_pending && self.view == WorkspaceView::Docs;
        let watch = self.repository_watch_pending
            && (self.view != WorkspaceView::Docs
                || (self.docs_tree_seeded
                    && (self.doc_loading.is_none() || self.docs_tree_complete)));
        // Let the initial content paint before starting the remaining repository work.
        if scan || watch {
            self.docs_scan_pending &= !scan;
            self.repository_watch_pending &= !watch;
            let repo = self.repository.clone();
            cx.on_next_frame(window, move |this, window, cx| {
                if this
                    .repository
                    .as_ref()
                    .zip(repo.as_ref())
                    .is_some_and(|(current, repo)| Arc::ptr_eq(current, repo))
                {
                    if scan {
                        this.scan_docs_tree(window, cx);
                    }
                    if watch {
                        this.watch_repository(window, cx);
                    }
                }
            });
        }
        let colors = Palette::for_mode(cx.theme().mode);
        let gradient = self
            .repository
            .as_deref()
            .filter(|_| !self.standalone && self.config.current().appearance.gradient_title_bar)
            .map(|repo| ProjectGradient::for_repository(repo, cx.theme().mode, colors));
        let picker_opacity = self.repository_ui.picker_opacity(window, cx);
        let locator_overlay = self.locator_overlay(window, cx);
        let vim_overlay = self.vim_overlay(window, cx);
        let switching = self.repository_overlay_open();
        let mut key_context = KeyContext::default();
        if !switching {
            if self.config.current().keyboard.vim_mode {
                key_context.add("VimMode");
            }
            match self.view {
                WorkspaceView::Git => key_context.add("Reader"),
                WorkspaceView::Docs => {
                    key_context.add("Reader");
                    key_context.add("WorkspaceDocs");
                }
                WorkspaceView::Editor => {
                    key_context.add("WorkspaceEditor");
                    if self.terminal_open() {
                        key_context.add("TerminalOpen");
                    }
                }
            }
            Self::add_terminal_key_context(&mut key_context, cx);
        }
        v_flex()
            .id("workspace")
            .relative()
            .size_full()
            .min_h_0()
            .text_color(colors.ink)
            .text_size(px(13.5))
            .track_focus(&self.focus)
            .when(!key_context.is_empty(), |view| {
                view.key_context(key_context)
            })
            .on_action(cx.listener(Self::toggle_settings))
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(|this, _: &OpenLocator, window, cx| {
                if !this.standalone && !this.terminal_focused(window, cx) {
                    this.open_locator(window, cx);
                }
            }))
            .on_action(cx.listener(Self::choose_repository))
            .on_action(cx.listener(Self::close_repository_picker))
            .on_action(cx.listener(|this, _: &FindInDocument, window, cx| this.find(window, cx)))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::toggle_language_picker))
            .on_action(cx.listener(Self::open_containing_repository))
            .on_action(cx.listener(Self::cycle_theme_action))
            .on_action(cx.listener(|_, _: &MinimizeWindow, window, _| {
                window.minimize_window();
            }))
            .on_action(cx.listener(|_, _: &ZoomWindow, window, _| {
                window.zoom_window();
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if this.request_window_close(window, cx) {
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenLocalFile, window, cx| {
                if this.start_page_available() {
                    this.choose_local_file(window, cx);
                } else if cx.has_global::<app_coordinator::AppCoordinator>() {
                    Self::prompt_and_open_local_files(Some(window.window_handle()), false, cx);
                } else {
                    this.choose_local_file(window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &OpenLocalFileStandalone, window, cx| {
                    if this.start_page_available() {
                        this.choose_local_file_standalone(window, cx);
                    } else if cx.has_global::<app_coordinator::AppCoordinator>() {
                        Self::prompt_and_open_local_files(Some(window.window_handle()), true, cx);
                    } else {
                        this.choose_local_file_standalone(window, cx);
                    }
                }),
            )
            .on_action(
                cx.listener(|this, action: &app_menu::OpenRecentFile, window, cx| {
                    if this.start_page_available() {
                        this.open_start_files(
                            vec![action.0.clone()],
                            standalone::StartFileOpen::Standalone,
                            window,
                            cx,
                        );
                    } else {
                        cx.propagate();
                    }
                }),
            )
            .on_action(cx.listener(
                |this, action: &app_menu::OpenRecentRepository, window, cx| {
                    if this.start_page_available() {
                        this.select_recent_repository(action.0.clone(), false, false, window, cx);
                    } else {
                        cx.propagate();
                    }
                },
            ))
            .on_action(cx.listener(Self::toggle_wrap))
            .on_action(cx.listener(Self::toggle_terminal_shortcut))
            .on_action(cx.listener(Self::toggle_terminal_maximized_shortcut))
            .on_action(cx.listener(Self::switch_view_shortcut))
            .on_action(cx.listener(Self::source_back))
            .on_action(cx.listener(Self::source_forward))
            .capture_key_down(cx.listener(Self::vim_key_down))
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                    this.vim_escape(window, cx);
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.cancel_vim_keys(cx)))
            .capture_any_mouse_down(cx.listener(Self::source_mouse_down))
            .capture_any_mouse_up(cx.listener(Self::finish_editor_preview_resize))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(Self::finish_editor_preview_resize),
            )
            .when(self.view == WorkspaceView::Editor && !switching, |view| {
                view.on_action(cx.listener(|this, _: &FindNextMatch, window, cx| {
                    this.navigate_find_match(false, window, cx);
                }))
                .on_action(cx.listener(|this, _: &FindPreviousMatch, window, cx| {
                    this.navigate_find_match(true, window, cx);
                }))
                .on_action(cx.listener(Self::find_references))
                .on_action(cx.listener(Self::format_document))
                .on_action(cx.listener(Self::close_active_tab))
                .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                    this.cycle_tabs(true, window, cx);
                }))
                .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                    this.cycle_tabs(false, window, cx);
                }))
            })
            .children(gradient.map(|gradient| gradient.titlebar(TOPBAR_HEIGHT)))
            .child(if self.standalone {
                self.standalone_topbar(window, cx, colors)
                    .into_any_element()
            } else {
                let topbar_colors = if gradient.is_some() {
                    ProjectGradient::controls(colors, cx.theme().mode)
                } else {
                    colors
                };
                self.topbar(window, cx, topbar_colors, gradient.is_some())
                    .into_any_element()
            })
            .when(
                self.view != WorkspaceView::Docs
                    && self
                        .repository
                        .as_ref()
                        .and_then(|repo| repo.ssh.as_ref())
                        .is_some_and(|ssh| ssh.failure().is_some()),
                |view| {
                    view.child(
                        h_flex()
                            .px_3()
                            .py_1()
                            .gap_3()
                            .bg(colors.soft)
                            .text_color(colors.warning)
                            .child(t!("workspace.ssh_disconnected"))
                            .child(
                                quiet_button("reconnect-ssh-banner")
                                    .label(t!("workspace.reconnect"))
                                    .disabled(self.repository_ui.opening.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reconnect_ssh(window, cx)
                                    })),
                            ),
                    )
                },
            )
            .child(if self.repository.is_none() && !self.standalone {
                self.file_drop_area(self.repository_start(window, cx, colors), cx, colors)
                    .into_any_element()
            } else if self.view == WorkspaceView::Git {
                self.file_drop_area(
                    div()
                        .id("git-content")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .children(self.git.clone()),
                    cx,
                    colors,
                )
                .into_any_element()
            } else {
                self.workspace_body(window, cx, colors, gradient)
                    .into_any_element()
            })
            .when(self.view == WorkspaceView::Editor, |view| {
                view.child(self.status_bar(window, cx, colors))
            })
            .when_some(locator_overlay, |view, overlay| view.child(overlay))
            .when_some(vim_overlay, |view, overlay| view.child(overlay))
            .when(
                self.repository.is_some()
                    && (self.repository_ui.picker_open || picker_opacity > 0.),
                |view| view.child(self.repository_popup(window, cx, colors, picker_opacity)),
            )
            .when_some(self.image_preview_layer(cx), |view, layer| {
                view.child(layer)
            })
    }
}

fn centered_topbar(
    workspace: Entity<Workspace>,
    actions: Div,
    colors: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            // The title bar has already reserved space for the window controls.
            // Center on the visible frame, accounting for asymmetric shadow padding.
            let padding = window_paddings(window);
            let center = (padding.left + window.viewport_size().width - padding.right) / 2.;
            let gap = window.rem_size() * 0.5;
            let available = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
            let mut actions = actions.into_any_element();
            let actions_size = actions.layout_as_root(available, window, cx);
            let actions_left = bounds.right() - gap - actions_size.width;
            let origin = |x, height| point(x, bounds.center().y - height / 2.);

            #[cfg(not(target_os = "macos"))]
            {
                let menu_gap = px(4.);
                let menu_span = app_menu::APP_MENU_TRIGGER_WIDTH + menu_gap;
                let mut menu_el =
                    workspace.update(cx, |this, cx| this.titlebar_app_menu(cx, colors));
                let menu_size = menu_el.layout_as_root(available, window, cx);
                let menu_bar_open = workspace.read(cx).inline_menu_bar_open();

                let navigation = |subtitles, window: &Window, cx: &mut App| {
                    workspace.update(cx, |this, cx| {
                        this.topbar_navigation(window, cx, colors, subtitles)
                            .into_any_element()
                    })
                };
                let mut nav = navigation(true, window, cx);
                let mut nav_size = nav.layout_as_root(available, window, cx);

                // Allow long repository labels to truncate before dropping navigation subtitles.
                let repo_label_space = px(120.) + menu_span;
                if center - nav_size.width / 2. < bounds.left() + repo_label_space + gap
                    || center + nav_size.width / 2. + gap > actions_left
                {
                    nav = navigation(false, window, cx);
                    nav_size = nav.layout_as_root(available, window, cx);
                }

                let nav_left = (center - nav_size.width / 2.)
                    .min(actions_left - gap - nav_size.width)
                    .max(bounds.left() + menu_span + gap);
                // Keep the repository label width stable when the menu replaces its icon.
                let repo_max_width = (nav_left - gap - menu_span - bounds.left()).max(px(0.));
                let mut repo = workspace.update(cx, |this, cx| {
                    this.repository_trigger(window, cx, colors, Some(repo_max_width))
                });
                let repo_size = repo.layout_as_root(available, window, cx);
                let menu_x = bounds.left() + repo_size.width + menu_gap;

                repo.prepaint_at(origin(bounds.left(), repo_size.height), window, cx);
                menu_el.prepaint_at(origin(menu_x, menu_size.height), window, cx);
                let mut row = vec![repo, menu_el];
                if !menu_bar_open {
                    nav.prepaint_at(origin(nav_left, nav_size.height), window, cx);
                    row.push(nav);
                }
                actions.prepaint_at(origin(actions_left, actions_size.height), window, cx);
                row.push(actions);
                row
            }
            #[cfg(target_os = "macos")]
            {
                let navigation = |subtitles, window: &Window, cx: &mut App| {
                    workspace.update(cx, |this, cx| {
                        this.topbar_navigation(window, cx, colors, subtitles)
                            .into_any_element()
                    })
                };
                let mut nav = navigation(true, window, cx);
                let mut nav_size = nav.layout_as_root(available, window, cx);

                // Allow long repository labels to truncate before dropping navigation subtitles.
                let repo_label_space = px(120.);
                if center - nav_size.width / 2. < bounds.left() + repo_label_space + gap
                    || center + nav_size.width / 2. + gap > actions_left
                {
                    nav = navigation(false, window, cx);
                    nav_size = nav.layout_as_root(available, window, cx);
                }

                let nav_left = (center - nav_size.width / 2.)
                    .min(actions_left - gap - nav_size.width)
                    .max(bounds.left() + gap);
                let repo_width = (nav_left - gap - bounds.left()).max(px(0.));
                let mut repo = workspace.update(cx, |this, cx| {
                    this.repository_trigger(window, cx, colors, Some(repo_width))
                });
                let repo_size = repo.layout_as_root(available, window, cx);

                repo.prepaint_at(origin(bounds.left(), repo_size.height), window, cx);
                nav.prepaint_at(origin(nav_left, nav_size.height), window, cx);
                actions.prepaint_at(origin(actions_left, actions_size.height), window, cx);
                vec![repo, nav, actions]
            }
        },
        |_, row, window, cx| {
            for mut element in row {
                element.paint(window, cx);
            }
        },
    )
    .size_full()
    .min_w_0()
}

fn topbar_segments(colors: Palette) -> Div {
    h_flex()
        .gap(px(4.))
        .p(px(3.))
        .rounded(px(8.))
        .bg(colors.nav_track)
}

fn topbar_segment(id: &'static str, active: bool, colors: Palette) -> Button {
    quiet_button(id)
        .debug_selector(move || id.into())
        .with_size(px(20.))
        .rounded(px(6.))
        .h(px(24.))
        .px_3()
        .selected(active)
        .when(active, |button| {
            button
                .bg(colors.nav_selected)
                .text_color(colors.accent)
                .shadow_xs()
        })
}

fn nav_item(
    id: &'static str,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    active: bool,
    window: &Window,
    cx: &App,
    colors: Palette,
) -> Button {
    let label = label.into();
    let label_size = px(text_base_size(cx));
    let description_size = px(11.);
    let mut ui_font = font(cx.theme().font_family.clone());
    ui_font.fallbacks = cx.theme().font_fallbacks.clone();
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&ui_font);
    let cap_height = text_system.cap_height(font_id, label_size);
    // Center the visible capitals around the row midpoint on a shared baseline.
    let baseline_offset = if cap_height > px(0.) {
        cap_height / 2.
    } else {
        text_system.ascent(font_id, label_size) / 2.
    };
    let text_run = |len, weight| TextRun {
        font: Font {
            weight,
            ..ui_font.clone()
        },
        ..TextStyle::default().to_run(len)
    };
    let regular = text_run(label.len(), FontWeight::NORMAL);
    let semibold = text_run(label.len(), FontWeight::SEMIBOLD);
    let text_width = |value: &str, size, run: &TextRun| {
        text_system
            .layout_line(value, size, std::slice::from_ref(run), None)
            .width
            .ceil()
    };
    let label_width =
        text_width(&label, label_size, &regular).max(text_width(&label, label_size, &semibold));
    let text = |value: SharedString, size, run, width, color: Option<Hsla>| {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let run = TextRun {
                    color: color.unwrap_or_else(|| window.text_style().color),
                    ..run
                };
                let line = window.text_system().shape_line(value, size, &[run], None);
                // Both canvases fill the button's content row. Snap its shared
                // baseline here, after layout has snapped the row itself.
                let baseline = window.pixel_snap(bounds.center().y + baseline_offset);
                let origin = point(bounds.left(), baseline - line.ascent);
                if let Err(error) = line.paint(
                    origin,
                    line.ascent + line.descent,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    eprintln!("{error:#}");
                }
            },
        )
        .w(width)
        .h_full()
        .flex_shrink_0()
    };

    topbar_segment(id, active, colors)
        .when_some(colors.nav_hover.filter(|_| !active), |button, hover| {
            button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(colors.muted)
                        .hover(hover)
                        .active(hover.alpha(hover.a + 0.10)),
                )
                .cursor_pointer()
        })
        .accessibility_label(label.clone())
        .child(text(
            label,
            label_size,
            if active { semibold } else { regular },
            label_width,
            None,
        ))
        .when_some(description, |button, description| {
            let subtitle = text_run(description.len(), FontWeight::NORMAL);
            let width = text_width(&description, description_size, &subtitle);
            button.child(text(
                description,
                description_size,
                subtitle,
                width,
                Some(colors.muted),
            ))
        })
}

/// The vertical distance from a text baseline to the center of its line box is
/// `(ascent - descent) / 2`. A row using `items_center` therefore puts text of
/// different sizes on different baselines. Shift the smaller run by the
/// difference so it shares the reference run's baseline without changing its
/// font size.
pub(crate) fn baseline_shift(cx: &App, size: f32, reference: f32) -> Pixels {
    let text_system = cx.text_system();
    let font_id = text_system.resolve_font(&font(cx.theme().font_family.clone()));
    let half_offset = |size: f32| {
        (text_system.ascent(font_id, px(size)) - text_system.descent(font_id, px(size))) / 2.
    };
    half_offset(reference) - half_offset(size)
}

/// Wrap an element whose text baseline should follow `reference` while keeping
/// `size` unchanged. The element must be vertically centered in its row.
pub(crate) fn baseline_aligned(
    cx: &App,
    size: f32,
    reference: f32,
    element: impl IntoElement,
) -> Div {
    div()
        .relative()
        .top(baseline_shift(cx, size, reference))
        .child(element)
}

pub(crate) fn text_base_size(cx: &App) -> f32 {
    cx.theme().font_size.as_f32()
}

/// Font size for file and directory names in the document, workspace and Git
/// file trees, and for the file title/path in the Git diff header. Keep it just
/// below the UI text size so dense trees stay readable.
pub(crate) fn file_name_font_size(cx: &App) -> f32 {
    text_base_size(cx) - 0.5
}

pub(crate) fn icon(name: IconName, color: Hsla, size: f32) -> Icon {
    Icon::default()
        .path(name.path())
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
}

fn worktree_marker(starred: bool, colors: Palette) -> Div {
    let (name, color) = if starred {
        (IconName::Star, colors.warning)
    } else {
        (IconName::FolderGit2, colors.muted)
    };
    h_flex()
        .size(px(16.))
        .justify_center()
        .flex_shrink_0()
        .child(icon(name, color, 13.))
}

pub(crate) fn action_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).rounded(px(5.))
}

pub(crate) fn dialog_action_button(
    button: Button,
    disabled: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let activate = Rc::new(on_activate);
    let click = activate.clone();
    div()
        .on_action(move |_: &gpui_base::actions::Confirm, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            if !disabled {
                activate(window, cx);
            }
        })
        .child(
            button
                .disabled(disabled)
                .on_click(move |_, window, cx| click(window, cx)),
        )
}

fn quiet_button(id: impl Into<ElementId>) -> Button {
    action_button(id).ghost()
}

fn titlebar_actions() -> Div {
    // Keep the title bar from handling button presses as window drags.
    h_flex().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    toolbar_icon_button(id, icon, label.clone()).tooltip(label)
}

fn toolbar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    quiet_button(id)
        .with_size(px(20.))
        .size(px(28.))
        .p_0()
        .icon(icon.into())
        .accessibility_label(label)
}

pub(crate) fn compact_icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    compact_icon_control(id, name, label.clone()).tooltip(label)
}

fn compact_icon_control(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
) -> Button {
    toolbar_icon_button(id, name, label)
        .with_size(px(16.))
        .size(px(24.))
}

/// Aligns a prefix icon or compact suffix control inside a default bordered `Input`
/// with its vertical top and bottom insets inside the 1 px border.
pub(crate) fn input_icon_inset(window: &Window, size: Pixels) -> Pixels {
    ((window.rem_size() * 2. - size) / 2. - px(1.)).max(px(0.))
}

fn search_field_background(cx: &App) -> Hsla {
    cx.theme().background.alpha(0.48)
}

fn search_input(
    state: &Entity<InputState>,
    selector: &'static str,
    window: &Window,
    cx: &App,
) -> Input {
    let colors = Palette::for_mode(cx.theme().mode);
    Input::new(state)
        .w_full()
        .pl(input_icon_inset(window, px(13.)))
        .bg(search_field_background(cx))
        .cleanable(true)
        .prefix(
            div()
                .flex()
                .items_center()
                .debug_selector(move || format!("{selector}-icon"))
                .child(icon(IconName::Search, colors.muted, 13.)),
        )
}

fn tab_bar_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    tab_bar_icon_control(id, icon, label.clone()).tooltip(label)
}

fn tab_bar_icon_control(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    toolbar_icon_button(id, icon, label)
        .size(TAB_BAR_BUTTON_SIZE)
        .icon_size(px(15.))
}

fn status_button(id: impl Into<ElementId>) -> Button {
    quiet_button(id)
        .with_size(px(16.))
        .h(STATUS_BUTTON_HEIGHT)
        .px(px(5.))
        .content_gap(px(4.))
        .label_size(px(11.))
}

fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

pub(super) fn format_binary_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;
    if bytes >= TIB {
        format!("{:.2} TiB", bytes as f64 / TIB as f64)
    } else if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn associated_highlight<'a>(
    associations: &'a crate::config::FileAssociations,
    resources: &crate::language::resources::LanguageResources,
    path: &Path,
) -> Option<(&'a str, SharedString)> {
    let id = associations.language_for(path)?;
    Some((id, resources.syntax_for_id(id)?))
}

fn source_highlighter_factory(
    syntax: Option<SharedString>,
) -> gpui_base::input::InputHighlighterFactory {
    let factory = gpui_component::highlighter::input_highlighter_factory();
    if let Some(syntax) = syntax {
        // Use the associated syntax while keeping the editor's editing rules.
        Rc::new(move |_| factory(&syntax))
    } else {
        factory
    }
}

pub(crate) fn language_for_source(path: &Path, source: &Rope) -> &'static str {
    if docs::is_markdown(path) {
        return "markdown";
    }
    let first_line: String = source
        .chars()
        .take(256)
        .take_while(|&ch| ch != '\n')
        .collect();
    if gpui_component::highlighter::is_bash_source(
        file_name(path),
        Some(first_line.trim_start_matches('\u{feff}')),
    ) {
        "bash"
    } else {
        language_for(path)
    }
}

fn language_for(path: &Path) -> &'static str {
    if docs::is_markdown(path) {
        return "markdown";
    }
    if gpui_component::highlighter::is_bash_source(file_name(path), None) {
        return "bash";
    }
    if file_name(path).eq_ignore_ascii_case("CMakeLists.txt") {
        return "cmake";
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("cmake") => "cmake",
        Some("rs") => "rust",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
        Some("json") => "json",
        Some("jsonc") => "jsonc",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("py" | "pyi") => "python",
        Some("c" | "m") => "c",
        Some(
            "C" | "cc" | "cpp" | "cxx" | "c++" | "h" | "H" | "hh" | "hpp" | "hxx" | "h++" | "mm",
        ) => "cpp",
        Some("css") => "css",
        Some("html" | "htm") => "html",
        _ => {
            crate::language::resources::LanguageResources::builtin_for_path(path).unwrap_or("text")
        }
    }
}

fn preview_click(event: &ClickEvent) -> bool {
    !matches!(event, ClickEvent::Touch(_)) && event.click_count() < 2
}

#[cfg(test)]
mod tests {
    use super::{format_binary_size, language_for, language_for_source};
    use gpui_component::{
        Rope,
        highlighter::{HighlightTheme, SyntaxHighlighter},
    };
    use std::path::Path;

    #[::core::prelude::v1::test]
    fn format_binary_size_uses_non_localized_iec_units() {
        assert_eq!(format_binary_size(0), "0 B");
        assert_eq!(format_binary_size(512), "512 B");
        assert_eq!(format_binary_size(1023), "1023 B");
        assert_eq!(format_binary_size(1024), "1.00 KiB");
        assert_eq!(format_binary_size(1536), "1.50 KiB");
        assert_eq!(format_binary_size(1024 * 1024), "1.00 MiB");
        assert_eq!(format_binary_size(5 * 1024 * 1024 / 2), "2.50 MiB");
        assert_eq!(format_binary_size(5 * 1024 * 1024 * 1024 / 2), "2.50 GiB");
        assert_eq!(
            format_binary_size(5 * 1024 * 1024 * 1024 * 1024 / 4),
            "1.25 TiB"
        );
    }

    #[gpui::test]
    fn file_tree_edge_paints_inside_the_resize_band(cx: &mut gpui::TestAppContext) {
        use super::*;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let repository = Arc::new(Repository::open(&root).unwrap());
        let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        cx.update(gpui_component::init);
        let (workspace, visual) = cx.add_window_view(move |window, cx| {
            let mut workspace =
                Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            workspace.repository = Some(repository);
            workspace
        });
        visual.simulate_resize(size(px(800.), px(600.)));

        let black = Hsla::black();
        let gradient = linear_gradient(
            90.,
            linear_color_stop(black.opacity(0.), 0.),
            linear_color_stop(black.opacity(0.09), 1.),
        );
        let shadow = visual.update(|window, cx| {
            apply_theme(ThemeMode::Light, cx);
            window.draw(cx).clear(cx);
            window
                .painted_quads()
                .into_iter()
                .find(|quad| quad.background == gradient)
                .expect("light theme paints the file tree shadow")
                .bounds
        });
        let (drag_start, divider_x) = visual.update(|window, cx| {
            let scale = window.scale_factor();
            assert_eq!(px(shadow.size.width.0 / scale), px(4.));
            apply_theme(ThemeMode::Dark, cx);
            cx.set_reduce_motion(true);
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            assert!(quads.iter().all(|quad| quad.background != gradient));
            let line = quads
                .iter()
                .find(|quad| quad.background == Background::from(rgb(0x3d4048)))
                .expect("dark theme paints a brighter divider")
                .bounds;
            assert_eq!(px(line.size.width.0 / scale), px(1.));
            assert_eq!(shadow.right(), line.left());
            assert_eq!(shadow.top(), line.top());
            assert_eq!(shadow.bottom(), line.bottom());
            (
                point(
                    px(line.right().0 / scale - 3.),
                    px(line.center().y.0 / scale),
                ),
                line.center().x,
            )
        });
        let draw_thumb = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let scale = window.scale_factor();
                let accent = Palette::for_mode(ThemeMode::Dark).accent;
                window.painted_quads().iter().find_map(|quad| {
                    let color = quad.background.as_solid()?;
                    (quad.bounds.size.width.0 == 4. * scale
                        && quad.bounds.size.height.0 == 32. * scale
                        && color == accent.opacity(color.a))
                    .then_some(quad.bounds)
                })
            })
        };
        // Hovering across the seam does not engage the handle.
        visual.simulate_mouse_move(
            point(drag_start.x + px(5.), drag_start.y),
            None,
            Modifiers::default(),
        );
        visual.executor().advance_clock(Duration::from_millis(121));
        assert!(draw_thumb(visual).is_none());
        visual.simulate_mouse_move(drag_start, None, Modifiers::default());
        assert!(draw_thumb(visual).is_none());
        visual.executor().advance_clock(Duration::from_millis(121));
        let thumb = draw_thumb(visual).expect("hovering inside the four-pixel band");
        assert!((thumb.center().x.0 - divider_x.0).abs() <= 1.);
        let initial_width = visual.update(|_, cx| workspace.read(cx).editor_tree_width);
        visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
        for offset in [10., 40.] {
            visual.simulate_mouse_move(
                point(drag_start.x + px(offset), drag_start.y),
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.simulate_mouse_up(
            point(drag_start.x + px(40.), drag_start.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        assert_eq!(
            visual.update(|_, cx| workspace.read(cx).editor_tree_width),
            initial_width + px(40.),
        );
    }

    #[gpui::test]
    fn git_side_pane_shadows_stay_outside_the_diff(cx: &mut gpui::TestAppContext) {
        use super::*;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.join("changed.txt"), "Added line\n").unwrap();
        let repository = Arc::new(Repository::open(&root).unwrap());
        let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        cx.update(gpui_component::init);
        let (_, visual) = cx.add_window_view(move |window, cx| {
            let mut workspace =
                Workspace::with_config(store, config, WorkspaceView::Git, window, cx);
            workspace.repository = Some(repository);
            workspace.open_git_panel(window, cx);
            workspace
        });
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.run_until_parked();

        let gradient = |start, end| {
            let black = Hsla::black();
            linear_gradient(
                90.,
                linear_color_stop(black.opacity(start), 0.),
                linear_color_stop(black.opacity(end), 1.),
            )
        };
        let shadows = visual.update(|window, cx| {
            apply_theme(ThemeMode::Light, cx);
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            [gradient(0., 0.09), gradient(0.09, 0.)].map(|gradient| {
                quads
                    .iter()
                    .find(|quad| quad.background == gradient)
                    .expect("each visible side pane paints an inward shadow")
                    .bounds
            })
        });
        let divider = Background::from(rgb(0x3d4048));
        visual.update(|window, cx| {
            apply_theme(ThemeMode::Dark, cx);
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            assert!(quads.iter().all(|quad| {
                quad.background != gradient(0., 0.09) && quad.background != gradient(0.09, 0.)
            }));
            let mut lines: Vec<_> = quads
                .iter()
                .filter(|quad| quad.background == divider)
                .map(|quad| quad.bounds)
                .collect();
            lines.sort_by(|a, b| a.left().0.total_cmp(&b.left().0));
            let [history_line, tree_line] = lines.as_slice() else {
                panic!("dark theme paints two dividers");
            };
            for (shadow, line) in shadows.iter().zip(&lines) {
                let scale = window.scale_factor();
                assert_eq!(shadow.size.width.0 / scale, 4.);
                assert_eq!(line.size.width.0 / scale, 1.);
                assert_eq!(shadow.top(), line.top());
                assert_eq!(shadow.bottom(), line.bottom());
            }
            assert_eq!(shadows[0].right(), history_line.left());
            assert_eq!(shadows[1].left(), tree_line.right());
            assert!(history_line.right() < tree_line.left());
        });

        visual.simulate_resize(size(px(900.), px(800.)));
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                window
                    .painted_quads()
                    .iter()
                    .filter(|quad| quad.background == divider)
                    .count(),
                1,
            );
        });
    }

    #[gpui::test]
    fn appearance_fonts_follow_theme_changes_and_reset(cx: &mut gpui::TestAppContext) {
        use super::{Theme, ThemeMode, apply_theme, apply_theme_with_fonts, ui_code_font};
        use crate::config::{CodeContrast, CodeTheme};
        use gpui::FontFallbacks;

        cx.update(|cx| {
            gpui_component::init(cx);
            apply_theme(ThemeMode::Light, cx);
            let default_ui = Theme::global(cx).font_family.clone();
            let default_mono = Theme::global(cx).mono_font_family.clone();
            let fallbacks = FontFallbacks::from_fonts(vec!["Configured fallback".into()]);

            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                apply_theme_with_fonts(
                    mode,
                    gpui::px(13.),
                    Some("Configured UI".into()),
                    Some("Configured code".into()),
                    Some(fallbacks.clone()),
                    CodeTheme::default(),
                    CodeContrast::Enhanced,
                    cx,
                );
                let theme = Theme::global(cx);
                assert_eq!(theme.font_family, "Configured UI");
                assert_eq!(theme.font_fallbacks.as_ref(), Some(&fallbacks));
                assert_eq!(theme.mono_font_family, default_mono);
                assert_eq!(ui_code_font(cx), "Configured code");
            }

            apply_theme(ThemeMode::Light, cx);
            let theme = Theme::global(cx);
            assert_eq!(theme.font_family, default_ui);
            assert!(theme.font_fallbacks.is_none());
            assert_eq!(ui_code_font(cx), default_mono);
        });
    }

    /// Transient messages live in the corner that never covers the buffer.
    #[gpui::test]
    fn toasts_stack_in_the_bottom_right(cx: &mut gpui::TestAppContext) {
        use super::{Theme, ThemeMode, apply_theme};

        cx.update(|cx| {
            gpui_component::init(cx);
            apply_theme(ThemeMode::Light, cx);
            assert_eq!(
                Theme::global(cx).notification.placement,
                super::toast::PLACEMENT
            );
        });
    }

    #[gpui::test]
    fn code_themes_follow_the_appearance_and_reset(cx: &mut gpui::TestAppContext) {
        use super::{Theme, ThemeMode, apply_theme, apply_theme_with_fonts};
        use crate::config::{CodeContrast, CodeTheme};

        cx.update(|cx| {
            gpui_component::init(cx);
            apply_theme_with_fonts(
                ThemeMode::Light,
                gpui::px(13.),
                None,
                None,
                None,
                CodeTheme::Paper,
                CodeContrast::High,
                cx,
            );
            let theme = Theme::global(cx);
            assert_eq!(theme.highlight_theme.name, "Paper Light");
            assert_eq!(
                theme.highlight_theme.style.editor_background,
                Some(gpui::rgb(0xfbf7ef).into())
            );
            assert_eq!(
                super::code_theme::surface(CodeTheme::Paper, ThemeMode::Light),
                gpui::rgb(0xfbf7ef).into()
            );
            // The code palette is contrast-corrected against the app surfaces.
            assert!(theme.highlight_theme.style("keyword").is_some());
            assert!(theme.highlight_theme.style("comment").is_some());

            apply_theme(ThemeMode::Light, cx);
            let theme = Theme::global(cx);
            assert_eq!(theme.highlight_theme.name, "Prism Light");
            assert_eq!(
                theme.highlight_theme.style.editor_background,
                Some(gpui::rgb(0xffffff).into())
            );
        });
    }

    #[test]
    fn detects_cmake_source_files() {
        for filename in [
            "build/CMakeLists.txt",
            "cmake/Compiler.cmake",
            "Compiler.CMAKE",
        ] {
            assert_eq!(
                language_for_source(
                    Path::new(filename),
                    &Rope::from("message(STATUS \"Hello\")")
                ),
                "cmake"
            );
        }
        assert_eq!(language_for(Path::new("CMakeLists.txt.bak")), "text");
    }

    #[test]
    fn bash_files_detect_language_and_use_tree_sitter() {
        let source = "#!/usr/bin/env -S bash -eu\nfor name in world; do echo \"$name\"; done\n";
        let rope = Rope::from(source);
        let theme = HighlightTheme::default_dark();

        for filename in [
            "run.sh",
            "run.bash",
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".bash_logout",
            ".bash_aliases",
            "run",
        ] {
            let language = language_for_source(Path::new(filename), &rope);
            assert_eq!(language, "bash", "{filename}");
            if filename != "run" {
                assert_eq!(language_for(Path::new(filename)), "bash", "{filename}");
            }
            let mut highlighter = SyntaxHighlighter::new(language);
            assert!(highlighter.update(None, &rope, None));
            let styles = highlighter.styles(&(0..source.len()), &*theme);
            let keyword = source.find("for").unwrap();
            assert!(styles.iter().any(|(range, style)| {
                range.start <= keyword
                    && range.end >= keyword + 3
                    && Some(*style) == theme.style("keyword")
            }));
        }
        assert_eq!(
            language_for_source(Path::new("run"), &Rope::from("#!/bin/zsh")),
            "text"
        );
        assert_eq!(language_for_source(Path::new("run.txt"), &rope), "text");
    }

    #[test]
    fn c_and_cpp_files_have_syntax_highlighting() {
        let c = "#include <stdio.h>\n// Comment\nint main(void) { puts(\"hello\"); return 0; }";
        let cpp = "#include <cstdio>\n// Comment\nnamespace demo { int run() { std::puts(\"hello\"); return 0; } }";
        let theme = HighlightTheme::default_dark();

        for (filename, language, code) in [
            ("main.c", "c", c),
            ("main.cpp", "cpp", cpp),
            ("main.c++", "cpp", cpp),
            ("main.H", "cpp", cpp),
            ("main.h++", "cpp", cpp),
        ] {
            assert_eq!(language_for(Path::new(filename)), language);
            let mut highlighter = SyntaxHighlighter::new(language);
            assert!(highlighter.update(None, &Rope::from_str(code), None));
            let styles = highlighter.styles(&(0..code.len()), &*theme);
            let mut tokens = vec![
                ("#include", "keyword"),
                ("// Comment", "comment"),
                ("int", "type"),
                ("\"hello\"", "string"),
                ("return", "keyword"),
                ("0", "number"),
            ];
            if language == "cpp" {
                tokens.push(("namespace", "keyword"));
            }
            for (token, capture) in tokens {
                let start = code.find(token).unwrap();
                let end = start + token.len();
                let expected = theme.style(capture).unwrap();
                assert!(
                    styles.iter().any(|(range, style)| {
                        range.start <= start && range.end >= end && *style == expected
                    }),
                    "{filename}: {token:?} should be highlighted as {capture}",
                );
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod layout_tests {
    use super::*;
    use crate::config::ConfigFile;
    use crate::workspace::SaveFile;
    use gpui::{TestAppContext, TestDispatcher, VisualTestContext, px, size};
    use gpui_component::Root;
    use std::process::Command;

    #[::core::prelude::v1::test]
    fn centered_topbar_fits_long_repository_names_and_compacts_navigation() -> Result<()> {
        struct CenteredTopbarPreview(Entity<Workspace>);

        impl Render for CenteredTopbarPreview {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let workspace = self.0.clone();
                let colors = Palette::for_mode(cx.theme().mode);
                let actions = workspace.update(cx, |this, cx| this.topbar_actions(cx, colors));
                TitleBar::new()
                    .h(px(36.))
                    .pl(px(80.))
                    .child(centered_topbar(workspace, actions, colors))
            }
        }

        let fixture = tempfile::tempdir()?;
        let open = |name| -> Result<Arc<Repository>> {
            let root = fixture.path().join(name);
            assert!(
                Command::new("git")
                    .args([
                        "init",
                        "-qb",
                        "feature/a-long-branch-name-for-the-title-bar"
                    ])
                    .arg(&root)
                    .status()?
                    .success()
            );
            Ok(Arc::new(Repository::open(&root)?))
        };
        let short_repo = open("repo")?;
        let long_repo = open("a-much-longer-repository-name-to-test-title-bar-truncation")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                let mut workspace =
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
                workspace.repository = Some(short_repo);
                workspace
            });
            workspace = Some(entity.clone());
            let preview = cx.new(|_| CenteredTopbarPreview(entity));
            Root::new(preview, window, cx)
        });
        let workspace = workspace.unwrap();
        let check = |visual: &mut VisualTestContext, width| {
            visual.simulate_resize(size(px(width), px(480.)));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let docs = visual.debug_bounds("nav-docs").unwrap();
            let work = visual.debug_bounds("nav-workspace").unwrap();
            let git = visual.debug_bounds("nav-git").unwrap();
            let repo = visual.debug_bounds("repository-menu-trigger").unwrap();
            let actions = visual.debug_bounds("workspace-topbar-actions").unwrap();
            assert!(((docs.left() + git.right()) / 2. - px(width / 2.)).abs() <= px(1.));
            assert!(repo.left() >= px(80.) && repo.right() < docs.left());
            assert!(docs.right() < work.left() && work.right() < git.left());
            assert!(git.right() < actions.left());

            (repo.size.width, docs.size.width)
        };
        let (short_trigger, full_nav) = check(visual, 1200.);
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.repository = Some(long_repo);
                cx.notify();
            });
        });
        let (long_trigger, _) = check(visual, 1200.);
        let (narrow_trigger, _) = check(visual, 740.);
        let (_, compact_nav) = check(visual, 620.);
        assert!(short_trigger < long_trigger && narrow_trigger < long_trigger);
        assert!(compact_nav < full_nav);

        let docs = visual.debug_bounds("nav-docs").unwrap();
        visual.simulate_click(docs.center(), Modifiers::none());
        visual.update(|_, cx| assert_eq!(workspace.read(cx).view, WorkspaceView::Docs));

        let repo = visual.debug_bounds("repository-menu-trigger").unwrap();
        visual.simulate_click(repo.center(), Modifiers::none());
        visual.update(|_, cx| assert!(workspace.read(cx).repository_ui.menu_open));
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn editor_status_follows_caret_and_file_line_endings() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let lf_file = "a-long-file-name-for-checking-the-editor-status-bar-layout.txt";
        fs::write(
            root.join(lf_file),
            format!("é😀\n{}\n", "word ".repeat(100)),
        )?;
        fs::write(root.join("crlf.txt"), "first\r\nsecond\r\n")?;
        fs::write(root.join("mixed.txt"), "first\r\nsecond\n")?;
        fs::write(root.join("single-line.txt"), "first")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(740.), px(480.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(PathBuf::from(lf_file)),
                    },
                    window,
                    cx,
                );
            });
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);
        let caret_start = visual.debug_bounds("status-file-position: Ln 1:1").unwrap();
        assert!(visual.debug_bounds("status-file-line-ending: LF").is_some());

        visual.simulate_keystrokes("right right");
        draw(visual);
        assert_eq!(
            visual.debug_bounds("status-file-position: Ln 1:3"),
            Some(caret_start)
        );
        visual.simulate_keystrokes("right");
        draw(visual);
        assert!(
            visual
                .debug_bounds("status-file-position: Ln 2:1")
                .is_some()
        );
        visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                assert!(editor.projected_wrap_rows(1) > 1);
                editor.set_cursor_position(
                    gpui_component::input::Position::new(1, 200),
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        let position = visual
            .debug_bounds("status-file-position: Ln 2:201")
            .unwrap();
        let path = visual.debug_bounds("status-file-path").unwrap();
        let language = visual.debug_bounds("status-file-language").unwrap();
        let encoding = visual.debug_bounds("status-file-encoding").unwrap();
        let controls = visual.debug_bounds("status-file-controls").unwrap();
        for [left, right] in [path, position, language, encoding, controls].array_windows() {
            assert!(left.right() <= right.left());
        }

        let check_status_group = |visual: &mut VisualTestContext, ending| {
            let ending = visual.debug_bounds(ending).unwrap();
            let wrap_button = visual.debug_bounds("status-editor-wrap").unwrap();
            let language = visual.debug_bounds("status-file-language").unwrap();
            let lsp = visual.debug_bounds("status-language-service").unwrap();
            assert_eq!(language.size.height, wrap_button.size.height);
            assert_eq!(language.center().y, wrap_button.center().y);
            assert!((wrap_button.left() - ending.right() - px(4.)).abs() <= px(1.));
            let section_gap = visual.update(|window, _| window.rem_size() * 0.75);
            assert!((lsp.left() - wrap_button.right() - section_gap).abs() <= px(1.));
            wrap_button
        };
        let wrap_button = check_status_group(visual, "status-file-line-ending: LF");
        assert_eq!(wrap_button.size, size(px(22.), px(22.)));
        visual.simulate_click(wrap_button.center(), Modifiers::none());
        draw(visual);
        assert_eq!(visual.debug_bounds("status-editor-wrap"), Some(wrap_button));
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.active_file().unwrap();
            assert!(!file.wrap);
            assert_eq!(file.editor.read(cx).projected_wrap_rows(1), 1);
            assert_eq!(this.session.file_wraps.get(&file.path), Some(&false));
            assert!(this.config.current().editor.soft_wrap);
        });

        for (file, ending) in [
            ("crlf.txt", "status-file-line-ending: CRLF"),
            ("mixed.txt", "status-file-line-ending: CRLF"),
            ("single-line.txt", "status-file-line-ending: LF"),
        ] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from(file), false, window, cx);
                });
            });
            draw(visual);
            check_status_group(visual, ending);
            visual.update(|_, cx| assert!(workspace.read(cx).active_file().unwrap().wrap));
            assert!(
                visual
                    .debug_bounds("status-file-position: Ln 1:1")
                    .is_some()
            );
        }

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.activate_tab(Path::new(lf_file), window, cx)
            });
        });
        draw(visual);
        assert!(visual.debug_bounds("status-file-line-ending: LF").is_some());
        assert!(
            visual
                .debug_bounds("status-file-position: Ln 2:201")
                .is_some()
        );
        visual.update(|_, cx| assert!(!workspace.read(cx).active_file().unwrap().wrap));
        let wrap_menu = |visual: &mut VisualTestContext| {
            let point = visual.debug_bounds("status-editor-wrap").unwrap().center();
            visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::none());
            visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::none());
            draw(visual);
            assert!(visual.debug_bounds("popup-menu-surface").is_some());
        };
        wrap_menu(visual);
        visual.simulate_keystrokes("down down enter");
        draw(visual);
        let path = Path::new(lf_file);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| -> Result<()> {
                assert_eq!(this.session.file_wraps.get(path), Some(&true));
                let mut config = this.config.current().clone();
                config.editor.soft_wrap = false;
                this.commit_settings(config, window, cx)?;
                assert!(this.active_file().unwrap().wrap);
                assert!(!this.files[Path::new("crlf.txt")].wrap);
                let fresh_store = Store::new(fixture.path().join("state"))?;
                let persisted = fresh_store.session(this.repository.as_ref().unwrap())?;
                assert_eq!(persisted.file_wraps, [(path.to_owned(), true)].into());
                this.close_tabs(vec![path.to_owned()], window, cx);
                this.open_file(path.to_owned(), false, window, cx);
                Ok(())
            })
        })?;
        draw(visual);
        visual.update(|_, cx| assert!(workspace.read(cx).active_file().unwrap().wrap));

        wrap_menu(visual);
        visual.simulate_keystrokes("down enter");
        draw(visual);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.active_file().unwrap().wrap);
            assert!(this.session.file_wraps.is_empty());
            assert!(
                this.store
                    .session(this.repository.as_ref().unwrap())
                    .unwrap()
                    .file_wraps
                    .is_empty()
            );
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn definition_jump_reveals_wrapped_caret_on_open_and_at_eof() -> Result<()> {
        use gpui_component::input::RopeExt as _;
        use lsp_types::{Position, Range, ShowDocumentParams};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let source = PathBuf::from("source.txt");
        let target = PathBuf::from("target.txt");
        let prefix = "data ".repeat(240) + "😀 ";
        let text = format!(
            "{}{prefix}definition\n{}last",
            "before\n".repeat(32),
            "after\n".repeat(48)
        );
        fs::write(root.join(&source), "definition\n")?;
        fs::write(root.join(&target), text)?;
        let uri: lsp_types::Uri = url::Url::from_file_path(root.join(&target))
            .unwrap()
            .as_str()
            .parse()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(920.), px(510.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(source.clone()),
                    },
                    window,
                    cx,
                );
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let workspace = workspace.read(cx);
            assert_eq!(workspace.tabs.active(), Some(source.as_path()));
            assert!(!workspace.files.contains_key(&target));
        });

        let jump = |visual: &mut VisualTestContext, line, character, animate| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let start = Position::new(line, character);
                    this.open_definition(
                        ShowDocumentParams {
                            uri: uri.clone(),
                            external: None,
                            take_focus: Some(true),
                            selection: Some(Range::new(start, start)),
                        },
                        window,
                        cx,
                    );
                });
            });
            visual.run_until_parked();
            if animate {
                crate::workspace::finish_scroll_navigation(visual);
            }
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let workspace = workspace.read(cx);
                assert_eq!(workspace.tabs.active(), Some(target.as_path()));
                let editor = workspace.files[&target].editor.read(cx);
                assert!(editor.focus_handle(cx).is_focused(window));
                let offset = editor.cursor();
                let caret = editor.range_to_bounds(&(offset..offset)).unwrap();
                let viewport = editor.input_bounds();
                assert!(caret.top() >= viewport.top() && caret.bottom() <= viewport.bottom());
                (
                    editor.text().offset_to_position(offset),
                    caret.top() - viewport.top(),
                    editor.line_height().unwrap(),
                    editor.projected_wrap_rows(line as usize),
                )
            })
        };
        let (position, inset, line_height, wrapped) =
            jump(visual, 32, prefix.encode_utf16().count() as u32, false);
        assert_eq!(position, Position::new(32, prefix.chars().count() as u32));
        assert!(wrapped > EDITOR_JUMP_CONTEXT_LINES);
        let expected = EDITOR_JUMP_CONTEXT_LINES * line_height;
        assert!(
            (inset - expected).abs() < px(1.),
            "Wrapped caret at {inset:?}, expected {expected:?}"
        );
        assert_eq!(jump(visual, 81, 4, true).0, Position::new(81, 4));
        Ok(())
    }

    /// Saving reports itself without moving the buffer.
    ///
    /// The workspace used to print the save notice in a strip between the tab
    /// bar and the editor, so every save pushed the text down and the editor
    /// jumped. Nothing a routine action reports may take part in this layout.
    #[::core::prelude::v1::test]
    fn saving_keeps_the_editor_in_place() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let file = root.join("notes.txt");
        fs::write(&file, "first line\nsecond line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        let editor_bounds = |visual: &mut VisualTestContext| {
            let tabs = visual
                .debug_bounds("workspace-tab-bar")
                .expect("tab bar bounds");
            let editor = visual
                .debug_bounds("workspace-editor")
                .expect("editor viewport bounds");
            assert_eq!(
                editor.top(),
                tabs.bottom(),
                "something is laid out between the tab bar and the editor"
            );
            editor
        };
        let before = editor_bounds(visual);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.active_file().expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("rewritten\n");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(fs::read_to_string(&file)?, "rewritten\n");
        let after = editor_bounds(visual);
        assert_eq!(before, after, "the editor moved after saving");
        Ok(())
    }

    /// A draft that conflicts with the file on disk asks before it saves.
    ///
    /// The question is a prompt, and the report is a toast; neither inserts a
    /// row between the tab bar and the editor.
    #[::core::prelude::v1::test]
    fn a_conflicted_draft_asks_before_it_saves() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let file = root.join("notes.txt");
        fs::write(&file, "first line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.files.get(Path::new("notes.txt")).expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("draft text\n");
        fs::write(&file, "disk text\n")?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                // What the repository watcher does for a draft that changed on disk.
                this.files
                    .get_mut(Path::new("notes.txt"))
                    .expect("open file")
                    .document
                    .conflict = true;
                this.save(&SaveFile, window, cx);
            });
            assert!(
                window.has_active_dialog(cx),
                "saving a conflicted draft must ask"
            );
        });
        visual.run_until_parked();
        assert_eq!(
            fs::read_to_string(&file)?,
            "disk text\n",
            "the conflicted draft must not be written over the file"
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.reload_from_disk(Path::new("notes.txt"), window, cx);
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.files.get(Path::new("notes.txt")).expect("open file");
            assert!(!file.document.conflict);
            assert_eq!(file.editor.read(cx).text().to_string(), "disk text\n");
        });
        Ok(())
    }

    /// The save itself finds a file that changed on disk and asks right away.
    ///
    /// Before the conflict flag is set, the first save writes through the
    /// checked baseline. Discovering the change there is the only chance to ask
    /// before the draft is lost, and the prompt is the whole message: no error
    /// toast next to it, and no toast for a state the tab badge already marks.
    #[::core::prelude::v1::test]
    fn a_save_that_finds_the_file_changed_requires_a_fresh_overwrite_confirmation() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let file = root.join("notes.txt");
        fs::write(&file, "first line\n")?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1150.), px(760.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("notes.txt")),
                    },
                    window,
                    cx,
                );
            });
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.files.get(Path::new("notes.txt")).expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("draft text\n");
        fs::write(&file, "external text\n")?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
        });
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "the save that finds the change must ask"
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), "external text\n");
        });
        assert!(
            visual.debug_bounds("notification-icon").is_none(),
            "the prompt is the only message for a conflict"
        );
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let file = this.files.get(Path::new("notes.txt")).expect("open file");
            assert!(file.document.conflict);
            assert!(file.editor.read(cx).is_editable());
        });

        let overwrite = visual
            .debug_bounds("overwrite-disk")
            .expect("overwrite action is visible");
        fs::write(&file, "newer disk text\n")?;
        visual.simulate_click(overwrite.center(), Modifiers::default());
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "the newer version requires a new decision"
            );
        });
        assert_eq!(fs::read_to_string(&file)?, "newer disk text\n");

        let overwrite = visual
            .debug_bounds("overwrite-disk")
            .expect("overwrite action for the newer version is visible");
        visual.simulate_click(overwrite.center(), Modifiers::default());
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(fs::read_to_string(&file)?, "draft text\n");
        visual.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            let file = workspace
                .read(cx)
                .files
                .get(Path::new("notes.txt"))
                .unwrap();
            assert!(!file.document.conflict);
            assert!(!file.is_dirty());
        });
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    #[::core::prelude::v1::test]
    fn app_menu_trigger_renders_in_topbar_and_open_local_file_removed_from_repo_menu() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture
            .path()
            .join("repository-with-a-long-name-for-the-title-bar");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);
        let start_menu = visual.debug_bounds("app-menu-trigger").unwrap();
        visual.simulate_click(start_menu.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_none());
        assert!(
            visual
                .debug_bounds("app-menu-item:0")
                .unwrap()
                .contains(&start_menu.center())
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_some());

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });
        visual.simulate_resize(size(px(740.), px(480.)));
        draw(visual);

        let menu = visual
            .debug_bounds("app-menu-trigger")
            .expect("compact app menu trigger must appear in title bar");
        let repo = visual
            .debug_bounds("repository-menu-trigger")
            .expect("repository trigger must appear in title bar");
        let docs = visual
            .debug_bounds("nav-docs")
            .expect("navigation switcher must appear when menu bar is collapsed");
        assert!(repo.right() < menu.left());
        assert!(menu.right() < docs.left());

        visual.simulate_click(menu.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("app-menu-trigger").is_none());
        assert_eq!(
            visual.debug_bounds("inline-app-menu-bar").unwrap().left(),
            menu.left()
        );
        assert!(visual.debug_bounds("nav-docs").is_none());
        assert!(visual.debug_bounds("nav-workspace").is_none());
        assert!(visual.debug_bounds("nav-git").is_none());

        let file_item = visual
            .debug_bounds("app-menu-item:0")
            .expect("first top-level menu item must be visible when expanded");
        assert!(file_item.contains(&menu.center()));
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(0)
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());

        let edit_item = visual
            .debug_bounds("app-menu-item:1")
            .expect("second top-level menu item must be visible when expanded");
        visual.simulate_mouse_move(edit_item.center(), None, Modifiers::none());
        draw(visual);
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(1)
        );
        assert!(visual.debug_bounds("popup-menu-surface").is_some());

        visual.simulate_keystrokes("right");
        draw(visual);
        assert_eq!(
            visual.read(|cx| workspace.read(cx).inline_menu_active_index()),
            Some(2)
        );
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("inline-app-menu-bar").is_none());
        assert_eq!(visual.debug_bounds("app-menu-trigger"), Some(menu));
        assert!(visual.debug_bounds("nav-docs").is_some());

        visual.simulate_click(menu.center(), Modifiers::none());
        draw(visual);
        visual.simulate_click(repo.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("inline-app-menu-bar").is_none());
        assert!(visual.debug_bounds("repository-menu-lists").is_some());
        assert!(visual.debug_bounds("open-local-file-menu").is_none());
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn finish_scroll_navigation(visual: &mut gpui::VisualTestContext) {
    for _ in 0..12 {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(20));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}
