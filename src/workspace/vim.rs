mod ex;
mod ex_cmdline;
mod go;
pub(super) mod source;

use std::{cell::OnceCell, path::PathBuf, rc::Rc, time::Duration};

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, ThemeStyled as _, WindowExt as _, h_flex,
    input::{self, EditorMode, InputModeKind as _, RopeExt as _},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use super::{
    CopyPathAndLine, OpenFile, Palette, Workspace, WorkspaceView, baseline_aligned,
    file_tree::NavigateTree, hover_info::Card,
};

pub(super) use source::Source;

const HINT_DELAY: Duration = Duration::from_millis(300);
pub(super) const STATUS_HEIGHT: f32 = 26.;
const SPACE: &str = "␣";
const STATUS_BUTTON_SIZE: Pixels = px(22.);
const STATUS_ICON_SIZE: Pixels = px(17.5);
const STATUS_ITEM_GAP: Pixels = px(4.);
const PANE_RESIZE_STEP: Pixels = px(10.);
const MODE_HEIGHT: Pixels = px(18.);
const PENDING_SAMPLE: &str = "…0000000␣";

#[derive(Default)]
pub(super) struct WorkspaceState {
    hint: Option<KeyHint>,
    return_from_tree: Option<FocusHandle>,
    reader_prefix: bool,
    tree_g_prefix: bool,
    tree_info: Option<TreeInfo>,
    ex_cmdline: Option<ex_cmdline::ExCmdline>,
    ex_history: Vec<String>,
    wide_status: bool,
    search: Option<source::Find>,
    pub(super) close_preference: Option<(PathBuf, PathBuf)>,
}

impl WorkspaceState {
    pub(super) fn forget_tree_origin(&mut self) {
        self.return_from_tree = None;
    }

    pub(super) fn dismiss_tree_info(&mut self) -> bool {
        self.tree_info.take().is_some()
    }

    pub(super) fn tree_info_card(
        &self,
        path: &std::path::Path,
    ) -> Option<Rc<OnceCell<Entity<Card>>>> {
        self.tree_info
            .as_ref()
            .filter(|info| info.path == path)
            .map(|info| info.card.clone())
    }

    pub(super) fn ex_completion_contains(&self, position: Point<Pixels>) -> bool {
        self.ex_cmdline
            .as_ref()
            .is_some_and(|cmd| cmd.completion_contains(position))
    }

    pub(super) fn ex_cmdline_scroll(&self) -> Option<&ScrollHandle> {
        self.ex_cmdline.as_ref().map(|cmd| &cmd.text_scroll)
    }
}

struct TreeInfo {
    path: PathBuf,
    card: Rc<OnceCell<Entity<Card>>>,
    _focus_out: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HintKind {
    Leader,
    Go(GoScope),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GoScope {
    Source,
    Reader,
    Preview,
    Diff,
    ChangedFiles,
    AgentTranscript,
}

struct KeyHint {
    kind: HintKind,
    focus: FocusHandle,
    prefix: String,
    visible: bool,
    _focus_out: Subscription,
    timer: Task<()>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Command {
    Files,
    Text,
    Symbols,
    Projects,
    NewFile,
    TreeNewFile,
    TreeNewDirectory,
    SaveFile,
    SaveFileAs,
    SaveAll,
    OpenLocalFile,
    View(WorkspaceView),
    Tree,
    Git,
    Status,
    Diff,
    Log,
    GitFileHistory,
    GitPreviewHunk,
    Terminal,
    AlternateTab,
    Close,
    CloseOtherTabs,
    CloseAllTabs,
    CloseSavedTabs,
    CloseRightTabs,
    Comment,
    CodeActions,
    Diagnostics,
    Rename,
    Format,
    SelectLanguage,
    CopyPathAndLine,
    CopyCodeScreenshot,
    LeanToggleInfoView,
    LeanPinGoal,
    LeanRestartFile,
    ToggleSidebar,
    CyclePreviewMode,
    ToggleWrap,
    ToggleInlayHints,
    ToggleLineNumbers,
    ToggleRenderWhitespace,
    CycleTheme,
    ToggleTerminalMaximized,
    ToggleSettings,
    AgentToggle,
    AgentFocus,
    AgentNewSession,
    AgentSendSelection,
    AgentSendLeanGoal,
    AgentSessions,
    AgentToggleExpand,
    Go(GoCommand),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GoCommand {
    Top,
    Definition,
    References,
    Comment,
    Join,
    Tab(bool),
    File,
    Docs,
}

struct Binding {
    keys: &'static str,
    command: Command,
    label: &'static str,
}

const LEADER_BINDINGS: &[Binding] = &[
    Binding {
        keys: "1",
        command: Command::View(WorkspaceView::Docs),
        label: "common.docs",
    },
    Binding {
        keys: "2",
        command: Command::View(WorkspaceView::Editor),
        label: "common.workspace",
    },
    Binding {
        keys: "3",
        command: Command::View(WorkspaceView::Git),
        label: "vim.git",
    },
    Binding {
        keys: " ",
        command: Command::Files,
        label: "vim.files",
    },
    Binding {
        keys: "ff",
        command: Command::Files,
        label: "vim.files",
    },
    Binding {
        keys: "ft",
        command: Command::Terminal,
        label: "vim.terminal",
    },
    Binding {
        keys: "fn",
        command: Command::NewFile,
        label: "vim.new_untitled_file",
    },
    Binding {
        keys: "fa",
        command: Command::TreeNewFile,
        label: "vim.tree_new_file",
    },
    Binding {
        keys: "fd",
        command: Command::TreeNewDirectory,
        label: "vim.tree_new_directory",
    },
    Binding {
        keys: "fs",
        command: Command::SaveFile,
        label: "shortcut.command.file.save",
    },
    Binding {
        keys: "fS",
        command: Command::SaveFileAs,
        label: "shortcut.command.file.save_as",
    },
    Binding {
        keys: "fW",
        command: Command::SaveAll,
        label: "vim.save_all",
    },
    Binding {
        keys: "fo",
        command: Command::OpenLocalFile,
        label: "shortcut.command.file.open",
    },
    Binding {
        keys: "sg",
        command: Command::Text,
        label: "vim.text",
    },
    Binding {
        keys: "ss",
        command: Command::Symbols,
        label: "locator.symbols",
    },
    Binding {
        keys: "p",
        command: Command::Projects,
        label: "repository.switch",
    },
    Binding {
        keys: "e",
        command: Command::Tree,
        label: "vim.tree",
    },
    Binding {
        keys: "gg",
        command: Command::Git,
        label: "vim.git",
    },
    Binding {
        keys: "gs",
        command: Command::Status,
        label: "vim.status",
    },
    Binding {
        keys: "gd",
        command: Command::Diff,
        label: "vim.diff",
    },
    Binding {
        keys: "gl",
        command: Command::Log,
        label: "git.history",
    },
    Binding {
        keys: "gf",
        command: Command::GitFileHistory,
        label: "vim.git_file_history",
    },
    Binding {
        keys: "gp",
        command: Command::GitPreviewHunk,
        label: "vim.git_preview_hunk",
    },
    Binding {
        keys: "bb",
        command: Command::AlternateTab,
        label: "vim.alternate_tab",
    },
    Binding {
        keys: "bd",
        command: Command::Close,
        label: "vim.close_tab",
    },
    Binding {
        keys: "bo",
        command: Command::CloseOtherTabs,
        label: "tabs.close_others",
    },
    Binding {
        keys: "ba",
        command: Command::CloseAllTabs,
        label: "vim.close_all_tabs",
    },
    Binding {
        keys: "bs",
        command: Command::CloseSavedTabs,
        label: "tabs.close_saved",
    },
    Binding {
        keys: "br",
        command: Command::CloseRightTabs,
        label: "tabs.close_right",
    },
    Binding {
        keys: "/",
        command: Command::Comment,
        label: "vim.comment",
    },
    Binding {
        keys: "ca",
        command: Command::CodeActions,
        label: "vim.code_actions",
    },
    Binding {
        keys: "cd",
        command: Command::Diagnostics,
        label: "diagnostics.title",
    },
    Binding {
        keys: "cr",
        command: Command::Rename,
        label: "vim.rename",
    },
    Binding {
        keys: "cf",
        command: Command::Format,
        label: "vim.format",
    },
    Binding {
        keys: "cl",
        command: Command::SelectLanguage,
        label: "shortcut.command.editor.language",
    },
    Binding {
        keys: "cy",
        command: Command::CopyPathAndLine,
        label: "editor.copy_path_and_line",
    },
    Binding {
        keys: "cs",
        command: Command::CopyCodeScreenshot,
        label: "editor.copy_code_screenshot",
    },
    Binding {
        keys: "li",
        command: Command::LeanToggleInfoView,
        label: "shortcut.command.lean.toggle_infoview",
    },
    Binding {
        keys: "lp",
        command: Command::LeanPinGoal,
        label: "shortcut.command.lean.pin_goal",
    },
    Binding {
        keys: "lr",
        command: Command::LeanRestartFile,
        label: "shortcut.command.lean.restart_file",
    },
    Binding {
        keys: "ue",
        command: Command::ToggleSidebar,
        label: "vim.toggle_sidebar",
    },
    Binding {
        keys: "up",
        command: Command::CyclePreviewMode,
        label: "vim.cycle_preview_mode",
    },
    Binding {
        keys: "uw",
        command: Command::ToggleWrap,
        label: "shortcut.command.editor.toggle_wrap",
    },
    Binding {
        keys: "uh",
        command: Command::ToggleInlayHints,
        label: "shortcut.command.editor.toggle_inlay_hints",
    },
    Binding {
        keys: "un",
        command: Command::ToggleLineNumbers,
        label: "shortcut.command.editor.toggle_line_numbers",
    },
    Binding {
        keys: "uW",
        command: Command::ToggleRenderWhitespace,
        label: "shortcut.command.editor.toggle_whitespace",
    },
    Binding {
        keys: "ut",
        command: Command::CycleTheme,
        label: "menu.toggle_theme",
    },
    Binding {
        keys: "uT",
        command: Command::ToggleTerminalMaximized,
        label: "shortcut.command.terminal.maximize",
    },
    Binding {
        keys: "u,",
        command: Command::ToggleSettings,
        label: "shortcut.command.app.settings",
    },
    Binding {
        keys: "aa",
        command: Command::AgentToggle,
        label: "shortcut.command.workspace.toggle_agent",
    },
    Binding {
        keys: "af",
        command: Command::AgentFocus,
        label: "shortcut.command.workspace.focus_agent_composer",
    },
    Binding {
        keys: "an",
        command: Command::AgentNewSession,
        label: "shortcut.command.workspace.new_agent_session",
    },
    Binding {
        keys: "as",
        command: Command::AgentSendSelection,
        label: "shortcut.command.workspace.send_selection_to_agent",
    },
    Binding {
        keys: "ac",
        command: Command::AgentSessions,
        label: "vim.agent_sessions",
    },
    Binding {
        keys: "al",
        command: Command::AgentSendLeanGoal,
        label: "shortcut.command.workspace.send_lean_goal_to_agent",
    },
    Binding {
        keys: "ax",
        command: Command::AgentToggleExpand,
        label: "vim.agent_toggle_expand",
    },
];

const GO_BINDINGS: &[Binding] = &[
    Binding {
        keys: "g",
        command: Command::Go(GoCommand::Top),
        label: "vim.go_top",
    },
    Binding {
        keys: "d",
        command: Command::Go(GoCommand::Definition),
        label: "vim.go_to_definition",
    },
    Binding {
        keys: "r",
        command: Command::Go(GoCommand::References),
        label: "lsp.find_references",
    },
    Binding {
        keys: "cc",
        command: Command::Go(GoCommand::Comment),
        label: "vim.comment",
    },
    Binding {
        keys: "J",
        command: Command::Go(GoCommand::Join),
        label: "vim.join_without_spaces",
    },
    Binding {
        keys: "t",
        command: Command::Go(GoCommand::Tab(true)),
        label: "vim.next_tab",
    },
    Binding {
        keys: "T",
        command: Command::Go(GoCommand::Tab(false)),
        label: "vim.previous_tab",
    },
    Binding {
        keys: "f",
        command: Command::Go(GoCommand::File),
        label: "git.open_in_editor",
    },
    Binding {
        keys: "D",
        command: Command::Go(GoCommand::Docs),
        label: "tabs.open_in_docs",
    },
];

impl HintKind {
    fn bindings(self) -> &'static [Binding] {
        match self {
            Self::Leader => LEADER_BINDINGS,
            Self::Go(_) => GO_BINDINGS,
        }
    }

    fn display(self, prefix: &str, space: &str) -> String {
        display_prefix(
            prefix,
            space,
            match self {
                Self::Leader => space,
                Self::Go(_) => "g",
            },
        )
    }

    fn selector(self) -> &'static str {
        match self {
            Self::Leader => "vim-leader",
            Self::Go(_) => "vim-go",
        }
    }
}

fn group_label(key: char) -> &'static str {
    match key {
        'a' => "agent.title",
        'b' => "vim.buffers",
        'c' => "vim.code",
        'f' => "locator.files",
        'g' => "vim.git_group",
        'l' => "vim.lean",
        's' => "vim.search",
        'u' => "vim.ui",
        _ => unreachable!("leader groups are defined by the binding table"),
    }
}

fn visible_suffix(text: &str, capacity: usize) -> String {
    let length = text.chars().count();
    if length <= capacity {
        return text.to_owned();
    }
    std::iter::once('…')
        .chain(text.chars().skip(length - capacity + 1))
        .collect()
}

fn display_prefix(prefix: &str, space: &str, first: &str) -> String {
    let keys = prefix.chars().map(|key| {
        if key == ' ' {
            space.to_owned()
        } else {
            key.to_string()
        }
    });
    std::iter::once(first.to_owned())
        .chain(keys)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn plain_key(key: &Keystroke) -> Option<char> {
    let Modifiers {
        alt,
        control,
        platform,
        function,
        shift,
    } = key.modifiers;
    if alt || control || platform || function {
        return None;
    }
    if key.key == "space" {
        return (!shift).then_some(' ');
    }
    let character = |text: &str| {
        let mut chars = text.chars();
        chars.next().filter(|_| chars.next().is_none())
    };
    key.key_char
        .as_deref()
        .and_then(character)
        .or_else(|| character(&key.key))
        .map(|value| {
            if shift {
                value.to_ascii_uppercase()
            } else {
                value
            }
        })
}

fn consume(window: &mut Window, cx: &mut App) {
    window.prevent_default();
    cx.stop_propagation();
}

pub(super) fn handle_vim_key_down(
    workspace: &WeakEntity<Workspace>,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    if let Ok(Some((panel, plain))) =
        workspace.update(cx, |this, cx| this.vim_key_down(event, window, cx))
        && panel.update(cx, |panel, cx| panel.vim_key(event, plain, window, cx))
    {
        consume(window, cx);
    }
}

pub(super) fn dismiss_insert_overlays(
    editor: &mut input::EditorState,
    window: &mut Window,
    cx: &mut Context<input::EditorState>,
) {
    editor.dismiss_lsp_overlays(cx);
    EditorMode::dismiss_hover(editor, window, cx);
    editor.clear_diagnostic_popover(cx);
    EditorMode::clear_inline_completion(editor, cx);
}

pub(super) fn is_escape_key(key: &Keystroke) -> bool {
    (!key.modifiers.modified() && key.key == "escape") || ctrl_bracket(key)
}

impl Workspace {
    pub(super) fn intercept_vim_keys(window: &Window, cx: &mut Context<Self>) -> Subscription {
        let workspace = cx.weak_entity();
        let owner = window.window_handle().window_id();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == owner
                && !super::ui_scale::is_shortcut(&event.keystroke, cx)
            {
                if let Ok(Some(panel)) = workspace.update(cx, |this, cx| {
                        this.vim_intercept(&event.keystroke, window, cx);
                        (!window.default_prevented()
                            && this.view == WorkspaceView::Git
                            && this.config.current().keyboard.vim_mode
                            && this.vim.hint.is_none()
                            && !(plain_key(&event.keystroke) == Some('g')
                                && this.vim_go_scope(window, cx) == Some(GoScope::Diff))
                            && !this.locator.open
                            && !this.repository_overlay_open()
                            && !this.tab_bar.confirming_close
                            && this.image_ui.image_preview.is_none()
                            && !window.has_active_dialog(cx))
                        .then(|| this.git.clone())
                        .flatten()
                    })
                    // The projection validates edits against the workspace's live buffers.
                    // Release the workspace update before invoking the diff editor.
                    && panel.update(cx, |panel, cx| {
                        panel.vim_diff_key(&event.keystroke, window, cx)
                    })
                {
                    consume(window, cx);
                }
            }
        })
    }

    fn vim_intercept(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.current().keyboard.vim_mode
            || self.locator.open
            || self.repository_overlay_open()
            || self.tab_bar.confirming_close
            || self.image_ui.image_preview.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
        {
            return;
        }
        if self.advance_ex_cmdline(key, window, cx) {
            consume(window, cx);
            return;
        }
        if !key.modifiers.modified() && matches!(key.key.as_str(), "enter" | "escape") {
            let commit = key.key == "enter";
            if self.finish_vim_find(commit, window, cx)
                || self.vim_view_reader().is_some_and(|reader| {
                    reader.update(cx, |reader, cx| reader.finish_vim_find(commit, window, cx))
                })
            {
                consume(window, cx);
                return;
            }
        }
        if self.vim_focus_pane(key, window, cx) || self.vim_resize_pane(key, window, cx) {
            self.cancel_vim_keys(cx);
            consume(window, cx);
            return;
        }
        if self
            .vim
            .hint
            .as_ref()
            .is_some_and(|hint| hint.focus.is_focused(window))
            && plain_key(key).is_none()
            && key.key != "escape"
            && !ctrl_bracket(key)
            && !key.is_modifier_key()
        {
            let keep_for_visual_go = matches!(
                self.vim.hint.as_ref().map(|h| h.kind),
                Some(HintKind::Go(GoScope::Source))
            ) && key.modifiers
                == (Modifiers {
                    control: true,
                    ..Modifiers::none()
                })
                && matches!(key.key.as_str(), "a" | "x")
                && self
                    .vim_source(window, cx)
                    .is_some_and(|file| file.vim.mode().visual());
            if !keep_for_visual_go {
                self.cancel_vim_keys(cx);
                consume(window, cx);
                return;
            }
        }
        if key.modifiers
            == (Modifiers {
                control: true,
                ..Modifiers::none()
            })
            && matches!(key.key.as_str(), "o" | "i")
            && self.vim_eligible(window, cx)
            && self.vim_source(window, cx).is_none_or(|file| {
                let editor = file.editor.read(cx);
                file.vim.mode() == source::Mode::Normal
                    && !editor.completion_menu_state().open
                    && !editor.code_action_menu_state().open
            })
        {
            self.navigate_source(key.key == "i", window, cx);
            consume(window, cx);
            return;
        }
        if key.modifiers
            == (Modifiers {
                control: true,
                ..Modifiers::none()
            })
            && matches!(key.key.as_str(), "d" | "u" | "f" | "b")
            && self.agent_transcript_focused(window, cx)
        {
            let fraction = match key.key.as_str() {
                "d" => 0.5,
                "u" => -0.5,
                "f" => 0.9,
                _ => -0.9,
            };
            self.agent_panel
                .transcript_view
                .update(cx, |view, cx| view.scroll_page(fraction, cx));
            consume(window, cx);
            return;
        }
        let control = key.modifiers.control
            && !key.modifiers.shift
            && !key.modifiers.alt
            && !key.modifiers.platform
            && !key.modifiers.function;
        let special = !key.modifiers.modified()
            && matches!(
                key.key.as_str(),
                "enter"
                    | "backspace"
                    | "delete"
                    | "tab"
                    | "left"
                    | "right"
                    | "up"
                    | "down"
                    | "home"
                    | "end"
                    | "pageup"
                    | "pagedown"
            );
        if let Some(file) = self.vim_source(window, cx) {
            let mode = file.vim.mode();
            let input_mode = matches!(mode, source::Mode::Insert | source::Mode::Replace);
            let editor = file.editor.read(cx);
            let blocked_by_modal = editor.is_composing() || editor.code_action_menu_state().open;
            if input_mode && !blocked_by_modal && is_escape_key(key) {
                self.vim_escape(window, cx);
                return;
            }
            let completion_open = editor.completion_menu_state().open;
            let wants_insert = file.vim.wants_insert_key(key);
            let path = file.path.clone();
            if mode == source::Mode::Insert
                && !blocked_by_modal
                && key.modifiers
                    == (Modifiers {
                        control: true,
                        ..Modifiers::none()
                    })
                && key.key == "e"
            {
                if completion_open {
                    self.files
                        .get_mut(&path)
                        .unwrap()
                        .editor
                        .update(cx, |editor, cx| editor.dismiss_completion_overlay(cx));
                    consume(window, cx);
                    cx.notify();
                    return;
                }
                if self.dismiss_active_signature(cx) {
                    consume(window, cx);
                    return;
                }
            }
            let is_replace = mode == source::Mode::Replace;
            let should_dispatch = wants_insert
                || (mode != source::Mode::Insert
                    && (special
                        || (control
                            && matches!(
                                key.key.as_str(),
                                "v" | "d" | "u" | "b" | "f" | "r" | "a" | "x" | "e" | "y" | "g"
                            ))
                        || (is_replace && plain_key(key).is_some())));
            if should_dispatch {
                let origin = self.source_location(cx);
                let file = self.files.get(&path).unwrap();
                let locked = self.file_editor_locked(file);
                let file = self.files.get_mut(&path).unwrap();
                let editor = file.editor.read(cx);
                if editor.is_composing()
                    || editor.completion_menu_state().open
                    || editor.code_action_menu_state().open
                {
                    return;
                }
                let action = file
                    .vim
                    .key_down(&file.editor, locked, key, file.wrap, window, cx);
                let jumped = file.vim.take_recorded_jump().is_some();
                if let Some(action) = action {
                    self.vim_source_action(action, window, cx);
                    if jumped {
                        self.record_source_jump(origin, cx);
                    }
                    cx.notify();
                    consume(window, cx);
                } else if special && !is_replace && !wants_insert {
                    consume(window, cx);
                }
            }
        }
    }

    pub(super) fn reset_vim(&mut self, cx: &mut Context<Self>) {
        self.vim = WorkspaceState::default();
        if let Some(panel) = &self.git {
            panel.update(cx, |panel, cx| {
                panel.set_diff_vim(self.config.current().keyboard.vim_mode, cx);
            });
        }
        for file in self.files.values_mut() {
            file.vim.reset(&file.editor, cx);
            file.editor.update(cx, |editor, cx| {
                editor.set_modal_editing(self.config.current().keyboard.vim_mode, cx)
            });
        }
        cx.notify();
    }

    pub(super) fn cancel_vim_keys(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.vim.hint.take().is_some();
        changed |= std::mem::take(&mut self.vim.reader_prefix);
        changed |= std::mem::take(&mut self.vim.tree_g_prefix);
        changed |= self.vim.dismiss_tree_info();
        changed |= self.vim.ex_cmdline.take().is_some();
        if let Some(file) = self.tabs.active().and_then(|path| self.files.get_mut(path)) {
            changed |= file.vim.clear_pending();
        }
        if self.view == WorkspaceView::Git
            && let Some(panel) = &self.git
        {
            changed |= panel.update(cx, |panel, _| panel.clear_diff_vim_keys());
        }
        if changed {
            cx.notify();
        }
    }

    fn vim_source(&self, window: &Window, cx: &App) -> Option<&OpenFile> {
        self.active_file().filter(|file| {
            self.view == WorkspaceView::Editor
                && !self.terminal_maximized()
                && self.active_editor_preview_mode() != crate::session::EditorPreviewMode::Full
                && file.editor.read(cx).focus_handle(cx).is_focused(window)
        })
    }

    fn vim_view_reader(&self) -> Option<&Entity<crate::docs::DocReader>> {
        match self.view {
            WorkspaceView::Docs => self.doc.as_ref(),
            WorkspaceView::Editor
                if self.active_editor_preview_mode()
                    != crate::session::EditorPreviewMode::Source =>
            {
                self.active_markdown_preview()
            }
            WorkspaceView::Editor | WorkspaceView::Git => None,
        }
    }

    fn vim_reader(&self, window: &Window, cx: &App) -> Option<Entity<crate::docs::DocReader>> {
        self.vim_view_reader()
            .filter(|reader| reader.read(cx).content_focused(window, cx))
            .cloned()
    }

    fn vim_image_focused(&self, window: &Window) -> bool {
        self.view == WorkspaceView::Editor && self.image_ui.image_viewer_focus.is_focused(window)
    }

    fn vim_non_text_preview_focused(&self, window: &Window) -> bool {
        self.view == WorkspaceView::Editor
            && !self.terminal_maximized()
            && (self.vim_image_focused(window)
                || (self.active_file_information().is_some()
                    && self.file_information_focus.is_focused(window)))
    }

    fn vim_eligible(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || (self.tree.tree_focus.is_focused(window) && self.tree.tree_edit.is_none())
            || self.vim_reader(window, cx).is_some()
            || self.vim_non_text_preview_focused(window)
            || self.agent_transcript_focused(window, cx)
            || self.vim_source(window, cx).is_some_and(|file| {
                file.vim.accepts_leader() && !file.editor.read(cx).is_composing()
            })
            || (self.view == WorkspaceView::Git
                && self
                    .git
                    .as_ref()
                    .is_some_and(|panel| panel.read(cx).vim_focused(window, cx)))
    }

    pub(super) fn vim_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<super::git_panel::GitPanel>, Option<char>)> {
        if window.default_prevented() {
            return None;
        }
        if self.locator.open
            || self.repository_overlay_open()
            || self.tab_bar.confirming_close
            || self.image_ui.image_preview.is_some()
        {
            self.cancel_vim_keys(cx);
            return None;
        }
        let key = &event.keystroke;
        let plain = plain_key(key);
        if !self.config.current().keyboard.vim_mode {
            if self.view == WorkspaceView::Docs
                && let Some(reader) = self.vim_reader(window, cx)
            {
                self.vim_reader_key(reader, key, plain, window, cx);
            }
            return None;
        }
        if window.has_active_dialog(cx) || window.has_active_prompt() {
            self.cancel_vim_keys(cx);
            return None;
        }
        if (key.key == "escape" && !key.modifiers.modified()) || ctrl_bracket(key) {
            self.vim_escape(window, cx);
            return None;
        }
        if self.terminal_focused(window, cx) {
            if ctrl_backslash(key) && !self.terminal_composing(cx) {
                if !event.is_held {
                    self.toggle_terminal_shortcut(&super::ToggleTerminal, window, cx);
                }
                consume(window, cx);
            }
            return None;
        }
        if !self
            .vim
            .hint
            .as_ref()
            .is_none_or(|hint| hint.focus.is_focused(window))
        {
            self.cancel_vim_keys(cx);
        }
        if self.vim.hint.is_some() {
            if !event.is_held {
                self.advance_vim_hint(key, plain, window, cx);
            }
            consume(window, cx);
            return None;
        }
        if plain == Some(':') && self.can_start_ex_cmdline(window, cx) {
            if !event.is_held {
                self.start_ex_cmdline(window, cx);
            }
            consume(window, cx);
            return None;
        }
        if self.vim_eligible(window, cx) {
            if plain == Some(' ') {
                if !event.is_held {
                    self.start_vim_hint(HintKind::Leader, window, cx);
                }
                consume(window, cx);
                return None;
            }
            if ctrl_backslash(key) && self.can_open_terminal() {
                if !event.is_held {
                    self.toggle_terminal_shortcut(&super::ToggleTerminal, window, cx);
                }
                consume(window, cx);
                return None;
            }
        }
        if plain == Some('g')
            && let Some(scope) = self.vim_go_scope(window, cx)
        {
            if !event.is_held {
                self.start_vim_hint(HintKind::Go(scope), window, cx);
            }
            consume(window, cx);
            return None;
        }
        if self.vim_tree_key(key, plain, window, cx) {
            return None;
        }
        if self.agent_transcript_focused(window, cx)
            && self.vim_agent_transcript_key(plain, window, cx)
        {
            consume(window, cx);
            return None;
        }
        if let Some(file) = self.vim_source(window, cx) {
            let origin = self.source_location(cx);
            let path = file.path.clone();
            let locked = self.file_editor_locked(file);
            let file = self.files.get_mut(&path).unwrap();
            let paste_key;
            let key = if key.key == "insert"
                && key.modifiers
                    == (Modifiers {
                        shift: true,
                        ..Modifiers::none()
                    })
                && !file.vim.pending().starts_with(':')
            {
                if file.vim.mode() == source::Mode::Insert {
                    if !locked && !file.editor.read(cx).is_composing() {
                        window.dispatch_action(Box::new(input::Paste), cx);
                    }
                    consume(window, cx);
                    return None;
                }
                file.vim.clear_pending();
                paste_key = Keystroke {
                    key: "p".into(),
                    key_char: None,
                    modifiers: key.modifiers,
                };
                &paste_key
            } else {
                key
            };
            let action = file
                .vim
                .key_down(&file.editor, locked, key, file.wrap, window, cx);
            let jumped = file.vim.take_recorded_jump().is_some();
            if let Some(action) = action {
                self.vim_source_action(action, window, cx);
                if jumped {
                    self.record_source_jump(origin, cx);
                }
                consume(window, cx);
                cx.notify();
            }
            return None;
        }
        let reader = self.vim_reader(window, cx);
        if self.view == WorkspaceView::Editor
            && (reader.is_some() || self.vim_non_text_preview_focused(window))
            && self.vim_preview_key(plain, window, cx)
        {
            consume(window, cx);
            return None;
        }
        if let Some(reader) = reader {
            self.vim_reader_key(reader, key, plain, window, cx);
        } else if self.view == WorkspaceView::Git
            && let Some(panel) = self.git.clone()
        {
            return Some((panel, plain));
        }
        None
    }

    fn vim_agent_transcript_key(
        &mut self,
        key: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match key {
            Some('j') => {
                self.agent_panel
                    .transcript_view
                    .update(cx, |view, cx| view.scroll_lines(3.0, cx));
            }
            Some('k') => {
                self.agent_panel
                    .transcript_view
                    .update(cx, |view, cx| view.scroll_lines(-3.0, cx));
            }
            Some('G') => {
                self.agent_panel
                    .transcript_view
                    .update(cx, |view, cx| view.scroll_to_bottom(cx));
            }
            Some('/' | '?') => {
                self.open_agent_find(window, cx);
            }
            Some('n' | 'N') => {
                self.step_agent_find_match(key == Some('N'), cx);
            }
            Some('i' | 'a') if self.agent_panel.read_only_session.is_none() => {
                self.focus_agent_composer(window, cx);
            }
            _ => return false,
        }
        true
    }

    fn vim_preview_key(
        &mut self,
        key: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tabs.active().is_none() {
            return false;
        }
        match key {
            Some('H' | 'L') => self.cycle_tabs(key == Some('L'), window, cx),
            Some('X') => self.vim_source_action(source::Action::ClosePrevious, window, cx),
            _ => return false,
        }
        true
    }

    fn vim_reader_key(
        &mut self,
        reader: Entity<crate::docs::DocReader>,
        key: &Keystroke,
        plain: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let top = plain == Some('g') && self.vim.reader_prefix;
        self.vim.reader_prefix = plain == Some('g') && !top;
        let modal = self.config.current().keyboard.vim_mode;
        if self.vim.reader_prefix
            || reader.update(cx, |reader, cx| {
                reader.vim_key(key, plain, top, modal, window, cx)
            })
        {
            consume(window, cx);
        }
    }

    pub(super) fn vim_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.current().keyboard.vim_mode
            || self.locator.open
            || self.repository_overlay_open()
        {
            return;
        }
        let (path, input_mode) = if let Some(file) = self.vim_source(window, cx) {
            let editor = file.editor.read(cx);
            let input_mode = matches!(
                file.vim.mode(),
                source::Mode::Insert | source::Mode::Replace
            );
            if editor.is_composing()
                || editor.code_action_menu_state().open
                || (!input_mode
                    && (editor.completion_menu_state().open || editor.has_language_hover()))
            {
                return;
            }
            (Some(file.path.clone()), input_mode)
        } else {
            (None, false)
        };
        if input_mode {
            self.clear_active_signature(cx);
            if let Some(path) = path
                && let Some(file) = self.files.get_mut(&path)
            {
                file.editor.update(cx, |editor, cx| {
                    dismiss_insert_overlays(editor, window, cx);
                });
                if file.vim.escape(&file.editor, window, cx) {
                    consume(window, cx);
                    cx.notify();
                }
            }
        } else if self
            .vim
            .hint
            .as_ref()
            .is_some_and(|hint| hint.focus.is_focused(window))
        {
            self.cancel_vim_keys(cx);
            consume(window, cx);
        } else if path.is_some() && self.dismiss_active_signature(cx) {
            consume(window, cx);
        } else if self.vim.dismiss_tree_info() {
            consume(window, cx);
            cx.notify();
        } else if std::mem::take(&mut self.vim.tree_g_prefix) {
            consume(window, cx);
        } else if let Some(path) = path
            && let Some(file) = self.files.get_mut(&path)
            && file.vim.escape(&file.editor, window, cx)
        {
            consume(window, cx);
            cx.notify();
        }
    }

    fn vim_tree_key(
        &mut self,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tree.tree_focus.is_focused(window) || self.tree.tree_edit.is_some() {
            return false;
        }
        let control = stroke.modifiers
            == (Modifiers {
                control: true,
                ..Default::default()
            });
        if control && matches!(stroke.key.as_str(), "d" | "u") {
            self.vim.tree_g_prefix = false;
            self.navigate_tree(
                if stroke.key == "d" {
                    NavigateTree::HalfPageDown
                } else {
                    NavigateTree::HalfPageUp
                },
                window,
                cx,
            );
            consume(window, cx);
            return true;
        }
        if key == Some('g') {
            if std::mem::take(&mut self.vim.tree_g_prefix) {
                self.navigate_tree(NavigateTree::First, window, cx);
            } else {
                self.vim.tree_g_prefix = true;
            }
            consume(window, cx);
            return true;
        }
        self.vim.tree_g_prefix = false;
        match key {
            Some('G') => self.navigate_tree(NavigateTree::Last, window, cx),
            Some('h') => self.navigate_tree(NavigateTree::Collapse, window, cx),
            Some('j') => self.navigate_tree(NavigateTree::Down, window, cx),
            Some('k') => self.navigate_tree(NavigateTree::Up, window, cx),
            Some('l') => self.navigate_tree(NavigateTree::Right, window, cx),
            Some('-') => self.navigate_tree(NavigateTree::Parent, window, cx),
            Some('i') => self.show_vim_tree_info(window, cx),
            Some('o') => {
                if self.vim.dismiss_tree_info() {
                    cx.notify();
                }
                self.open_tree_file(false, window, cx);
            }
            Some('p') => self.open_tree_file(true, window, cx),
            Some('a') if self.view == WorkspaceView::Editor => {
                self.tree_key_action(super::file_tree::TreeAction::Create(false), window, cx);
            }
            Some('A') if self.view == WorkspaceView::Editor => {
                self.tree_key_action(super::file_tree::TreeAction::Create(true), window, cx);
            }
            _ => return false,
        }
        consume(window, cx);
        true
    }

    fn show_vim_tree_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .vim
            .tree_info
            .as_ref()
            .is_some_and(|info| info.path == self.tree.tree_keyboard_path)
        {
            return;
        }
        let Some(index) = self
            .rows
            .iter()
            .position(|row| !row.entry.directory && row.entry.path == self.tree.tree_keyboard_path)
        else {
            return;
        };
        self.scroll_tree_row_into_view(index);
        let focus_out = cx.on_focus_out(&self.tree.tree_focus, window, |this, _, _, cx| {
            if this.vim.dismiss_tree_info() {
                cx.notify();
            }
        });
        self.vim.tree_info = Some(TreeInfo {
            path: self.tree.tree_keyboard_path.clone(),
            card: Rc::default(),
            _focus_out: focus_out,
        });
        cx.notify();
    }

    fn start_vim_hint(&mut self, kind: HintKind, window: &mut Window, cx: &mut Context<Self>) {
        if !kind
            .bindings()
            .iter()
            .any(|binding| self.vim_hint_command_available(kind, binding.command, window, cx))
        {
            return;
        }
        let Some(focus) = window.focused(cx) else {
            return;
        };
        self.vim.reader_prefix = false;
        self.vim.tree_g_prefix = false;
        let focus_out = cx.on_focus_out(&focus, window, |this, _, _, cx| this.cancel_vim_keys(cx));
        self.vim.hint = Some(KeyHint {
            kind,
            focus,
            prefix: String::new(),
            visible: false,
            _focus_out: focus_out,
            timer: Task::ready(()),
        });
        self.schedule_vim_hint(window, cx);
        cx.notify();
    }

    fn schedule_vim_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hint) = &mut self.vim.hint else {
            return;
        };
        if !hint.visible {
            let timer = cx.background_executor().timer(HINT_DELAY);
            hint.timer = cx.spawn_in(window, async move |this, cx| {
                timer.await;
                _ = this.update_in(cx, |this, window, cx| {
                    if let Some(hint) = &mut this.vim.hint
                        && hint.focus.is_focused(window)
                    {
                        hint.visible = true;
                        cx.notify();
                    }
                });
            });
        }
    }

    fn advance_vim_hint(
        &mut self,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut hint = self.vim.hint.take().unwrap();
        if let Some(key) = key {
            hint.prefix.push(key);
            if let Some(binding) = hint.kind.bindings().iter().find(|binding| {
                binding.keys.starts_with(&hint.prefix)
                    && self.vim_hint_command_available(hint.kind, binding.command, window, cx)
            }) {
                if binding.keys == hint.prefix {
                    match (hint.kind, binding.command) {
                        (HintKind::Go(scope), Command::Go(command)) => {
                            self.run_vim_go(scope, command, stroke, window, cx);
                        }
                        _ => self.run_vim_command(binding.command, window, cx),
                    }
                } else {
                    self.vim.hint = Some(hint);
                    self.schedule_vim_hint(window, cx);
                }
                cx.notify();
                return;
            }
        }
        match hint.kind {
            HintKind::Go(GoScope::Source) => {
                if let Some(file) = self.vim_source(window, cx) {
                    let origin = self.source_location(cx);
                    let path = file.path.clone();
                    let locked = self.file_editor_locked(file);
                    let file = self.files.get_mut(&path).unwrap();
                    let mut strokes: Vec<Keystroke> = std::iter::once('g')
                        .chain(hint.prefix.chars())
                        .filter_map(replay_char_keystroke)
                        .collect();
                    if key.is_none() {
                        strokes.push(stroke.clone());
                    }
                    let mut final_action = None;
                    let mut jumped = false;
                    for replay in &strokes {
                        if let Some(action) =
                            file.vim
                                .key_down(&file.editor, locked, replay, file.wrap, window, cx)
                        {
                            jumped |= file.vim.take_recorded_jump().is_some();
                            if !matches!(action, source::Action::Handled) {
                                final_action = Some(action);
                                break;
                            }
                        }
                    }
                    if let Some(action) = final_action {
                        self.vim_source_action(action, window, cx);
                    }
                    if jumped {
                        self.record_source_jump(origin, cx);
                    }
                }
            }
            HintKind::Go(GoScope::Diff) => {
                if let Some(panel) = self.git.clone() {
                    let focus = window.focused(cx);
                    let mut strokes: Vec<Keystroke> = std::iter::once('g')
                        .chain(hint.prefix.chars())
                        .filter_map(replay_char_keystroke)
                        .collect();
                    if key.is_none() {
                        strokes.push(stroke.clone());
                    }
                    window.defer(cx, move |window, cx| {
                        if window.focused(cx) == focus {
                            panel.update(cx, |panel, cx| {
                                for replay in &strokes {
                                    panel.vim_diff_key(replay, window, cx);
                                }
                            });
                        }
                    });
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn vim_hint_command_available(
        &self,
        kind: HintKind,
        command: Command,
        window: &Window,
        cx: &App,
    ) -> bool {
        match (kind, command) {
            (HintKind::Go(scope), Command::Go(command)) => {
                self.vim_go_scope(window, cx) == Some(scope)
                    && self.vim_go_available(scope, command, window, cx)
            }
            _ => self.vim_command_available(command, window, cx),
        }
    }

    fn vim_command_available(&self, command: Command, window: &Window, cx: &App) -> bool {
        let source = self.vim_source(window, cx);
        let tree_mutable = !self.standalone_state.standalone
            && self.repository.as_ref().is_some_and(|repo| {
                repo.ssh
                    .as_ref()
                    .is_none_or(|ssh| ssh.supports_workspace_files())
            })
            && !self.tree_busy
            && self.tree.tree_edit.is_none();
        match command {
            Command::Symbols => self.locator_symbols_available(cx),
            Command::Projects => self.repository.is_some() && !self.standalone_state.standalone,
            Command::NewFile => self.repository_ui.opening.is_none(),
            Command::TreeNewFile | Command::TreeNewDirectory => tree_mutable,
            Command::SaveFile => {
                (self.view == WorkspaceView::Git
                    && self
                        .git
                        .as_ref()
                        .is_some_and(|panel| panel.read(cx).editing_path(window, cx).is_some()))
                    || (self.view == WorkspaceView::Editor
                        && self.active_file_information().is_none()
                        && self.active_file().is_some_and(|file| {
                            !self.saving.contains(&file.path)
                                && !self.formatting_for_save.contains(&file.path)
                        }))
            }
            Command::SaveFileAs => {
                self.view == WorkspaceView::Editor
                    && self.active_file_information().is_none()
                    && self
                        .active_file()
                        .is_some_and(|file| !self.saving.contains(&file.path))
            }
            Command::SaveAll => self.view == WorkspaceView::Editor && !self.tabs.paths().is_empty(),
            Command::OpenLocalFile => true,
            Command::Terminal => self.can_open_terminal(),
            Command::AlternateTab => {
                self.view == WorkspaceView::Editor && self.tabs.previous().is_some()
            }
            Command::Close => self.view == WorkspaceView::Editor && self.tabs.active().is_some(),
            Command::CloseOtherTabs => {
                self.view == WorkspaceView::Editor
                    && self.tabs.active().is_some()
                    && self.tabs.paths().len() > 1
            }
            Command::CloseAllTabs => {
                self.view == WorkspaceView::Editor && !self.tabs.paths().is_empty()
            }
            Command::CloseSavedTabs => {
                self.view == WorkspaceView::Editor
                    && self
                        .tabs
                        .paths()
                        .iter()
                        .any(|path| !self.tab_is_dirty(path))
            }
            Command::CloseRightTabs => {
                self.view == WorkspaceView::Editor
                    && self
                        .tabs
                        .active()
                        .and_then(|path| self.tabs.index(path))
                        .is_some_and(|index| index + 1 < self.tabs.paths().len())
            }
            Command::Comment => source.is_some_and(|file| !self.file_editor_locked(file)),
            Command::CodeActions => {
                source.is_some_and(|file| file.editor.read(cx).can_open_code_actions())
            }
            Command::Diagnostics => {
                source.is_some_and(|file| self.visible_editor == Some(file.editor.entity_id()))
            }
            Command::Rename => source.is_some_and(|file| {
                file.editor
                    .read(cx)
                    .context_menu_capabilities()
                    .has_rename()
            }),
            Command::Format => source.is_some_and(|file| {
                !self.file_editor_locked(file) && file.language_server.is_some()
            }),
            Command::SelectLanguage => {
                self.view == WorkspaceView::Editor && self.active_file().is_some()
            }
            Command::CopyPathAndLine => self.vim_path_and_line(window, cx).is_some(),
            Command::CopyCodeScreenshot => {
                source.is_some_and(|file| file.editor.read(cx).can_capture_code_selection())
            }
            Command::LeanToggleInfoView => {
                self.view == WorkspaceView::Editor
                    && (self
                        .active_file()
                        .is_some_and(|file| self.is_lean_file(&file.path))
                        || !self.lean_infoview.pins.is_empty())
            }
            Command::LeanPinGoal => {
                self.view == WorkspaceView::Editor
                    && self
                        .active_file()
                        .is_some_and(|file| self.is_lean_file(&file.path))
                    && self
                        .lean_infoview
                        .live
                        .as_ref()
                        .is_some_and(|live| live.snapshot.is_some())
            }
            Command::LeanRestartFile => {
                self.view == WorkspaceView::Editor
                    && self
                        .active_file()
                        .is_some_and(|file| self.is_lean_file(&file.path))
            }
            Command::ToggleSidebar => {
                !self.standalone_state.standalone
                    && self.repository.is_some()
                    && matches!(self.view, WorkspaceView::Docs | WorkspaceView::Editor)
            }
            Command::CyclePreviewMode => {
                self.view == WorkspaceView::Editor
                    && self
                        .tabs
                        .active()
                        .is_some_and(|path| self.preview_kind_for(path).is_some())
            }
            Command::ToggleWrap => {
                (self.view == WorkspaceView::Git && self.git.is_some())
                    || (self.view == WorkspaceView::Editor && self.active_file().is_some())
            }
            Command::ToggleInlayHints
            | Command::ToggleLineNumbers
            | Command::ToggleRenderWhitespace => {
                self.repository.is_some() || self.standalone_state.standalone
            }
            Command::CycleTheme | Command::ToggleSettings => true,
            Command::ToggleTerminalMaximized => {
                self.view == WorkspaceView::Editor && self.terminal_open()
            }
            Command::GitFileHistory => {
                self.view == WorkspaceView::Editor
                    && self
                        .active_file()
                        .is_some_and(|file| self.git_target_for_path(&file.path).is_some())
            }
            Command::GitPreviewHunk => {
                source.is_some_and(|file| self.vim_hunk_action_at_cursor(file, cx).is_some())
            }
            Command::AgentToggle
            | Command::AgentFocus
            | Command::AgentNewSession
            | Command::AgentSessions => {
                !self.standalone_state.standalone && self.repository.is_some()
            }
            Command::AgentSendSelection => {
                !self.standalone_state.standalone
                    && self.repository.is_some()
                    && self.active_editor_has_selection(cx)
            }
            Command::AgentSendLeanGoal => {
                !self.standalone_state.standalone
                    && self.repository.is_some()
                    && self.live_lean_goal_for_agent().is_some()
            }
            Command::AgentToggleExpand => self.agent_panel_open(),
            Command::Diff => {
                self.repository.is_some()
                    && self
                        .git
                        .as_ref()
                        .is_none_or(|panel| panel.read(cx).vim_has_worktree_changes())
            }
            Command::Tree if self.view == WorkspaceView::Git => self
                .git
                .as_ref()
                .is_some_and(|panel| panel.read(cx).vim_has_tree()),
            _ => self.repository.is_some(),
        }
    }

    fn run_vim_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Files => self.open_file_locator(window, cx),
            Command::Text => self.open_text_locator(window, cx),
            Command::Symbols => self.open_symbol_locator(window, cx),
            Command::Projects => self.open_project_locator(window, cx),
            Command::NewFile => self.new_file(&super::NewFile, window, cx),
            Command::TreeNewFile => self.start_vim_tree_create(false, window, cx),
            Command::TreeNewDirectory => self.start_vim_tree_create(true, window, cx),
            Command::SaveFile => self.save(&super::SaveFile, window, cx),
            Command::SaveFileAs => self.save_as(&super::SaveFileAs, window, cx),
            Command::SaveAll => self.vim_save_all(window, cx),
            Command::OpenLocalFile => {
                if self.start_page_available() {
                    self.choose_local_file(window, cx);
                } else if cx.has_global::<super::app_coordinator::AppCoordinator>() {
                    Self::prompt_and_open_local_files(Some(window.window_handle()), false, cx);
                } else {
                    self.choose_local_file(window, cx);
                }
            }
            Command::View(view) => {
                self.switch_view_shortcut(&super::SwitchWorkspaceView(view), window, cx);
            }
            Command::Tree if self.view != WorkspaceView::Git => {
                if self.tree.tree_focus.is_focused(window) {
                    if let Some(focus) = self.vim.return_from_tree.take() {
                        focus.focus(window, cx);
                    } else if self.view == WorkspaceView::Docs {
                        self.focus_document_content(window, cx);
                    } else {
                        self.focus_workspace_content(None, window, cx);
                    }
                } else {
                    self.focus_vim_tree(false, window, cx);
                }
            }
            Command::Terminal => self.toggle_terminal_shortcut(&super::ToggleTerminal, window, cx),
            Command::Git | Command::Tree | Command::Status | Command::Diff | Command::Log => {
                let active = self
                    .tabs
                    .active()
                    .map(|path| path.to_string_lossy().into_owned());
                self.switch_view(WorkspaceView::Git, window, cx);
                if let Some(panel) = self.git.as_ref().map(Entity::downgrade) {
                    window.defer(cx, move |window, cx| {
                        _ = panel.update(cx, |panel, cx| match command {
                            Command::Tree => panel.vim_toggle_tree(window, cx),
                            Command::Status => panel.vim_worktree(false, active, window, cx),
                            Command::Diff => panel.vim_worktree(true, active, window, cx),
                            Command::Log => panel.vim_history(window, cx),
                            _ => {}
                        });
                    });
                }
            }
            Command::GitFileHistory => {
                let selected = self.vim_source(window, cx).is_some_and(|file| {
                    let editor = file.editor.read(cx);
                    file.vim.mode().visual()
                        && !editor.selected_range().is_empty()
                        && !editor.is_composing()
                });
                self.open_editor_git_history(selected, window, cx);
            }
            Command::GitPreviewHunk => self.vim_toggle_editor_hunk(window, cx),
            Command::AlternateTab => {
                if let Some(previous) = self.tabs.previous().map(std::path::Path::to_owned) {
                    self.activate_tab(&previous, window, cx);
                }
            }
            Command::Close => self.close_active_tab(&super::CloseTab, window, cx),
            Command::CloseOtherTabs => {
                if let Some(active) = self.tabs.active().map(std::path::Path::to_owned) {
                    let closing = self
                        .tabs
                        .paths()
                        .iter()
                        .filter(|path| **path != active)
                        .cloned()
                        .collect();
                    self.close_tabs(closing, window, cx);
                }
            }
            Command::CloseAllTabs => {
                let closing = self.tabs.paths().to_vec();
                self.close_tabs(closing, window, cx);
            }
            Command::CloseSavedTabs => {
                let closing = self
                    .tabs
                    .paths()
                    .iter()
                    .filter(|path| !self.tab_is_dirty(path))
                    .cloned()
                    .collect();
                self.close_tabs(closing, window, cx);
            }
            Command::CloseRightTabs => {
                if let Some(index) = self.tabs.active().and_then(|path| self.tabs.index(path)) {
                    let closing = self.tabs.paths()[index + 1..].to_vec();
                    self.close_tabs(closing, window, cx);
                }
            }
            Command::Comment => self.vim_source_action(source::Action::Comment, window, cx),
            Command::CodeActions => window.dispatch_action(Box::new(input::ToggleCodeActions), cx),
            Command::Diagnostics => {
                if let Some(file) = self.vim_source(window, cx) {
                    self.open_diagnostic_list(file.editor.entity_id(), cx);
                }
            }
            Command::Rename => window.dispatch_action(Box::new(gpui_base::input::RenameSymbol), cx),
            Command::Format => self.format_document(&super::FormatDocument, window, cx),
            Command::SelectLanguage => {
                self.toggle_language_picker(&super::SelectLanguage, window, cx);
            }
            Command::CopyPathAndLine => {
                if let Some(location) = self.vim_path_and_line(window, cx) {
                    location.copy_with_feedback(window, cx);
                }
            }
            Command::CopyCodeScreenshot => {
                if let Some(file) = self.vim_source(window, cx) {
                    let action =
                        super::code_screenshot::CopyCodeScreenshot(file.editor.entity_id());
                    self.copy_code_screenshot(&action, window, cx);
                }
            }
            Command::LeanToggleInfoView => self.toggle_lean_infoview(cx),
            Command::LeanPinGoal => self.pin_current_lean_goal(cx),
            Command::LeanRestartFile => self.restart_active_lean_file(Some(window), cx),
            Command::ToggleSidebar => {
                let visible = if self.view == WorkspaceView::Docs {
                    self.session.panels.docs_tree
                } else {
                    self.session.panels.editor_tree
                };
                let next = !visible;
                self.set_file_tree_visible(next);
                if next {
                    self.resume_tree_reveal(window, cx);
                } else if self.tree.tree_focus.is_focused(window) {
                    if let Some(focus) = self.vim.return_from_tree.take() {
                        focus.focus(window, cx);
                    } else if self.view == WorkspaceView::Docs {
                        self.focus_document_content(window, cx);
                    } else {
                        self.focus_workspace_content(None, window, cx);
                    }
                }
                cx.notify();
            }
            Command::CyclePreviewMode => self.cycle_active_editor_preview(window, cx),
            Command::ToggleWrap => self.toggle_wrap(&super::ToggleWrap, window, cx),
            Command::ToggleInlayHints => {
                self.toggle_inlay_hints(&super::ToggleInlayHints, window, cx);
            }
            Command::ToggleLineNumbers => {
                self.toggle_line_numbers(&super::ToggleLineNumbers, window, cx);
            }
            Command::ToggleRenderWhitespace => {
                self.toggle_render_whitespace(&super::ToggleRenderWhitespace, window, cx);
            }
            Command::CycleTheme => self.cycle_theme_action(&super::CycleTheme, window, cx),
            Command::ToggleTerminalMaximized => {
                self.toggle_terminal_maximized_shortcut(
                    &super::terminal::ToggleTerminalMaximized,
                    window,
                    cx,
                );
            }
            Command::ToggleSettings => {
                self.toggle_settings(&super::ToggleSettings, window, cx);
            }
            Command::AgentToggle => self.toggle_agent_panel(window, cx),
            Command::AgentFocus => self.open_agent_panel_and_focus(window, cx),
            Command::AgentNewSession => {
                self.open_agent_panel_and_focus(window, cx);
                self.start_new_agent_session(window, cx);
            }
            Command::AgentSendSelection => {
                self.attach_active_selection_to_agent(true, window, cx);
            }
            Command::AgentSendLeanGoal => {
                if let Some((path, line, text)) = self.live_lean_goal_for_agent() {
                    self.send_lean_goal_to_agent(path, line, text, window, cx);
                }
            }
            Command::AgentSessions => {
                self.open_agent_panel_and_focus(window, cx);
                self.set_agent_session_picker_open(true, window, cx);
            }
            Command::AgentToggleExpand => {
                if self.agent_panel_open() {
                    let next = !(self.session.agent_expanded == Some(true));
                    self.session.agent_expanded = next.then_some(true);
                    self.window_session.session_revision += 1;
                    cx.notify();
                }
            }
            Command::Go(_) => unreachable!("g commands are dispatched by scope"),
        }
    }

    fn vim_path_and_line(&self, window: &Window, cx: &App) -> Option<CopyPathAndLine> {
        if self.view == WorkspaceView::Git {
            return self.git.as_ref()?.read(cx).vim_copy_diff_line(window, cx);
        }
        let file = self.vim_source(window, cx)?;
        if super::untitled::is_untitled(&file.path) {
            return None;
        }
        let editor = file.editor.read(cx);
        let offset = file.vim.caret_offset(editor);
        let row = editor.text().offset_to_point(offset).row;
        Some(CopyPathAndLine::new(&file.path, row + 1))
    }

    pub(super) fn vim_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let hint = self.vim.hint.as_ref()?;
        if !hint.visible || !hint.focus.is_focused(window) {
            return None;
        }
        let mut items = Vec::new();
        for binding in hint.kind.bindings() {
            let Some(suffix) = binding.keys.strip_prefix(&hint.prefix) else {
                continue;
            };
            let Some(key) = suffix.chars().next() else {
                continue;
            };
            if !self.vim_hint_command_available(hint.kind, binding.command, window, cx)
                || items.iter().any(|(existing, _, _)| *existing == key)
            {
                continue;
            }
            let is_group = suffix.len() > key.len_utf8();
            items.push((
                key,
                match hint.kind {
                    HintKind::Leader if is_group => group_label(key),
                    _ => binding.label,
                },
                is_group,
            ));
        }
        if items.is_empty() {
            return None;
        }
        let selector = hint.kind.selector();
        let colors = Palette::for_mode(cx.theme().mode);
        let dark = cx.theme().mode.is_dark();
        let code_font = super::ui_code_font(cx);
        let ui_size = super::text_base_size(cx);
        let leaf_key_color: Hsla = rgb(if dark { 0xe5c07b } else { 0x9a5b13 }).into();

        let prefix_tokens: Vec<String> = std::iter::once(match hint.kind {
            HintKind::Leader => "Space".to_owned(),
            HintKind::Go(_) => "g".to_owned(),
        })
        .chain(hint.prefix.chars().map(|key| {
            if key == ' ' {
                "Space".to_owned()
            } else {
                key.to_string()
            }
        }))
        .collect();
        let active_group_title = (hint.kind == HintKind::Leader)
            .then(|| hint.prefix.chars().next())
            .flatten()
            .map(|ch| t!(group_label(ch)).into_owned());

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .pb_1()
            .mb_0p5()
            .border_b_1()
            .border_color(colors.border)
            .child(h_flex().items_center().gap_1().children(
                prefix_tokens.into_iter().enumerate().map(|(ix, token)| {
                    h_flex()
                        .items_center()
                        .gap_1()
                        .when(ix > 0, |row| {
                            row.child(
                                div()
                                    .text_size(px(ui_size - 1.))
                                    .text_color(colors.muted)
                                    .child("›"),
                            )
                        })
                        .child(
                            div()
                                .font_family(code_font.clone())
                                .font_semibold()
                                .text_color(colors.ink)
                                .child(token),
                        )
                }),
            ))
            .when_some(active_group_title, |row, title| {
                row.child(
                    div()
                        .text_size(px(ui_size - 1.))
                        .font_medium()
                        .text_color(colors.accent)
                        .child(title),
                )
            });

        let has_group = items.iter().any(|(_, _, is_group)| *is_group);
        let items: Vec<(String, &'static str, bool)> = items
            .into_iter()
            .map(|(key, label, is_group)| {
                let key_str = if key == ' ' {
                    "Space".to_owned()
                } else {
                    key.to_string()
                };
                (key_str, label, is_group)
            })
            .collect();
        let key_width = items
            .iter()
            .map(|(key_str, _, _)| {
                status_text_width(window, &code_font, ui_size, key_str, FontWeight::NORMAL).ceil()
            })
            .fold(px(0.), Pixels::max);
        let panel = v_flex()
            .id(selector)
            .occlude()
            .debug_selector(move || selector.into())
            .popover_style(cx)
            .w(px(320.).min(window.viewport_size().width - px(24.)))
            .max_h((window.viewport_size().height * 0.75).max(px(60.)))
            .overflow_y_scroll()
            .gap(px(2.))
            .px_3()
            .py_2()
            .text_size(px(ui_size))
            .child(header)
            .children(items.into_iter().map(|(key_str, label, is_group)| {
                let key_color = if is_group {
                    colors.accent
                } else {
                    leaf_key_color
                };
                let description = t!(label).into_owned();
                let label_selector = format!("{selector}-key-label-{key_str}");
                h_flex()
                    .debug_selector(|| format!("{selector}-key-{key_str}"))
                    .w_full()
                    .items_center()
                    .gap(px(16.))
                    .py(px(0.5))
                    .child(
                        h_flex().w(key_width).flex_shrink_0().justify_end().child(
                            div()
                                .debug_selector(|| format!("{selector}-key-code-{key_str}"))
                                .whitespace_nowrap()
                                .font_family(code_font.clone())
                                .text_color(key_color)
                                .child(key_str),
                        ),
                    )
                    .child(
                        h_flex()
                            .debug_selector(move || label_selector.clone())
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(2.))
                            .when(has_group, |row| {
                                row.child(
                                    div()
                                        .w(px(12.))
                                        .flex_shrink_0()
                                        .font_family(code_font.clone())
                                        .text_color(colors.accent.opacity(0.85))
                                        .when(is_group, |el| el.child("+")),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if is_group { colors.accent } else { colors.ink })
                                    .child(description),
                            ),
                    )
                    .when(is_group, |row| {
                        row.child(super::icon(
                            IconName::ChevronRight,
                            colors.accent.opacity(0.8),
                            13.,
                        ))
                    })
            }));
        let bottom = if self.view == WorkspaceView::Editor {
            8. + STATUS_HEIGHT
        } else {
            8.
        };
        Some(
            deferred(
                div()
                    .absolute()
                    .right(px(12.))
                    .bottom(px(bottom))
                    .child(panel),
            )
            .with_priority(gpui_base::POPUP_PRIORITY - 1),
        )
    }

    fn focus_vim_tree(
        &mut self,
        keep_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vim.return_from_tree = window.focused(cx);
        self.set_file_tree_visible(true);
        if keep_selection
            && let Some(index) = self
                .rows
                .iter()
                .position(|row| row.entry.path == self.tree.tree_keyboard_path)
        {
            self.scroll_tree_row_into_view(index);
            self.tree.tree_focus.focus(window, cx);
            cx.notify();
            return;
        }
        let path = if self.view == WorkspaceView::Docs {
            self.doc
                .as_ref()
                .map(|doc| doc.read(cx).path.clone())
                .or_else(|| self.session.document.clone())
        } else {
            self.tabs.active().map(std::path::Path::to_owned)
        }
        .filter(|path| !path.is_absolute());
        if let Some(path) = path {
            if self.view == WorkspaceView::Docs {
                self.docs_state.docs_tree_reveal =
                    Some(super::repo_sync::TreeRevealTarget::active_tab(path.clone()));
            } else {
                self.tree.tree_selected = Some(path.clone());
                self.tree.tree_reveal =
                    Some(super::repo_sync::TreeRevealTarget::active_tab(path.clone()));
            }
            self.focus_tree(path, window, cx);
        } else {
            self.tree.tree_focus.focus(window, cx);
            cx.notify();
        }
        self.resume_tree_reveal(window, cx);
    }

    fn vim_focus_left_or_right(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.view == WorkspaceView::Git {
            let moved = self.git.as_ref().is_some_and(|panel| {
                panel.update(cx, |panel, cx| {
                    panel.vim_focus_adjacent_pane(key, window, cx)
                })
            });
            if moved {
                return true;
            }
            if key == "l" && self.agent_panel_open() {
                self.focus_open_agent_panel(window, cx);
                return true;
            }
            return false;
        }
        let in_tree = self.tree.tree_focus.is_focused(window) && self.tree.tree_edit.is_none();
        let in_source = self.vim_source(window, cx).is_some();
        let reader = self.vim_reader(window, cx);
        let preview = self.view == WorkspaceView::Editor
            && self.active_editor_preview_mode() == crate::session::EditorPreviewMode::Split;
        let svg_preview = preview
            && self.tabs.active().is_some_and(|path| {
                self.preview_kind_for(path) == Some(super::editor_preview::PreviewKind::Svg)
            });
        let in_content = in_source
            || reader.is_some()
            || self.vim_non_text_preview_focused(window)
            || self.vim_large_file_focused(window, cx)
            || self.focus.is_focused(window);
        match key {
            "h" if preview
                && (reader.is_some() || svg_preview && self.vim_image_focused(window)) =>
            {
                self.focus_workspace_content(None, window, cx);
            }
            "h" if in_content
                && !in_tree
                && !self.standalone_state.standalone
                && self.repository.is_some() =>
            {
                self.focus_vim_tree(false, window, cx);
            }
            "l" if in_tree => {
                self.vim.return_from_tree = None;
                if self.view == WorkspaceView::Docs {
                    self.focus_document_content(window, cx);
                } else {
                    if self.terminal_maximized() {
                        self.restore_terminal_split();
                        cx.notify();
                    }
                    self.focus_workspace_content(None, window, cx);
                }
            }
            "l" if in_source && preview => {
                if let Some(preview) = self.active_markdown_preview() {
                    preview.update(cx, |preview, cx| preview.focus_content(window, cx));
                } else if svg_preview {
                    self.image_ui.image_viewer_focus.focus(window, cx);
                } else if self.agent_panel_open() {
                    self.focus_open_agent_panel(window, cx);
                } else {
                    return false;
                }
            }
            "l" if in_content
                && matches!(self.view, WorkspaceView::Editor | WorkspaceView::Docs)
                && !self.terminal_maximized()
                && self.agent_panel_open() =>
            {
                self.focus_open_agent_panel(window, cx);
            }
            _ => return false,
        }
        true
    }

    fn vim_large_file_focused(&self, window: &Window, cx: &App) -> bool {
        self.view == WorkspaceView::Editor
            && !self.terminal_maximized()
            && self
                .active_large_file()
                .is_some_and(|(_, large)| large.read(cx).focus_handle(cx).is_focused(window))
    }

    fn vim_resize_pane(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers
            != (Modifiers {
                control: true,
                ..Modifiers::none()
            })
            || cx.has_active_drag()
        {
            return false;
        }
        let (axis, delta) = match key.key.as_str() {
            "left" => (Axis::Horizontal, -PANE_RESIZE_STEP),
            "right" => (Axis::Horizontal, PANE_RESIZE_STEP),
            "up" => (Axis::Vertical, -PANE_RESIZE_STEP),
            "down" => (Axis::Vertical, PANE_RESIZE_STEP),
            _ => return false,
        };
        if self.agent_panel_focused(window, cx) {
            if self.agent_panel_has_modal_overlay(cx)
                || self.agent_panel_text_input_focused(window, cx)
            {
                return false;
            }
            if axis == Axis::Horizontal {
                let viewport = window.viewport_size().width;
                let tree_width = self.visible_file_tree_width(viewport);
                let current = f32::from(self.agent_rail_width(window));
                self.set_agent_rail_width(current - f32::from(delta), viewport, tree_width);
                cx.notify();
                return true;
            }
            let lean_coexisting = self.view == WorkspaceView::Editor
                && self
                    .active_file()
                    .is_some_and(|file| self.lean_infoview_visible(&file.path, cx))
                && self
                    .session
                    .agent_lean_layout
                    .unwrap_or(crate::session::RightInspectorLayout::Stacked)
                    == crate::session::RightInspectorLayout::Stacked;
            if lean_coexisting {
                let step = if delta < px(0.) { -0.05 } else { 0.05 };
                let next = self.agent_lean_split_fraction() + step;
                self.set_agent_lean_split_fraction(next);
                cx.notify();
                return true;
            }
            return false;
        }
        if self.view == WorkspaceView::Git {
            let agent_width = if self.agent_panel_open() {
                self.agent_rail_width(window)
            } else {
                px(0.)
            };
            let available_width = (window.viewport_size().width - agent_width).max(px(0.));
            return axis == Axis::Horizontal
                && self.git.as_ref().is_some_and(|panel| {
                    panel.update(cx, |panel, cx| {
                        panel.vim_resize_pane(delta, available_width, window, cx)
                    })
                });
        }
        if self.terminal_focused(window, cx) {
            return axis == Axis::Vertical
                && !self.terminal_composing(cx)
                && self.move_terminal_divider(delta, window, cx);
        }
        let source = self.vim_source(window, cx);
        if source.is_some_and(|file| {
            let editor = file.editor.read(cx);
            !file.vim.accepts_leader()
                || editor.is_composing()
                || editor.completion_menu_state().open
                || editor.code_action_menu_state().open
        }) {
            return false;
        }
        let in_source = source.is_some();
        let reader = self.vim_reader(window, cx);
        let in_content = in_source
            || reader.is_some()
            || self.vim_non_text_preview_focused(window)
            || self.vim_large_file_focused(window, cx)
            || self.focus.is_focused(window);
        if axis == Axis::Vertical {
            return in_content && self.move_terminal_divider(delta, window, cx);
        }

        let width = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(width);
        let in_tree = self.tree.tree_focus.is_focused(window) && self.tree.tree_edit.is_none();
        let in_document = self.view == WorkspaceView::Docs && reader.is_some();
        if let Some(current) = tree_width
            && (in_tree || (delta < px(0.) && (in_source || in_document)))
        {
            self.set_file_tree_width(current + delta, width, cx);
            return true;
        }
        if !in_content {
            return false;
        }

        let agent_width = if self.agent_panel_open() {
            self.agent_rail_width(window)
        } else {
            px(0.)
        };
        let content_width = (width - tree_width.unwrap_or_default() - agent_width).max(px(0.));
        if self.view == WorkspaceView::Editor
            && self.active_editor_preview_mode() == crate::session::EditorPreviewMode::Split
            && (in_source || reader.is_some() || self.vim_image_focused(window))
        {
            return self.move_editor_preview_divider(delta, content_width, cx);
        }
        if in_document
            && let Some(reader) = reader
            && let Some(width) = reader.update(cx, |reader, cx| {
                reader.move_outline_divider(delta, content_width, window, cx)
            })
        {
            self.outline_width = width;
            cx.notify();
            return true;
        }
        if let Some(current) = tree_width {
            self.set_file_tree_width(current + delta, width, cx);
            return true;
        }
        false
    }

    fn vim_focus_pane(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers
            != (Modifiers {
                control: true,
                ..Modifiers::default()
            })
            || !matches!(key.key.as_str(), "h" | "j" | "k" | "l")
        {
            return false;
        }
        if self.terminal_focused(window, cx) {
            if self.terminal_composing(cx) {
                return false;
            }
            return match key.key.as_str() {
                "h" if !self.standalone_state.standalone && self.repository.is_some() => {
                    self.focus_vim_tree(true, window, cx);
                    true
                }
                "k" => self.focus_above_terminal(window, cx),
                "l" if self.agent_panel_open() => {
                    if self.terminal_maximized() {
                        self.restore_terminal_split();
                        cx.notify();
                    }
                    self.focus_open_agent_panel(window, cx);
                    true
                }
                _ => true,
            };
        }
        if self.agent_panel_focused(window, cx) {
            if self.agent_panel_has_modal_overlay(cx) {
                return false;
            }
            return match key.key.as_str() {
                "h" => {
                    if self.view == WorkspaceView::Git {
                        let available_width = (window.viewport_size().width
                            - self.agent_rail_width(window))
                        .max(px(0.));
                        if let Some(panel) = &self.git {
                            panel.update(cx, |panel, cx| {
                                panel.vim_focus_from_right(available_width, window, cx);
                            });
                        } else {
                            self.focus.focus(window, cx);
                        }
                        return true;
                    }
                    let preview = self.view == WorkspaceView::Editor
                        && self.active_editor_preview_mode()
                            == crate::session::EditorPreviewMode::Split;
                    if preview {
                        if let Some(reader) = self.active_markdown_preview() {
                            reader.update(cx, |reader, cx| reader.focus_content(window, cx));
                            return true;
                        }
                        if self.tabs.active().is_some_and(|path| {
                            self.preview_kind_for(path)
                                == Some(super::editor_preview::PreviewKind::Svg)
                        }) {
                            self.image_ui.image_viewer_focus.focus(window, cx);
                            return true;
                        }
                    }
                    self.focus_workspace_content(None, window, cx);
                    true
                }
                "k" => {
                    let composer_focused = self
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window);
                    let interaction_focused = self.agent_panel.interaction_focus.is_focused(window)
                        || self
                            .agent_panel
                            .interaction_input
                            .as_ref()
                            .is_some_and(|input| {
                                input.read(cx).focus_handle(cx).is_focused(window)
                            })
                        || self
                            .agent_panel
                            .interaction_form
                            .as_ref()
                            .is_some_and(|form| {
                                form.text_inputs
                                    .values()
                                    .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
                            });
                    if composer_focused {
                        if !self.focus_agent_interaction(window, cx) {
                            self.focus_agent_transcript(window, cx);
                        }
                    } else if interaction_focused {
                        self.focus_agent_transcript(window, cx);
                    }
                    true
                }
                "j" => {
                    let interaction_focused = self.agent_panel.interaction_focus.is_focused(window)
                        || self
                            .agent_panel
                            .interaction_input
                            .as_ref()
                            .is_some_and(|input| {
                                input.read(cx).focus_handle(cx).is_focused(window)
                            })
                        || self
                            .agent_panel
                            .interaction_form
                            .as_ref()
                            .is_some_and(|form| {
                                form.text_inputs
                                    .values()
                                    .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
                            });
                    if self.agent_transcript_focused(window, cx) {
                        if !self.focus_agent_interaction(window, cx)
                            && self.agent_panel.read_only_session.is_none()
                        {
                            self.focus_agent_composer(window, cx);
                        }
                    } else if interaction_focused && self.agent_panel.read_only_session.is_none() {
                        self.focus_agent_composer(window, cx);
                    }
                    true
                }
                _ => true,
            };
        }
        let source = self.vim_source(window, cx);
        if source.is_some_and(|file| {
            let editor = file.editor.read(cx);
            editor.is_composing()
                || editor.completion_menu_state().open
                || editor.code_action_menu_state().open
        }) {
            return false;
        }
        let diff = self
            .git
            .as_ref()
            .filter(|_| self.view == WorkspaceView::Git);
        if diff.is_some_and(|panel| panel.read(cx).vim_diff_composing(window, cx)) {
            return false;
        }
        let command_mode = source.is_some_and(|file| file.vim.mode() != source::Mode::Insert)
            || diff.is_some_and(|panel| panel.read(cx).vim_diff_command_mode(window, cx));
        let moved = match key.key.as_str() {
            "h" | "l" => self.vim_focus_left_or_right(&key.key, window, cx),
            "j" if self.view == WorkspaceView::Editor
                && (source.is_some()
                    || (self.tree.tree_focus.is_focused(window)
                        && self.tree.tree_edit.is_none())
                    || self.focus.is_focused(window)
                    || self.vim_reader(window, cx).is_some()
                    || self.vim_non_text_preview_focused(window)
                    || self.vim_large_file_focused(window, cx)) =>
            {
                self.focus_open_terminal(window, cx)
            }
            _ => false,
        };
        moved || command_mode
    }

    fn status_vim_button(&self, colors: Palette, cx: &Context<Self>) -> Div {
        let enabled = self.config.current().keyboard.vim_mode;
        let (art, label, color, selector) = if enabled {
            (
                include_bytes!("icons/vim-on.svg").as_slice(),
                t!("vim.disable"),
                rgb(if cx.theme().mode.is_dark() {
                    0x9cc4aa
                } else {
                    0x42765a
                })
                .into(),
                "status-vim-icon-on",
            )
        } else {
            (
                include_bytes!("icons/vim-off.svg").as_slice(),
                t!("vim.enable"),
                colors.muted,
                "status-vim-icon-off",
            )
        };
        div()
            .flex_shrink_0()
            .debug_selector(move || selector.into())
            .child(
                super::quiet_button("status-vim-toggle")
                    .with_size(STATUS_BUTTON_SIZE)
                    .size(STATUS_BUTTON_SIZE)
                    .p_0()
                    .icon_size(STATUS_ICON_SIZE)
                    .icon(Icon::default().data(art).text_color(color))
                    .toggled(enabled)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .debug_selector(|| "status-vim-toggle".into())
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_vim_mode(window, cx))),
            )
    }

    pub(super) fn vim_status(
        &self,
        file: Option<&OpenFile>,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        size: f32,
    ) -> (Div, Pixels) {
        let button = self.status_vim_button(colors, cx);
        let group = h_flex().h_full().gap(STATUS_ITEM_GAP).flex_shrink_0();
        let toggle_width = STATUS_ITEM_GAP + STATUS_BUTTON_SIZE;
        if !self.config.current().keyboard.vim_mode {
            return (group.pl(STATUS_ITEM_GAP).child(button), toggle_width);
        }

        let pending = if self.active_vim_ex_command(window, cx).is_some() {
            String::new()
        } else if let Some(hint) = &self.vim.hint {
            hint.kind.display(&hint.prefix, SPACE)
        } else if let Some(file) = self.vim_source(window, cx) {
            file.vim.pending().to_owned()
        } else {
            String::new()
        };
        let mono = cx.theme().mono_font_family.clone();
        let mode = file.map(|file| file.vim.mode());
        let mode_width = mode.map_or(px(0.), |mode| {
            mode_label_width(window, &mono, size, mode.label())
        });
        let mode_slot = mode.map_or(px(0.), |_| max_mode_width(window, &mono, size));
        let capacity = if self.vim.wide_status { 9 } else { 5 };
        let pending_width = status_text_width(
            window,
            &mono,
            size,
            &visible_suffix(PENDING_SAMPLE, capacity),
            FontWeight::NORMAL,
        );
        let pending_display = visible_suffix(&pending, capacity);
        let group = group
            .font_family(mono)
            .when(mode.is_none(), |group| group.pl(STATUS_ITEM_GAP))
            .when_some(mode, |group, mode| {
                let label = mode.label();
                let (background, foreground) = mode_colors(mode, cx.theme().mode.is_dark());
                group.child(
                    h_flex()
                        .flex_shrink_0()
                        .w(mode_width)
                        .h(MODE_HEIGHT)
                        .justify_center()
                        .font_semibold()
                        .bg(background)
                        .text_color(foreground)
                        .child(label)
                        .debug_selector(|| format!("status-vim-mode: {label}")),
                )
            })
            .child(button)
            .child(
                baseline_aligned(cx, size, size, pending_display.clone())
                    .id("status-vim-pending")
                    .w(pending_width + mode_slot - mode_width)
                    .overflow_hidden()
                    .aria_label(pending)
                    .debug_selector(|| format!("status-vim-pending: {pending_display}")),
            );
        (group, toggle_width + mode_slot)
    }

    pub(super) fn measure_vim_status(
        &self,
        cx: &Context<Self>,
        size: f32,
    ) -> Option<impl IntoElement + use<>> {
        if !self.config.current().keyboard.vim_mode {
            return None;
        }
        let workspace = cx.weak_entity();
        let wide = self.vim.wide_status;
        let family = cx.theme().mono_font_family.clone();
        Some(
            canvas(
                move |bounds, window, _| {
                    let group = max_mode_width(window, &family, size)
                        + STATUS_BUTTON_SIZE
                        + STATUS_ITEM_GAP * 2.
                        + status_text_width(
                            window,
                            &family,
                            size,
                            PENDING_SAMPLE,
                            FontWeight::NORMAL,
                        );
                    bounds.size.width >= group + px(12. * size + 12.)
                },
                move |_, next_wide, window, cx| {
                    if next_wide != wide {
                        let workspace = workspace.clone();
                        window.defer(cx, move |_, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                if this.vim.wide_status != next_wide {
                                    this.vim.wide_status = next_wide;
                                    cx.notify();
                                }
                            });
                        });
                    }
                },
            )
            .absolute()
            .size_full(),
        )
    }
}

fn mode_colors(mode: source::Mode, dark: bool) -> (Rgba, Rgba) {
    let (background, foreground) = match (mode, dark) {
        (source::Mode::Normal, false) => (0xe8edff, 0x354fb0),
        (source::Mode::Normal, true) => (0x363940, 0xe1e4ea),
        (source::Mode::Insert, false) => (0xe1f2e8, 0x0b6747),
        (source::Mode::Insert, true) => (0x2b4239, 0xc0e1cf),
        (source::Mode::Replace, false) => (0xfce8e6, 0xb3261e),
        (source::Mode::Replace, true) => (0x4c2d2d, 0xf2b8b5),
        (_, false) => (0xf1e6fc, 0x7225b9),
        (_, true) => (0x41374d, 0xe2d3ef),
    };
    (rgb(background), rgb(foreground))
}

fn status_text_width(
    window: &Window,
    family: &SharedString,
    size: f32,
    text: &str,
    weight: FontWeight,
) -> Pixels {
    let mut run = TextStyle::default().to_run(text.len());
    run.font.family = family.clone();
    run.font.weight = weight;
    window
        .text_system()
        .layout_line(text, px(size), &[run], None)
        .width
}

fn mode_label_width(window: &Window, family: &SharedString, size: f32, label: &str) -> Pixels {
    let width = |value| status_text_width(window, family, size, value, FontWeight::SEMIBOLD);
    (width(label) + width("0") * 2.).ceil()
}

fn max_mode_width(window: &Window, family: &SharedString, size: f32) -> Pixels {
    source::Mode::ALL
        .into_iter()
        .map(|mode| mode_label_width(window, family, size, mode.label()))
        .fold(px(0.), Pixels::max)
}

fn ctrl_backslash(key: &Keystroke) -> bool {
    key.modifiers
        == Modifiers {
            control: true,
            ..Default::default()
        }
        && matches!(key.key.as_str(), "\\" | "backslash")
}

fn ctrl_bracket(key: &Keystroke) -> bool {
    key.modifiers
        == Modifiers {
            control: true,
            ..Default::default()
        }
        && matches!(key.key.as_str(), "[" | "bracketleft")
}

fn replay_char_keystroke(ch: char) -> Option<Keystroke> {
    if ch == ' ' {
        return Keystroke::parse("space").ok();
    }
    Some(Keystroke {
        key: ch.to_lowercase().to_string(),
        key_char: Some(ch.to_string()),
        modifiers: Modifiers {
            shift: ch.is_ascii_uppercase(),
            ..Default::default()
        },
    })
}

#[cfg(test)]
mod tests;
