use rust_i18n::t;

mod agent_panel;
pub mod app_coordinator;
pub mod app_menu;
mod audio_preview;
mod caret_hints;
mod chrome;
mod clipboard_images;
mod code_screenshot;
mod code_theme;
mod config_watch;
mod conflict_editor;
mod conflict_status;
mod document_navigation;
mod document_translation;
mod documents;
mod edit_history;
mod editor_diagnostics;
mod editor_git;
mod editor_preview;
mod file_details;
mod file_drop;
mod file_icons;
mod file_open;
mod file_probe;
mod file_save;
mod file_tabs;
mod file_tree;
pub(crate) mod find;
mod folder_icons;
mod git_history;
mod git_panel;
mod git_time;
mod go_to_line;
mod hover_info;
pub(crate) use hover_info::file_hover_card;
pub(crate) mod image_preview;
mod image_tab;
mod inlay_hints;
mod language_actions;
mod language_picker;
mod language_service;
mod large_file;
mod lean_gutter;
mod lean_infoview;
mod line_alignment;
mod locator;
mod markdown_editing;
mod markdown_links;
mod markdown_titles;
mod path_completion;
mod project_gradient;
mod repo_sync;
mod repository_lifecycle;
mod repository_ui;
#[cfg(test)]
mod scroll_benchmarks;
mod selection_highlight;
mod session;
mod settings;
mod shortcuts;
mod sidebar;
mod source_history;
mod standalone;
mod status_bar;
mod system_files;
mod terminal;
mod theme;
pub(crate) mod toast;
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

pub use agent_panel::{
    FindInAgent, FocusAgentComposer, ManageAgentSessions, NewAgentSession, SendActiveFileToAgent,
    SendLeanGoalToAgent, SendSelectionToAgent, ToggleAgentPanel,
};
pub use app_menu::{
    ClearRecentItems, CloseWindow, CycleTheme, HideApp, MinimizeWindow, NewFile, NewWindow,
    OpenContainingRepository, OpenLocalFile, OpenLocalFileStandalone, QuitApp, SaveFileAs,
    SelectLanguage, ZoomWindow,
};
pub(in crate::workspace) use chrome::{
    DARK_PANE_DIVIDER, FILE_TOOLBAR_HEIGHT, FILE_TREE_MIN_WIDTH, PANE_RESIZE_GUTTER,
    PANE_RESIZE_HIT_WIDTH, PANE_SHADOW_OPACITY, STATUS_BUTTON_HEIGHT, TAB_BAR_BUTTON_SIZE,
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_ICON_SIZE, TOPBAR_HEIGHT, centered_topbar,
    compact_icon_control, corner_resize_handle, editor_row_at_point, editor_scroll_viewport,
    nav_item, pane_edge, pane_resize_handle, quiet_button, resize_from_corner,
    search_field_background, search_input, status_button, tab_bar_icon_button,
    tab_bar_icon_control, titlebar_actions, toolbar_icon_button, topbar_segment, topbar_segments,
    worktree_marker,
};
pub(crate) use chrome::{
    PaneDrag, action_button, baseline_aligned, baseline_shift, compact_icon_button,
    dialog_action_button, file_name_font_size, icon, icon_button, input_icon_inset, pane_scrollbar,
    panel_resize, scroll_row_with_context, scroll_viewport_background, text_base_size,
};
pub(crate) use document_translation::TranslationView;
#[cfg(test)]
use file_open::EDITOR_JUMP_CONTEXT_LINES;
pub(in crate::workspace) use file_open::{
    DiffSource, FileBuffer, FileOpen, ReviewBufferCallback, SourcePosition, associated_highlight,
    file_name, flash_editor_range, format_binary_size, initial_shebang_lsp_language, preview_click,
    reveal_editor_range, source_highlighter_factory,
};
pub(crate) use file_open::{first_line_of, language_for, language_for_source};
pub use lean_infoview::{PinLeanGoal, RestartLeanFile, ToggleLeanInfoView};
pub(in crate::workspace) use repository_lifecycle::RECENT_REPOSITORY_LIMIT;
pub use theme::apply_theme;
pub(crate) use theme::{Palette, ui_code_font};
use theme::{apply_theme_with_fonts, code_font_features};
pub use window_bounds::{repository_window_bounds, standalone_window_bounds};

#[doc(hidden)]
pub fn initialize_builtin_languages(cx: &mut gpui::App) {
    crate::language::resources::LanguageResources::initialize(cx);
}

use editor_preview::{EditorPreviews, PreviewKind};
use file_details::{EditorLoad, FileInformation};
use file_icons::file_type_icon;
use git_panel::GitPanel;
use language_service::{LanguageServicePanel, ServerProject, WorktreeLanguageState};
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
    ActiveTheme, Disableable as _, Icon, Placement, Selectable as _, Sizable as _, StyledExt,
    Theme, ThemeMode, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{
        Editor, EditorState, Enter, IndentInline, Input, InputEvent, InputState, Rope, Search,
    },
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    native_menu::NativeMenu,
    resizable::HandleEdge,
    scroll::{ScrollbarAxis, ScrollbarMode},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex, window_corner_radii,
};
use gpui_kit_assets::IconName;

use crate::{
    config::{ConfigFile, Lsp, Theme as ThemePreference},
    docs::{self, Destination, DocReader, DocumentTree},
    image_viewer::PreviewModal,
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
        CompleteSuggestion,
        FindInDocument,
        FindNextMatch,
        FindPreviousMatch,
        OpenLocator,
        FindReferences,
        FormatDocument,
        GoToLine,
        SaveFile,
        ToggleInlayHints,
        ToggleLanguageWrap,
        ToggleLineNumbers,
        ToggleRenderWhitespace,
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
pub(in crate::workspace) struct CopyPathAndLine(String);

impl CopyPathAndLine {
    pub(in crate::workspace) fn new(path: &Path, line: usize) -> Self {
        Self(format!("{}:{line}", paths::display(path)))
    }

    pub(in crate::workspace) fn menu(self, menu: NativeMenu) -> NativeMenu {
        menu.menu_with_icon(
            t!("editor.copy_path_and_line"),
            IconName::Link2,
            Box::new(self),
        )
    }

    pub(in crate::workspace) fn copy(&self, _: &mut Window, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.0.clone()));
    }

    pub(in crate::workspace) fn copy_with_feedback(&self, window: &mut Window, cx: &mut App) {
        self.copy(window, cx);
        toast::path_and_line_copied(&self.0, window, cx);
    }
}

pub(in crate::workspace) enum DocumentNavigation {
    Record(Option<crate::session::SourceLocation>),
    Replay {
        index: usize,
        location: crate::session::DocumentLocation,
    },
}

pub(in crate::workspace) struct DocumentOpen {
    pub(in crate::workspace) navigation: Option<DocumentNavigation>,
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) fragment: Option<String>,
    pub(in crate::workspace) position: Option<(std::ops::Range<usize>, [u8; 32])>,
}

#[derive(Default)]
pub(in crate::workspace) struct DraftWrite {
    pub(in crate::workspace) revision: u64,
    pub(in crate::workspace) result: Option<Result<bool>>,
}

pub(in crate::workspace) struct OpenFile {
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) document: Document,
    pub(in crate::workspace) editor: Entity<EditorState>,
    pub(in crate::workspace) language_override: Option<String>,
    pub(in crate::workspace) detected_language: SharedString,
    pub(in crate::workspace) _shebang_lsp_task: Task<()>,
    pub(in crate::workspace) committed: Rope,
    pub(in crate::workspace) committed_invalid_utf8: Arc<Vec<InvalidUtf8>>,
    pub(in crate::workspace) saved: Rope,
    pub(in crate::workspace) draft_write: Arc<Mutex<DraftWrite>>,
    pub(in crate::workspace) revision: u64,
    pub(in crate::workspace) queued_revision: Option<u64>,
    pub(in crate::workspace) draft_deferred: bool,
    pub(in crate::workspace) _changes: Subscription,
    pub(in crate::workspace) _editor_observer: Subscription,
    pub(in crate::workspace) _input_edits: Subscription,
    pub(in crate::workspace) newline: Option<crate::lsp::Newline>,
    pub(in crate::workspace) newline_task: Task<()>,
    pub(in crate::workspace) server_project: Option<ServerProject>,
    pub(in crate::workspace) language_server: Option<Rc<EditorLsp>>,
    pub(in crate::workspace) _lsp_resolve: Task<()>,
    pub(in crate::workspace) _lsp_refresh: Task<()>,
    pub(in crate::workspace) lsp_folding_task: Task<()>,
    pub(in crate::workspace) auto_save_task: Task<()>,
    pub(in crate::workspace) diagnostic_settler: Rc<RefCell<language_service::DiagnosticSettler>>,
    pub(in crate::workspace) lean_gutter: lean_gutter::LeanGutterState,
    pub(in crate::workspace) inlay_hints: inlay_hints::InlayHints,
    pub(in crate::workspace) caret_hints: caret_hints::CaretHints,
    pub(in crate::workspace) selection_highlight: selection_highlight::SelectionHighlight,
    pub(in crate::workspace) dirty: bool,
    pub(in crate::workspace) large_file: bool,
    pub(in crate::workspace) wrap_may_lag: bool,
    pub(in crate::workspace) saved_revision: u64,
    pub(in crate::workspace) pending_draft: bool,
    pub(in crate::workspace) unconfirmed_save: Option<(Rope, Arc<Vec<InvalidUtf8>>)>,
    pub(in crate::workspace) external: Option<([u8; 32], Rope, Arc<Vec<InvalidUtf8>>)>,
    pub(in crate::workspace) missing: bool,
    pub(in crate::workspace) sync_revision: u64,
    pub(in crate::workspace) wrap: bool,
    pub(in crate::workspace) line_numbers: bool,
    pub(in crate::workspace) indentation_override: Option<gpui_component::input::TabSize>,
    pub(in crate::workspace) indentation_source: crate::indentation::IndentationSource,
    pub(in crate::workspace) git: editor_git::EditorGit,
    pub(in crate::workspace) conflict: conflict_editor::ConflictBufferState,
    pub(in crate::workspace) restore_position: Option<FilePosition>,
    pub(in crate::workspace) vim: vim::Source,
}

impl OpenFile {
    pub(in crate::workspace) fn has_unsaved_changes(&self) -> bool {
        self.committed != self.saved
            || self.committed_invalid_utf8 != self.document.saved_invalid_utf8
    }

    pub(in crate::workspace) fn is_dirty(&self) -> bool {
        if self.large_file {
            self.dirty || self.revision != self.saved_revision
        } else {
            self.dirty || (self.pending_draft && self.has_unsaved_changes())
        }
    }

    pub(in crate::workspace) fn flush_draft(
        &mut self,
        repo: Option<&Repository>,
        store: &Store,
    ) -> Result<()> {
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

    pub(in crate::workspace) fn apply_wrap(
        &mut self,
        wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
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
pub(in crate::workspace) struct TreeRow {
    pub(in crate::workspace) entry: Entry,
    pub(in crate::workspace) depth: usize,
    pub(in crate::workspace) parent: Option<usize>,
    pub(in crate::workspace) subtree_end: usize,
    pub(in crate::workspace) expanded: bool,
    pub(in crate::workspace) dimmed: bool,
    pub(in crate::workspace) guides: file_tree::TreeGuides,
}

pub(in crate::workspace) struct LspState {
    pub(in crate::workspace) startup_lsp: Lsp,
    pub(in crate::workspace) lsp_window: AnyWindowHandle,
    pub(in crate::workspace) worktree_language: WorktreeLanguageState,
    pub(in crate::workspace) lsp_panel: Option<LanguageServicePanel>,
    pub(in crate::workspace) external_origins: HashMap<PathBuf, ServerProject>,
    pub(in crate::workspace) preview_lsp_debounce: Option<PathBuf>,
    pub(in crate::workspace) language_action_groups: BTreeMap<u64, Vec<PathBuf>>,
    pub(in crate::workspace) language_rename: Task<()>,
    pub(in crate::workspace) language_format: Task<()>,
    #[cfg(test)]
    pub(in crate::workspace) slow_startup_delay_override: Option<std::time::Duration>,
}

impl LspState {
    fn new(startup_lsp: Lsp, lsp_window: AnyWindowHandle) -> Self {
        Self {
            startup_lsp,
            lsp_window,
            worktree_language: WorktreeLanguageState::default(),
            lsp_panel: None,
            external_origins: HashMap::new(),
            preview_lsp_debounce: None,
            language_action_groups: BTreeMap::new(),
            language_rename: Task::ready(()),
            language_format: Task::ready(()),
            #[cfg(test)]
            slow_startup_delay_override: None,
        }
    }
}

pub(in crate::workspace) struct DocsState {
    pub(in crate::workspace) docs_tree: Rc<DocumentTree>,
    pub(in crate::workspace) docs_expanded: BTreeSet<PathBuf>,
    pub(in crate::workspace) docs_tree_task: Task<()>,
    pub(in crate::workspace) docs_tree_reveal: Option<repo_sync::TreeRevealTarget>,
    pub(in crate::workspace) docs_tree_seeded: bool,
    pub(in crate::workspace) docs_scan_pending: bool,
    pub(in crate::workspace) docs_tree_complete: bool,
    pub(in crate::workspace) recent_docs: VecDeque<documents::CachedDocs>,
    pub(in crate::workspace) docs_tree_loading: bool,
    pub(in crate::workspace) docs_tree_dirty: bool,
    pub(in crate::workspace) doc_loading: Option<DocumentOpen>,
    pub(in crate::workspace) doc_open_failed: bool,
    pub(in crate::workspace) doc_reload_warning: Option<SharedString>,
    pub(in crate::workspace) doc_task: Task<()>,
    pub(in crate::workspace) doc_sync: Task<()>,
    pub(in crate::workspace) doc_refresh_after_open: Option<PathBuf>,
    pub(in crate::workspace) open_documents_list: bool,
    pub(in crate::workspace) open_documents_scroll: UniformListScrollHandle,
    pub(in crate::workspace) document_list_selection: usize,
    pub(in crate::workspace) document_list_trigger: FocusHandle,
    pub(in crate::workspace) document_list_focus: FocusHandle,
    pub(in crate::workspace) cleaning_open_documents: bool,
    pub(in crate::workspace) clean_open_documents_task: Task<()>,
}

impl DocsState {
    fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            docs_tree: Rc::default(),
            docs_expanded: BTreeSet::new(),
            docs_tree_task: Task::ready(()),
            docs_tree_reveal: None,
            docs_tree_seeded: false,
            docs_scan_pending: false,
            docs_tree_complete: false,
            recent_docs: VecDeque::new(),
            docs_tree_loading: false,
            docs_tree_dirty: true,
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
            cleaning_open_documents: false,
            clean_open_documents_task: Task::ready(()),
        }
    }
}

pub(in crate::workspace) struct TreeUiState {
    pub(in crate::workspace) tree_status_task: Task<()>,
    pub(in crate::workspace) tree_load_pending: BTreeSet<PathBuf>,
    pub(in crate::workspace) tree_reveal: Option<repo_sync::TreeRevealTarget>,
    pub(in crate::workspace) tree_operation_reveal: Option<repo_sync::TreeOperationReveal>,
    pub(in crate::workspace) tree_selected: Option<PathBuf>,
    pub(in crate::workspace) tree_status: Rc<file_tree::TreeStatus>,
    pub(in crate::workspace) tree_edit: Option<file_tree::TreeEdit>,
    pub(in crate::workspace) tree_focus: FocusHandle,
    pub(in crate::workspace) tree_keyboard_path: PathBuf,
    pub(in crate::workspace) tree_selection: BTreeSet<PathBuf>,
    pub(in crate::workspace) tree_selection_anchor: Option<PathBuf>,
    pub(in crate::workspace) tree_drop_target: Option<(PathBuf, bool)>,
    pub(in crate::workspace) tree_clipboard: Option<tree_transfer::TreeClipboard>,
}

impl TreeUiState {
    fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            tree_status_task: Task::ready(()),
            tree_load_pending: BTreeSet::new(),
            tree_reveal: None,
            tree_operation_reveal: None,
            tree_selected: None,
            tree_status: Rc::default(),
            tree_edit: None,
            tree_focus: cx.focus_handle(),
            tree_keyboard_path: PathBuf::new(),
            tree_selection: BTreeSet::new(),
            tree_selection_anchor: None,
            tree_drop_target: None,
            tree_clipboard: None,
        }
    }
}

pub(in crate::workspace) struct TabBarState {
    pub(in crate::workspace) tab_scroll: ScrollHandle,
    pub(in crate::workspace) tab_viewport_width: Pixels,
    pub(in crate::workspace) tabs_overflow: bool,
    pub(in crate::workspace) open_files_list: bool,
    pub(in crate::workspace) open_files_scroll: UniformListScrollHandle,
    pub(in crate::workspace) close_queue: VecDeque<PathBuf>,
    pub(in crate::workspace) confirming_close: bool,
    pub(in crate::workspace) after_tab_close: Option<AfterTabClose>,
}

impl TabBarState {
    fn new() -> Self {
        Self {
            tab_scroll: ScrollHandle::new(),
            tab_viewport_width: px(0.),
            tabs_overflow: false,
            open_files_list: false,
            open_files_scroll: UniformListScrollHandle::new(),
            close_queue: VecDeque::new(),
            confirming_close: false,
            after_tab_close: None,
        }
    }
}

pub(in crate::workspace) struct ImagePreviewState {
    pub(in crate::workspace) image_preview: Option<Entity<PreviewModal>>,
    pub(in crate::workspace) image_preview_focus: FocusHandle,
    pub(in crate::workspace) image_viewer_focus: FocusHandle,
    pub(in crate::workspace) image_preview_return_focus: Option<FocusHandle>,
}

impl ImagePreviewState {
    fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            image_preview: None,
            image_preview_focus: cx.focus_handle(),
            image_viewer_focus: cx.focus_handle(),
            image_preview_return_focus: None,
        }
    }
}

pub(in crate::workspace) struct WindowSessionState {
    pub(in crate::workspace) session_write: Arc<Mutex<session::SessionWriter>>,
    pub(in crate::workspace) session_revision: u64,
    pub(in crate::workspace) startup_view: Option<WorkspaceView>,
    pub(in crate::workspace) saved_window: Option<(WindowSlot, WindowGeometry)>,
    pub(in crate::workspace) pending_window: Option<(WindowSlot, WindowGeometry)>,
    pub(in crate::workspace) window_write: Task<()>,
}

impl WindowSessionState {
    fn new(startup_view: Option<WorkspaceView>) -> Self {
        Self {
            session_write: Arc::default(),
            session_revision: 0,
            startup_view,
            saved_window: None,
            pending_window: None,
            window_write: Task::ready(()),
        }
    }
}

pub(in crate::workspace) struct StandaloneState {
    pub(in crate::workspace) standalone: bool,
    pub(in crate::workspace) standalone_home: Option<PathBuf>,
    pub(in crate::workspace) untitled_titles: HashMap<PathBuf, String>,
    pub(in crate::workspace) untitled_destinations: HashMap<PathBuf, PathBuf>,
    pub(in crate::workspace) standalone_watched_dirs: BTreeSet<PathBuf>,
}

impl StandaloneState {
    fn new(standalone: bool) -> Self {
        Self {
            standalone,
            standalone_home: standalone
                .then(dirs::home_dir)
                .flatten()
                .filter(|home| home.is_absolute())
                .map(|home| home.canonicalize().unwrap_or(home)),
            untitled_titles: HashMap::new(),
            untitled_destinations: HashMap::new(),
            standalone_watched_dirs: BTreeSet::new(),
        }
    }
}

pub(in crate::workspace) struct ConflictUiState {
    pub(in crate::workspace) conflict_data_loading: HashSet<PathBuf>,
    pub(in crate::workspace) conflict_session_gen: u64,
    pub(in crate::workspace) conflict_session_task: Task<()>,
    pub(in crate::workspace) special_conflict_previews:
        HashMap<PathBuf, conflict_editor::SpecialConflictImages>,
    pub(in crate::workspace) conflict_status: conflict_status::ConflictStatusState,
    pub(in crate::workspace) conflict_status_open: bool,
}

impl ConflictUiState {
    fn new() -> Self {
        Self {
            conflict_data_loading: HashSet::new(),
            conflict_session_gen: 0,
            conflict_session_task: Task::ready(()),
            special_conflict_previews: HashMap::new(),
            conflict_status: Default::default(),
            conflict_status_open: false,
        }
    }
}

struct EditorPaneView(WeakEntity<Workspace>);

impl Render for EditorPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |workspace, cx| {
                let mode = cx.theme().mode;
                let colors = Palette::for_mode(mode);
                let viewport_width = window.viewport_size().width;
                let has_tree_gradient = workspace.visible_file_tree_width(viewport_width).is_some()
                    && workspace.tree_pane_gradient(mode, colors).is_some();
                let corner = if has_tree_gradient {
                    project_gradient::EDITOR_CORNER
                } else {
                    px(0.)
                };
                let inner = if workspace.view == WorkspaceView::Docs {
                    workspace.docs_content(window, cx, colors, corner)
                } else {
                    workspace.content(window, cx, colors, corner)
                };
                workspace
                    .file_drop_area(inner, cx, colors)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

struct WorkspaceCachedViews {
    topbar: Entity<chrome::TopbarView>,
    sidebar: Entity<sidebar::SidebarView>,
    editor_pane: Entity<EditorPaneView>,
    status_bar: Entity<status_bar::StatusBarView>,
}

impl WorkspaceCachedViews {
    fn new(cx: &mut Context<Workspace>) -> Self {
        let weak = cx.weak_entity();
        Self {
            topbar: cx.new(|_| chrome::TopbarView(weak.clone())),
            sidebar: cx.new(|_| sidebar::SidebarView(weak.clone())),
            editor_pane: cx.new(|_| EditorPaneView(weak.clone())),
            status_bar: cx.new(|_| status_bar::StatusBarView(weak)),
        }
    }
}

pub struct Workspace {
    pub(in crate::workspace) store: Arc<Store>,
    pub(in crate::workspace) config: ConfigFile,
    pub(in crate::workspace) vim: vim::WorkspaceState,
    pub(in crate::workspace) _vim_key_interceptor: Subscription,
    pub(in crate::workspace) ai: crate::ai::Service,
    pub(in crate::workspace) settings: Option<SettingsWindow>,
    pub(in crate::workspace) messages: Entity<toast::Messages>,
    pub(in crate::workspace) lsp: LspState,
    pub(in crate::workspace) editor_font: Option<SharedString>,
    pub(in crate::workspace) terminal_font: Option<SharedString>,
    pub(in crate::workspace) repository: Option<Arc<Repository>>,
    pub(in crate::workspace) subrepos: Arc<Vec<crate::repository::SubRepository>>,
    pub(in crate::workspace) subrepos_task: Task<()>,
    // Refresh the tree without replacing the active repository's identity for in-flight work.
    pub(in crate::workspace) repository_snapshot: Option<Arc<Repository>>,
    pub(in crate::workspace) recent_ssh_repositories: VecDeque<Arc<Repository>>,
    pub(in crate::workspace) tree: TreeUiState,
    pub(in crate::workspace) docs_state: DocsState,
    pub(in crate::workspace) repository_watch_pending: bool,
    pub(in crate::workspace) workspace_refresh: Task<()>,
    pub(in crate::workspace) workspace_refresh_pending: crate::git::watch::RepoChanges,
    pub(in crate::workspace) workspace_refreshing: bool,
    pub(in crate::workspace) tree_busy: bool,
    pub(in crate::workspace) system_files: system_files::SystemFiles,
    pub(in crate::workspace) standalone_state: StandaloneState,
    pub(in crate::workspace) language_picker: language_picker::LanguagePicker,
    pub(in crate::workspace) go_to_line: go_to_line::GoToLinePicker,
    pub(in crate::workspace) editor_diagnostics: editor_diagnostics::EditorDiagnostics,
    #[cfg(not(target_os = "macos"))]
    pub(in crate::workspace) app_menu: app_menu::InlineAppMenu,
    pub(in crate::workspace) docs_tree_width: Pixels,
    pub(in crate::workspace) editor_tree_width: Pixels,
    pub(crate) outline_width: Pixels,
    pub(crate) outline_visibility: Option<bool>,
    pub(in crate::workspace) expanded: BTreeSet<PathBuf>,
    pub(in crate::workspace) rows: Rc<Vec<TreeRow>>,
    pub(in crate::workspace) tree_scroll: UniformListScrollHandle,
    pub(in crate::workspace) tree_horizontal: file_tree::TreeHorizontalScroll,
    pub(in crate::workspace) tree_motion: std::cell::RefCell<tree_motion::TreeMotion<TreeRow>>,
    pub(in crate::workspace) tabs: TabSession,
    pub(in crate::workspace) source_caret: Option<(u64, crate::session::SourceLocation)>,
    pub(in crate::workspace) source_click: Option<(u64, crate::session::SourceLocation)>,
    pub(in crate::workspace) files: HashMap<PathBuf, OpenFile>,
    pub(in crate::workspace) large_files: HashMap<PathBuf, Entity<large_file::LargeFileView>>,
    pub(in crate::workspace) file_information_focus: FocusHandle,
    pub(in crate::workspace) file_information: HashMap<PathBuf, FileInformation>,
    pub(in crate::workspace) file_formats: Rc<HashMap<PathBuf, file_icons::KnownFormat>>,
    pub(in crate::workspace) file_probes: file_probe::FileProbes,
    pub(in crate::workspace) markdown_titles: markdown_titles::MarkdownTitles,
    pub(in crate::workspace) tab_bar: TabBarState,
    pub(in crate::workspace) view: WorkspaceView,
    pub(in crate::workspace) git: Option<Entity<GitPanel>>,
    pub(in crate::workspace) git_edit: HashSet<PathBuf>,
    pub(in crate::workspace) git_history: git_history::GitHistory,
    pub(in crate::workspace) commit_markers: editor_git::commits::CommitMarkers,
    pub(in crate::workspace) git_watch: Task<()>,
    pub(in crate::workspace) conflict_session: Option<crate::git::ConflictSession>,
    pub(in crate::workspace) conflict_data: HashMap<PathBuf, crate::git::ConflictFileData>,
    pub(in crate::workspace) conflict_busy: bool,
    pub(in crate::workspace) conflict_ui: ConflictUiState,
    pub(in crate::workspace) doc: Option<Entity<DocReader>>,
    pub(in crate::workspace) focus: FocusHandle,
    pub(in crate::workspace) repository_ui: RepositoryUi,
    pub(in crate::workspace) locator: locator::Locator,
    pub(in crate::workspace) terminals: terminal::Terminals,
    pub(in crate::workspace) file_task: Task<()>,
    pub(in crate::workspace) image_ui: ImagePreviewState,
    pub(in crate::workspace) images: HashMap<PathBuf, image_tab::ImageTab>,
    pub(in crate::workspace) editor_previews: EditorPreviews,
    pub(in crate::workspace) lean_infoview: lean_infoview::LeanInfoViewState,
    pub(in crate::workspace) agent_panel: agent_panel::AgentPanelState,
    pub(in crate::workspace) document_translation: document_translation::DocumentTranslation,
    pub(in crate::workspace) audio_preview: audio_preview::AudioPreview,
    pub(in crate::workspace) review_loads: HashMap<PathBuf, Vec<ReviewBufferCallback>>,
    pub(in crate::workspace) saving: BTreeSet<PathBuf>,
    pub(in crate::workspace) formatting_for_save: HashSet<PathBuf>,
    pub(in crate::workspace) last_render_whitespace: crate::config::RenderWhitespace,
    pub(in crate::workspace) connection_watch: Task<()>,
    pub(in crate::workspace) worktree_watch: Task<()>,
    pub(in crate::workspace) repository_watch: Task<()>,
    pub(in crate::workspace) repository_watch_active: bool,
    pub(in crate::workspace) loading_file: Option<(PathBuf, FileOpen)>,
    pub(in crate::workspace) visible_editor: Option<EntityId>,
    pub(in crate::workspace) draft_task: Task<()>,
    pub(in crate::workspace) session: WorktreeSession,
    pub(in crate::workspace) window_session: WindowSessionState,
    cached_views: WorkspaceCachedViews,
    tree_pane_gradient: RefCell<Option<(PathBuf, ThemeMode, PaneGradient)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum RepositoryOpen {
    Direct,
    Cli,
    Remembered,
    Start { remembered: bool },
    Recovery,
    Locator { remembered: bool },
}

pub(in crate::workspace) enum AfterTabClose {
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
        language_service::LspRegistry::ensure(cx);
        let config = config_watch::subscribe(config, window, cx);
        let messages =
            toast::Messages::attach(config.current().notifications.do_not_disturb, window, cx);
        ui_scale::apply(config.current().appearance.ui_scale_percent, window, cx);
        let editor_font = Self::configured_editor_font(config.current(), cx);
        let terminal_font = Self::configured_terminal_font(config.current(), cx);
        let startup_lsp = config.current().lsp.clone();
        let last_render_whitespace = match config.current().editor.render_whitespace {
            crate::config::RenderWhitespace::None => crate::config::RenderWhitespace::All,
            mode => mode,
        };
        let ai = store.ai(&config);
        let vim_key_interceptor = Self::intercept_vim_keys(window, cx);
        let agent_font_size = px(config.current().agent.font_size as f32);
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
            lsp: LspState::new(startup_lsp, window.window_handle()),
            editor_font,
            terminal_font,
            repository: None,
            subrepos: Arc::default(),
            subrepos_task: Task::ready(()),
            repository_snapshot: None,
            recent_ssh_repositories: VecDeque::new(),
            tree: TreeUiState::new(cx),
            docs_state: DocsState::new(cx),
            repository_watch_pending: false,
            workspace_refresh: Task::ready(()),
            workspace_refresh_pending: Default::default(),
            workspace_refreshing: false,
            tree_busy: false,
            system_files: Default::default(),
            standalone_state: StandaloneState::new(standalone),
            language_picker: language_picker::LanguagePicker::new(cx),
            go_to_line: go_to_line::GoToLinePicker::new(cx),
            editor_diagnostics: editor_diagnostics::EditorDiagnostics::new(cx),
            #[cfg(not(target_os = "macos"))]
            app_menu: app_menu::InlineAppMenu::new(cx),
            docs_tree_width: px(240.),
            editor_tree_width: px(240.),
            outline_width: px(195.),
            outline_visibility: None,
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
            tab_bar: TabBarState::new(),
            view: view.unwrap_or_default(),
            git: None,
            git_edit: HashSet::new(),
            git_history: Default::default(),
            commit_markers: Default::default(),
            git_watch: Task::ready(()),
            conflict_session: None,
            conflict_data: HashMap::new(),
            conflict_busy: false,
            conflict_ui: ConflictUiState::new(),
            doc: None,
            focus,
            file_task: Task::ready(()),
            image_ui: ImagePreviewState::new(cx),
            images: HashMap::new(),
            editor_previews: EditorPreviews::default(),
            lean_infoview: lean_infoview::LeanInfoViewState::default(),
            agent_panel: agent_panel::AgentPanelState::new(agent_font_size, window, cx),
            document_translation: Default::default(),
            audio_preview: audio_preview::AudioPreview::default(),
            review_loads: HashMap::new(),
            saving: BTreeSet::new(),
            formatting_for_save: HashSet::new(),
            last_render_whitespace,
            connection_watch: Task::ready(()),
            worktree_watch: Task::ready(()),
            repository_watch: Task::ready(()),
            repository_watch_active: false,
            loading_file: None,
            visible_editor: None,
            draft_task: Task::ready(()),
            session: WorktreeSession::default(),
            window_session: WindowSessionState::new(view),
            cached_views: WorkspaceCachedViews::new(cx),
            tree_pane_gradient: RefCell::new(None),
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
                let paths: Vec<PathBuf> = this.files.keys().cloned().collect();
                this.auto_save_on_focus_change(paths, window, cx);
            }
            if window.is_window_active() {
                app_coordinator::AppCoordinator::mark_active(window.window_handle(), cx);
                if this.repository_watch_active {
                    this.sync_document_paths(this.files.keys().cloned().collect(), window, cx);
                    this.refresh_selected_document(window, cx);
                } else {
                    this.rescan_workspace(window, cx);
                }
                this.sync_lsp_registry(cx);
                if this.view == WorkspaceView::Editor {
                    this.ensure_active_file_language_service(cx);
                }
            }
        })
        .detach();
        if workspace.standalone_state.standalone {
            workspace.watch_repository(window, cx);
        }
        workspace
    }

    pub(in crate::workspace) fn switch_view(
        &mut self,
        view: WorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view_to(view, None, window, cx);
    }

    pub(in crate::workspace) fn switch_view_shortcut(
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

    pub(in crate::workspace) fn switch_view_from_topbar(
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
            if let Some(pending) = &mut self.docs_state.doc_loading {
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
            if self.doc.is_none() && self.docs_state.doc_open_failed {
                return;
            }
        } else if let Some((_, FileOpen::Restore { from: pending, .. })) = &mut self.loading_file {
            *pending = Some(from);
            return;
        }
        self.record_navigation(Some(from), self.topbar_location(cx));
    }

    pub(in crate::workspace) fn switch_view_to(
        &mut self,
        view: WorkspaceView,
        document: Option<(PathBuf, Option<Task<Result<docs::PreparedDocument>>>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view_with_tree_target(view, document, None, true, window, cx);
    }

    pub(in crate::workspace) fn switch_view_with_tree_target(
        &mut self,
        view: WorkspaceView,
        document: Option<(PathBuf, Option<Task<Result<docs::PreparedDocument>>>)>,
        tree_target: Option<PathBuf>,
        restore_editor_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == view || self.tab_bar.confirming_close {
            return;
        }
        if self.repository_ui.picker_open || self.repository_ui.opening.is_some() {
            return;
        }
        self.cancel_vim_keys(cx);
        self.cancel_editor_preview_history();
        self.vim.forget_tree_origin();
        self.close_locator(false, window, cx);
        self.set_go_to_line_open(false, false, window, cx);
        self.repository_ui.menu_open = false;
        self.lsp.language_rename = Task::ready(());
        self.lsp.language_format = Task::ready(());
        if self.view == WorkspaceView::Editor
            && let Some(path) = self.tabs.active().map(Path::to_owned)
        {
            self.auto_save_on_focus_change(vec![path], window, cx);
        }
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
        self.tree.tree_operation_reveal = None;
        self.tree.tree_selection.clear();
        self.tree.tree_selection_anchor = None;
        if view != WorkspaceView::Docs
            && let Some(doc) = &self.doc
        {
            doc.update(cx, |doc, cx| doc.release_online_images(cx));
        }
        self.finish_tree_edit(window, cx);
        let previous_view = self.view;
        self.terminal_view_changed();
        self.view = view;
        if previous_view == WorkspaceView::Git && view != WorkspaceView::Git {
            self.prune_review_buffers(&HashSet::new(), cx);
        }
        if self.standalone_state.standalone {
            app_menu::sync_app_menus(cx);
        }
        self.git_watch = Task::ready(());
        self.lsp.lsp_panel = None;
        self.tab_bar.open_files_list = false;
        self.docs_state.open_documents_list = false;
        self.rebuild_tree();
        if view == WorkspaceView::Docs {
            self.load_docs_tree(window, cx);
            self.resume_document_tree_reveal(window, cx);
            if let Some((path, prepared)) = document {
                self.open_doc_at(path, None, None, prepared, window, cx);
            } else if self.doc.is_none()
                && self.docs_state.doc_loading.is_none()
                && !self.docs_state.doc_open_failed
            {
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
            if self.doc.is_some() && self.docs_state.doc_loading.is_none() {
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

    pub(in crate::workspace) fn subrepo_for_path(
        &self,
        path: &Path,
    ) -> Option<(&crate::repository::SubRepository, PathBuf)> {
        crate::repository::resolve_subrepo_owner(&self.subrepos, path)
    }

    pub(in crate::workspace) fn is_subrepository_dir(&self, path: &Path) -> bool {
        self.subrepos.iter().any(|sub| sub.rel_path == path)
    }

    pub(in crate::workspace) fn git_target_for_path(
        &self,
        path: &Path,
    ) -> Option<(Option<PathBuf>, crate::git::Backend, String)> {
        if path.is_absolute() || untitled::is_untitled(path) {
            return None;
        }
        let repo = self.repository.as_ref()?;
        if let Some((sub, inner)) = self.subrepo_for_path(path) {
            let backend = repo.git_backend_for(Some(&sub.rel_path)).ok()?;
            let git_rel = if repo.ssh.is_some() || cfg!(windows) {
                crate::remote::RepoPath::from_local(&inner)
                    .ok()?
                    .as_str()
                    .to_owned()
            } else {
                inner.to_str()?.to_owned()
            };
            return Some((Some(sub.rel_path.clone()), backend, git_rel));
        }
        let git_rel = if repo.ssh.is_some() || cfg!(windows) {
            crate::remote::RepoPath::from_local(path)
                .ok()?
                .as_str()
                .to_owned()
        } else {
            path.to_str()?.to_owned()
        };
        Some((None, repo.git_backend(), git_rel))
    }

    pub(in crate::workspace) fn refresh_subrepositories(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            self.subrepos = Arc::default();
            self.subrepos_task = Task::ready(());
            return;
        };
        let scan_repo = repo.clone();
        self.subrepos_task = cx.spawn_in(window, async move |this, cx| {
            let scanned = cx
                .background_spawn(async move { scan_repo.scan_subrepositories() })
                .await;
            let Ok(subrepos) = scanned else {
                return;
            };
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                let changed = *this.subrepos != subrepos;
                let subrepos = Arc::new(subrepos);
                this.subrepos = subrepos.clone();
                if let Some(panel) = this.git.clone() {
                    panel.update(cx, |panel, cx| {
                        panel.set_subrepositories(subrepos.clone(), window, cx);
                    });
                }
                if changed || !subrepos.is_empty() {
                    this.refresh_tree_status_only(window, cx);
                }
                if changed
                    && this.view == WorkspaceView::Editor
                    && this
                        .tabs
                        .active()
                        .is_some_and(|active| this.subrepo_for_path(active).is_some())
                {
                    this.watch_editor_git(window, cx);
                }
                cx.notify();
            });
        });
    }

    pub(in crate::workspace) fn open_subrepo_in_git_view(
        &mut self,
        subrepo: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_view(WorkspaceView::Git, window, cx);
        if self.view == WorkspaceView::Git
            && let Some(panel) = self.git.clone()
        {
            panel.update(cx, |panel, cx| {
                panel.select_subrepo(Some(subrepo), window, cx);
            });
        }
    }

    pub(in crate::workspace) fn open_git_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                if !self.subrepos.is_empty() {
                    panel.set_subrepositories(self.subrepos.clone(), window, cx);
                }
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

    pub(in crate::workspace) fn topbar(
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

    pub(in crate::workspace) fn topbar_navigation(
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

    pub(in crate::workspace) fn topbar_actions(&self, cx: &Context<Self>, colors: Palette) -> Div {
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

    pub(in crate::workspace) fn file_find_history(
        &self,
    ) -> Rc<dyn gpui_component::input::SearchHistory<gpui_component::input::FindHistoryEntry>> {
        self.store.search_history(
            self.repository.as_ref().map(|repo| repo.storage_key()),
            "file_find",
        )
    }

    pub(in crate::workspace) fn doc_find_history(
        &self,
    ) -> Rc<dyn gpui_component::input::SearchHistory<gpui_component::input::FindHistoryEntry>> {
        self.store.search_history(
            self.repository.as_ref().map(|repo| repo.storage_key()),
            "doc_find",
        )
    }

    pub(in crate::workspace) fn agent_find_history(
        &self,
    ) -> Rc<dyn gpui_component::input::SearchHistory<gpui_component::input::FindHistoryEntry>> {
        self.store.search_history(
            self.repository.as_ref().map(|repo| repo.storage_key()),
            "agent_find",
        )
    }

    pub(in crate::workspace) fn find(&self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(in crate::workspace) fn navigate_find_match(
        &self,
        previous: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(in crate::workspace) fn editor_font_family(&self, cx: &App) -> SharedString {
        self.editor_font
            .clone()
            .unwrap_or_else(|| cx.theme().mono_font_family.clone())
    }

    pub(in crate::workspace) fn source_font(&self, cx: &App) -> Font {
        let mut font = gpui::font(self.editor_font_family(cx));
        font.features = code_font_features(self.config.current().editor.ligatures);
        font
    }

    pub(in crate::workspace) fn content(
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
        let mut main = v_flex()
            .relative()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .h_full();
        if let Some(conflict_path) = self.active_special_conflict().map(Path::to_owned) {
            main = main
                .when(!self.standalone_state.standalone, |main| {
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
                .when(!self.standalone_state.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.image_tab_content(path, image, cx, colors));
        } else if let Some((path, details)) = self.active_file_information() {
            main = main
                .when(!self.standalone_state.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.file_information_content(path, details, cx, colors))
                .children(if maximized { None } else { terminal.take() });
        } else if let Some((_, large)) = self.active_large_file() {
            main = main
                .when(!self.standalone_state.standalone, |main| {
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
                                let can_agent =
                                    !self.standalone_state.standalone && self.repository.is_some();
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
                                    if can_agent {
                                        menu = menu.separator().menu_with_icon_and_disabled(
                                            t!("agent.send_selection_to_agent"),
                                            IconName::Sparkles,
                                            Box::new(SendSelectionToAgent),
                                            editor.selected_range().is_empty()
                                                || editor.is_composing(),
                                        );
                                        if !untitled::is_untitled(&path) {
                                            menu = menu.menu_with_icon(
                                                t!("agent.add_to_agent"),
                                                IconName::Bot,
                                                Box::new(SendActiveFileToAgent),
                                            );
                                        }
                                    }
                                    if git {
                                        let mut actions = NativeMenu::new()
                                            .menu_with_icon(
                                                t!("git.view_file_history"),
                                                IconName::RotateCcwClock,
                                                Box::new(ViewFileGitHistory),
                                            )
                                            .menu_with_icon_disabled(
                                                t!("git.view_selection_history"),
                                                IconName::RotateCcwClock,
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
                                            actions = actions.separator().menu_with_icon(
                                                t!("git.editor_clear_commit_markers"),
                                                IconName::Eraser,
                                                Box::new(ClearCommitMarkers),
                                            );
                                        }
                                        menu = menu.separator().submenu_with_icon(
                                            "Git",
                                            IconName::GitBranch,
                                            actions,
                                        );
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
                .when(!self.standalone_state.standalone, |main| {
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
                    let body = if self.agent_panel_open() {
                        body
                    } else {
                        self.with_lean_infoview(path, body, window, cx, colors)
                    };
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
                .when(!self.standalone_state.standalone, |main| {
                    main.child(self.tab_bar(cx, colors, corner))
                })
                .child(self.editor_tab_body(path, source, cx, colors));
        } else {
            main = main
                .when(
                    !self.standalone_state.standalone && !self.tabs.paths().is_empty(),
                    |main| main.child(self.tab_bar(cx, colors, corner)),
                )
                .when(
                    !self.standalone_state.standalone && self.tabs.paths().is_empty(),
                    |main| {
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
                    },
                )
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
                    .w_full()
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

    pub(in crate::workspace) fn project_gradient(
        &self,
        mode: ThemeMode,
        colors: Palette,
    ) -> Option<ProjectGradient> {
        self.repository
            .as_deref()
            .filter(|_| {
                !self.standalone_state.standalone
                    && self.config.current().appearance.gradient_title_bar
            })
            .map(|repo| ProjectGradient::for_repository(repo, mode, colors))
    }

    pub(in crate::workspace) fn tree_pane_gradient(
        &self,
        mode: ThemeMode,
        colors: Palette,
    ) -> Option<PaneGradient> {
        let repo = self.repository.as_deref().filter(|_| {
            !self.standalone_state.standalone && self.config.current().appearance.gradient_title_bar
        })?;
        let mut cached = self.tree_pane_gradient.borrow_mut();
        let matches = cached
            .as_ref()
            .is_some_and(|(dir, cached_mode, _)| *cached_mode == mode && *dir == repo.common_dir);
        if !matches {
            let gradient = ProjectGradient::for_repository(repo, mode, colors);
            *cached = Some((
                repo.common_dir.clone(),
                mode,
                PaneGradient::new(gradient, colors.bg),
            ));
        }
        cached.as_ref().map(|(_, _, gradient)| gradient.clone())
    }

    pub(in crate::workspace) fn workspace_body(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let docs = self.view == WorkspaceView::Docs;
        let viewport_width = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(viewport_width);
        let tree_gradient =
            tree_width.and_then(|_| self.tree_pane_gradient(cx.theme().mode, colors));
        let corner = if tree_gradient.is_some() {
            project_gradient::EDITOR_CORNER
        } else {
            px(0.)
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
                    tree_width.zip(tree_gradient),
                    |row, (tree_width, gradient)| {
                        row.child(gradient.background(tree_width, corner))
                    },
                )
                .when_some(tree_width, |row, tree_width| {
                    row.child(
                        self.cached_views
                            .sidebar
                            .clone()
                            .cached(div().w(tree_width).h_full().flex_shrink_0().style().clone()),
                    )
                })
                .child({
                    let center = self
                        .cached_views
                        .editor_pane
                        .clone()
                        .cached(div().flex_1().min_w_0().min_h_0().h_full().style().clone());
                    let show_inspector =
                        self.agent_panel_open() && (docs || !self.terminal_maximized());
                    if show_inspector {
                        let id = if docs {
                            "workspace-docs-with-inspector"
                        } else {
                            "workspace-editor-with-inspector"
                        };
                        h_flex()
                            .id(id)
                            .when(docs, |el| {
                                el.debug_selector(|| "workspace-docs-with-inspector".into())
                            })
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .h_full()
                            .child(center)
                            .child(self.render_right_inspector_rail(window, cx, colors))
                            .into_any_element()
                    } else {
                        center.into_any_element()
                    }
                }),
        )
    }

    /// The menu at the right edge of the tab bar.
    ///
    /// Save and Find act on the open file, so they only appear while one is
    /// open: the same trigger labels the empty editor state, where both entries
    /// would do nothing. Entries keep their icon so the menu still reads like
    /// the row of buttons it replaced.
    pub(in crate::workspace) fn workspace_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let active = self.active_file();
        let editor = active.map(|file| file.editor.read(cx).focus_handle(cx));
        let can_format = active.is_some_and(|file| self.can_format_file(file, cx));
        let lang_wrap_info = active.map(|file| {
            let lang_id = self.file_language_id(file);
            let display = self.effective_language_display(file);
            let enabled = self.config.current().editor.effective_soft_wrap(lang_id);
            (display, enabled)
        });
        let editor_cfg = &self.config.current().editor;
        let inlay_hints = editor_cfg.inlay_hints;
        let line_numbers = editor_cfg.line_numbers;
        let render_whitespace =
            editor_cfg.render_whitespace != crate::config::RenderWhitespace::None;
        let standalone = self.standalone_state.standalone;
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
                    move |mut menu, _, _| {
                        let view = view.clone();
                        menu = menu.check_side(gpui_component::Side::Right);
                        if let Some(editor) = &editor {
                            menu = menu.action_context(editor.clone());
                            let save = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("common.save"))
                                    .icon(IconName::Save)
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
                                    .icon(IconName::Search)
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
                            let format = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("menu.format_document"))
                                    .icon(IconName::WandSparkles)
                                    .disabled(!can_format)
                                    .action(Box::new(FormatDocument))
                                    .on_click(move |_, window, _| {
                                        let format = format.clone();
                                        window.on_next_frame(move |window, cx| {
                                            _ = format.update(cx, |this, cx| {
                                                this.format_document(&FormatDocument, window, cx);
                                            });
                                        });
                                    }),
                            );
                            menu = menu.separator();
                            let inlay_view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("menu.inlay_hints"))
                                    .icon(Icon::default().data(app_menu::INLAY_HINTS_ICON_SVG))
                                    .checked(inlay_hints)
                                    .action(Box::new(ToggleInlayHints))
                                    .on_click(move |_, window, cx| {
                                        _ = inlay_view.update(cx, |this, cx| {
                                            this.toggle_inlay_hints(&ToggleInlayHints, window, cx);
                                        });
                                    }),
                            );
                            let line_num_view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("menu.line_numbers"))
                                    .icon(IconName::ListOrdered)
                                    .checked(line_numbers)
                                    .action(Box::new(ToggleLineNumbers))
                                    .on_click(move |_, window, cx| {
                                        _ = line_num_view.update(cx, |this, cx| {
                                            this.toggle_line_numbers(
                                                &ToggleLineNumbers,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            let whitespace_view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("menu.render_whitespace"))
                                    .icon(IconName::Pilcrow)
                                    .checked(render_whitespace)
                                    .action(Box::new(ToggleRenderWhitespace))
                                    .on_click(move |_, window, cx| {
                                        _ = whitespace_view.update(cx, |this, cx| {
                                            this.toggle_render_whitespace(
                                                &ToggleRenderWhitespace,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            if let Some((lang_display, lang_wrap)) = &lang_wrap_info {
                                let lang_view = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(t!(
                                        "workspace.wrap_for_language",
                                        language = lang_display.as_ref()
                                    ))
                                    .icon(IconName::TextWrap)
                                    .checked(*lang_wrap)
                                    .action(Box::new(ToggleLanguageWrap))
                                    .on_click(
                                        move |_, window, cx| {
                                            _ = lang_view.update(cx, |this, cx| {
                                                this.toggle_language_wrap(
                                                    &ToggleLanguageWrap,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            if !standalone {
                                menu = menu.separator();
                            }
                        }
                        if standalone {
                            return menu;
                        }
                        let terminal_view = view.clone();
                        menu.item(
                            PopupMenuItem::new(t!("workspace.toggle_terminal"))
                                .icon(IconName::Terminal)
                                .action(Box::new(ToggleTerminal))
                                .on_click(move |_, window, _| {
                                    // Let the menu restore its own focus before the terminal takes it.
                                    let view = terminal_view.clone();
                                    window.on_next_frame(move |window, cx| {
                                        _ = view.update(cx, |this, cx| {
                                            this.toggle_terminal_menu(window, cx)
                                        });
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(t!("shortcut.command.workspace.toggle_agent"))
                                .icon(IconName::Bot)
                                .action(Box::new(ToggleAgentPanel))
                                .on_click(move |_, window, _| {
                                    let view = view.clone();
                                    window.on_next_frame(move |window, cx| {
                                        _ = view.update(cx, |this, cx| {
                                            this.toggle_agent_panel(window, cx)
                                        });
                                    });
                                }),
                        )
                    },
                ),
            )
    }

    pub(in crate::workspace) fn toggle_inlay_hints(
        &mut self,
        _: &ToggleInlayHints,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_config_setting(
            |draft| draft.editor.inlay_hints = !draft.editor.inlay_hints,
            window,
            cx,
        );
    }

    pub(in crate::workspace) fn toggle_line_numbers(
        &mut self,
        _: &ToggleLineNumbers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_config_setting(
            |draft| draft.editor.line_numbers = !draft.editor.line_numbers,
            window,
            cx,
        );
    }

    pub(in crate::workspace) fn toggle_render_whitespace(
        &mut self,
        _: &ToggleRenderWhitespace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.config.current().editor.render_whitespace;
        let next = if current == crate::config::RenderWhitespace::None {
            match self.last_render_whitespace {
                crate::config::RenderWhitespace::None => crate::config::RenderWhitespace::All,
                mode => mode,
            }
        } else {
            self.last_render_whitespace = current;
            crate::config::RenderWhitespace::None
        };
        self.update_config_setting(|draft| draft.editor.render_whitespace = next, window, cx);
    }

    pub(in crate::workspace) fn toggle_language_wrap(
        &mut self,
        _: &ToggleLanguageWrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.active_file() else {
            return;
        };
        let path = file.path.clone();
        let lang_id = self.file_language_id(file).to_owned();
        let next = !self.config.current().editor.effective_soft_wrap(&lang_id);
        if self.update_config_setting(
            |draft| draft.editor.set_language_soft_wrap(&lang_id, next),
            window,
            cx,
        ) && self.session.file_wraps.contains_key(&path)
        {
            self.set_file_wrap(&path, None, window, cx);
        }
    }

    pub(in crate::workspace) fn docs_content(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        corner: Pixels,
    ) -> Stateful<Div> {
        v_flex()
            .id("docs")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .h_full()
            .when(corner > px(0.), |pane| {
                pane.bg(colors.bg)
                    .rounded_tl(corner)
                    .rounded_br(window_corner_radii(window, cx).bottom_right)
            })
            .when(!self.standalone_state.standalone, |pane| {
                pane.child(self.document_toolbar(window, cx, colors))
            })
            .when_some(self.doc.clone(), |el, reader| {
                el.child(reader.cached(div().w_full().flex_1().min_w_0().min_h_0().style().clone()))
            })
            .when(
                !self.standalone_state.standalone
                    && self.doc.is_none()
                    && self.docs_state.doc_loading.is_none()
                    && !self.docs_state.docs_tree_loading,
                |el| {
                    el.child(
                        h_flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .text_color(colors.muted)
                            .child(if self.docs_state.docs_tree.initial.is_some() {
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
            self.lean_infoview.split_drag = None;
            self.agent_panel.width_drag = None;
            self.agent_panel.lean_split_drag = None;
        }
        self.flush_pending_agent_flash(cx);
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
        let scan = self.docs_state.docs_scan_pending && self.view == WorkspaceView::Docs;
        let watch = self.repository_watch_pending
            && (self.view != WorkspaceView::Docs
                || (self.docs_state.docs_tree_seeded
                    && (self.docs_state.doc_loading.is_none()
                        || self.docs_state.docs_tree_complete)));
        // Let the initial content paint before starting the remaining repository work.
        if scan || watch {
            self.docs_state.docs_scan_pending &= !scan;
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
        let picker_opacity = self.repository_ui.picker_opacity(window, cx);
        let locator_overlay = self.locator_overlay(window, cx);
        let session_manager_overlay = self.agent_session_manager_overlay(window, cx);
        let vim_overlay = self.vim_overlay(window, cx);
        let vim_ex_overlay = self.vim_ex_completion_overlay(window, cx);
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
                if !this.standalone_state.standalone && !this.terminal_focused(window, cx) {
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
            .on_action(cx.listener(Self::toggle_inlay_hints))
            .on_action(cx.listener(Self::toggle_line_numbers))
            .on_action(cx.listener(Self::toggle_render_whitespace))
            .on_action(cx.listener(Self::toggle_terminal_shortcut))
            .on_action(cx.listener(Self::toggle_terminal_maximized_shortcut))
            .on_action(cx.listener(Self::toggle_agent_panel_action))
            .on_action(cx.listener(Self::new_agent_session_action))
            .on_action(cx.listener(Self::manage_agent_sessions_action))
            .on_action(cx.listener(Self::focus_agent_composer_action))
            .on_action(cx.listener(Self::send_selection_to_agent_action))
            .on_action(cx.listener(Self::send_active_file_to_agent_action))
            .on_action(cx.listener(Self::send_lean_goal_to_agent_action))
            .on_action(cx.listener(Self::switch_view_shortcut))
            .on_action(cx.listener(Self::source_back))
            .on_action(cx.listener(Self::source_forward))
            .capture_key_down({
                let workspace = cx.weak_entity();
                move |event, window, cx| vim::handle_vim_key_down(&workspace, event, window, cx)
            })
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                    this.vim_escape(window, cx);
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if !this.vim.ex_completion_contains(event.position) {
                    this.cancel_vim_keys(cx);
                }
            }))
            .capture_any_mouse_down(cx.listener(Self::source_mouse_down))
            .capture_any_mouse_up(cx.listener(|this, event, window, cx| {
                this.finish_editor_preview_resize(event, window, cx);
                this.finish_lean_infoview_resize(event, window, cx);
                this.finish_agent_resize(event, window, cx);
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.finish_editor_preview_resize(event, window, cx);
                    this.finish_lean_infoview_resize(event, window, cx);
                    this.finish_agent_resize(event, window, cx);
                }),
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
                .on_action(cx.listener(Self::open_go_to_line))
                .on_action(cx.listener(Self::toggle_language_wrap))
                .on_action(cx.listener(Self::toggle_lean_infoview_action))
                .on_action(cx.listener(Self::pin_lean_goal_action))
                .on_action(cx.listener(Self::restart_lean_file_action))
                .on_action(cx.listener(Self::close_active_tab))
                .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                    this.cycle_tabs(true, window, cx);
                }))
                .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                    this.cycle_tabs(false, window, cx);
                }))
            })
            .child(
                self.cached_views.topbar.clone().cached(
                    div()
                        .w_full()
                        .h(TOPBAR_HEIGHT)
                        .flex_shrink_0()
                        .style()
                        .clone(),
                ),
            )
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
            .child(
                if self.repository.is_none() && !self.standalone_state.standalone {
                    self.file_drop_area(self.repository_start(window, cx, colors), cx, colors)
                        .into_any_element()
                } else if self.view == WorkspaceView::Git {
                    let git_area = self.file_drop_area(
                        div()
                            .id("git-content")
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .h_full()
                            .children(self.git.clone()),
                        cx,
                        colors,
                    );
                    if self.agent_panel_open() {
                        h_flex()
                            .id("workspace-git-with-inspector")
                            .debug_selector(|| "workspace-git-with-inspector".into())
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(git_area)
                            .child(self.render_right_inspector_rail(window, cx, colors))
                            .into_any_element()
                    } else {
                        git_area.w_full().into_any_element()
                    }
                } else {
                    self.workspace_body(window, cx, colors).into_any_element()
                },
            )
            .when(self.view == WorkspaceView::Editor, |view| {
                view.child(
                    self.cached_views.status_bar.clone().cached(
                        div()
                            .w_full()
                            .h(px(vim::STATUS_HEIGHT))
                            .flex_shrink_0()
                            .style()
                            .clone(),
                    ),
                )
            })
            .when_some(locator_overlay, |view, overlay| view.child(overlay))
            .when_some(session_manager_overlay, |view, overlay| view.child(overlay))
            .when_some(vim_overlay, |view, overlay| view.child(overlay))
            .when_some(vim_ex_overlay, |view, overlay| view.child(overlay))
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

#[cfg(test)]
mod tests;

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
