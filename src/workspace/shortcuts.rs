use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

use anyhow::{Result, ensure};
use gpui::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, KeyContext, Keystroke, NoAction,
};
use gpui_component::{input, kbd::Kbd};
use rust_i18n::t;

use super::{
    CloseRepositoryPicker, CloseSettings, CloseTab, CloseWindow, CompleteRepositoryPath,
    CompleteSuggestion, FindInAgent, FindInDocument, FindNextMatch, FindPreviousMatch,
    FindReferences, FocusAgentComposer, FormatDocument, GoToLine, HideApp, MinimizeWindow,
    NewAgentSession, NewFile, NewWindow, NextRepositoryPath, NextTab, OpenLocalFile,
    OpenLocalFileStandalone, OpenLocator, OpenRepository, PinLeanGoal, PreviousRepositoryPath,
    PreviousTab, QuitApp, RestartLeanFile, SaveFile, SaveFileAs, SelectLanguage,
    SendLeanGoalToAgent, SendSelectionToAgent, SwitchWorkspaceView, ToggleAgentPanel,
    ToggleInlayHints, ToggleLanguageWrap, ToggleLeanInfoView, ToggleLineNumbers,
    ToggleRenderWhitespace, ToggleSettings, ToggleTerminal, ToggleWrap, WorkspaceView, ZoomWindow,
    app_menu,
    caret_hints::ShowSignatureHelp,
    conflict_editor::{MarkConflictResolved, NextConflict, PreviousConflict},
    editor_diagnostics::{NextDiagnostic, PreviousDiagnostic},
    file_tree,
    locator::NavigateLocator,
    source_history::{SourceBack, SourceForward},
    terminal::{CopyTerminal, FindInTerminal, NewTerminal, PasteTerminal, ToggleTerminalMaximized},
    tree_transfer::{CopyTreeEntry, CutTreeEntry, MoveTreeClipboard, PasteTreeEntry},
    ui_scale::AdjustUiScale,
};
use crate::config::ConfigFile;

gpui::actions!(workspace, [SubmitHistoryEdit, SubmitCommit]);

pub(super) type Overrides = BTreeMap<String, Vec<String>>;

const INPUT: &str = "Input";
const EDITOR: &str = "Input && mode == editor";
const EDITOR_MULTI_CURSOR: &str = "Input && mode == editor && !VimMode";
const SEARCH_PANEL_MULTI_CURSOR: &str = "SearchPanel && !VimMode";
const INPUT_PASTE_ALIAS: &str = "Input && (mode != editor || !VimMode)";
const SOURCE_EDITOR: &str = "WorkspaceEditor > (Input && mode == editor && !Locator)";
const OUTSIDE_TERMINAL: &str = "!Terminal && !Locator";
const FILE_TREE: &str = "FileTree && !Input";
const WORKSPACE_TREE: &str = "WorkspaceFileTree && !Input";
const TERMINAL_INPUT: &str = "TerminalInput";
const COMMAND_VIEWS: &str = "!Terminal && !Locator && !RepoPicker && !SettingsPage";

struct Rule {
    id: &'static str,
    key: Option<&'static str>,
    action: Box<dyn Action>,
    context: Option<&'static str>,
    default_only: bool,
    raw: bool,
}

fn rules() -> Vec<Rule> {
    let mut rules = Vec::new();
    let mac = cfg!(target_os = "macos");
    let mut add = |id, key, action, context, default_only, raw| {
        rules.push(Rule {
            id,
            key,
            action,
            context,
            default_only,
            raw,
        });
    };
    macro_rules! bind {
        ($id:literal, $key:expr, $action:expr, $context:expr) => {
            add($id, Some($key), Box::new($action), $context, false, false)
        };
        ($id:literal, $key:expr, $action:expr, $context:expr, alias) => {
            add($id, Some($key), Box::new($action), $context, true, false)
        };
    }
    macro_rules! unassigned {
        ($id:literal, $action:expr, $context:expr) => {
            add($id, None, Box::new($action), $context, false, false)
        };
    }
    macro_rules! raw {
        ($id:literal, $key:expr, $context:literal) => {
            add(
                $id,
                Some($key),
                Box::new(NoAction),
                Some($context),
                false,
                true,
            )
        };
    }

    bind!(
        "terminal.toggle",
        "ctrl-`",
        ToggleTerminal,
        Some("!Locator")
    );
    if mac {
        bind!(
            "terminal.toggle",
            "ctrl-<",
            ToggleTerminal,
            Some("terminal_backquote == LessThan && !Locator"),
            alias
        );
        bind!(
            "terminal.toggle",
            "ctrl-·",
            ToggleTerminal,
            Some("terminal_backquote == MiddleDot && !Locator"),
            alias
        );
    }
    bind!(
        "terminal.new",
        "secondary-shift-t",
        NewTerminal,
        Some("Terminal && !Locator && !RepoPicker && !SettingsPage")
    );
    bind!(
        "terminal.maximize",
        "ctrl-shift-m",
        ToggleTerminalMaximized,
        Some("WorkspaceEditor && TerminalOpen && !Locator")
    );
    bind!(
        "terminal.next_tab",
        "ctrl-tab",
        NextTab,
        Some(TERMINAL_INPUT)
    );
    bind!(
        "terminal.previous_tab",
        "ctrl-shift-tab",
        PreviousTab,
        Some(TERMINAL_INPUT)
    );
    bind!(
        "terminal.copy",
        if mac { "cmd-c" } else { "ctrl-shift-c" },
        CopyTerminal,
        Some(TERMINAL_INPUT)
    );
    bind!(
        "terminal.paste",
        if mac { "cmd-v" } else { "ctrl-shift-v" },
        PasteTerminal,
        Some(TERMINAL_INPUT)
    );
    if mac {
        bind!(
            "terminal.copy",
            "cmd-shift-c",
            CopyTerminal,
            Some(TERMINAL_INPUT),
            alias
        );
        bind!(
            "terminal.paste",
            "cmd-shift-v",
            PasteTerminal,
            Some(TERMINAL_INPUT),
            alias
        );
    }
    bind!(
        "terminal.paste",
        "shift-insert",
        PasteTerminal,
        Some(TERMINAL_INPUT)
    );
    bind!(
        "terminal.find",
        if mac { "cmd-f" } else { "ctrl-shift-f" },
        FindInTerminal,
        Some("Terminal || (Terminal > SearchPanel > Input)")
    );
    bind!("view.zoom_in", "secondary-=", AdjustUiScale::Increase, None);
    bind!(
        "view.zoom_out",
        "secondary--",
        AdjustUiScale::Decrease,
        None
    );
    bind!("view.reset_zoom", "secondary-0", AdjustUiScale::Reset, None);

    let views = Some("!Locator && !RepoPicker && !SettingsPage");
    let cmd_views = Some(COMMAND_VIEWS);
    bind!(
        "view.documents",
        "ctrl-1",
        SwitchWorkspaceView(WorkspaceView::Docs),
        views
    );
    bind!(
        "view.editor",
        "ctrl-2",
        SwitchWorkspaceView(WorkspaceView::Editor),
        views
    );
    bind!(
        "view.git",
        "ctrl-3",
        SwitchWorkspaceView(WorkspaceView::Git),
        views
    );
    if mac {
        bind!(
            "view.documents",
            "cmd-1",
            SwitchWorkspaceView(WorkspaceView::Docs),
            cmd_views,
            alias
        );
        bind!(
            "view.editor",
            "cmd-2",
            SwitchWorkspaceView(WorkspaceView::Editor),
            cmd_views,
            alias
        );
        bind!(
            "view.git",
            "cmd-3",
            SwitchWorkspaceView(WorkspaceView::Git),
            cmd_views,
            alias
        );
    }
    bind!(
        "workspace.open_locator",
        "secondary-p",
        OpenLocator,
        Some("!Terminal && !SettingsPage && !AgentCompletion && !AgentPicker")
    );
    bind!(
        "app.settings",
        "secondary-,",
        ToggleSettings,
        Some("!Locator")
    );
    bind!(
        "editor.definition",
        "f12",
        input::GoToDefinition,
        Some("Input && mode == editor && !Locator")
    );
    if mac {
        bind!(
            "editor.completion",
            "alt-escape",
            input::ShowCompletions,
            Some(SOURCE_EDITOR)
        );
    }
    bind!(
        "editor.completion",
        "ctrl-space",
        input::ShowCompletions,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "editor.references",
        "shift-f12",
        FindReferences,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "workspace.open_repository",
        "secondary-o",
        OpenRepository,
        Some(OUTSIDE_TERMINAL)
    );
    bind!(
        "workspace.toggle_agent",
        "secondary-shift-a",
        ToggleAgentPanel,
        Some(COMMAND_VIEWS)
    );
    bind!(
        "workspace.focus_agent_composer",
        "secondary-alt-a",
        FocusAgentComposer,
        Some(COMMAND_VIEWS)
    );
    bind!(
        "workspace.new_agent_session",
        "secondary-alt-n",
        NewAgentSession,
        Some(COMMAND_VIEWS)
    );
    bind!(
        "workspace.send_selection_to_agent",
        "secondary-alt-k",
        SendSelectionToAgent,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "workspace.send_lean_goal_to_agent",
        "alt-shift-a",
        SendLeanGoalToAgent,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "editor.find",
        "secondary-f",
        FindInDocument,
        Some("Reader && !Locator && !AgentThread")
    );
    bind!(
        "agent.find",
        "secondary-f",
        FindInAgent,
        Some("AgentThread && !AgentPicker && !AgentSessionManager")
    );
    bind!("file.save", "secondary-s", SaveFile, Some(OUTSIDE_TERMINAL));
    bind!(
        "editor.format",
        "alt-shift-f",
        FormatDocument,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "editor.toggle_wrap",
        "alt-z",
        ToggleWrap,
        Some(OUTSIDE_TERMINAL)
    );
    let editor_tabs = Some("WorkspaceEditor && !Terminal && !Locator && !AgentPanel");
    bind!("file.close_tab", "secondary-w", CloseTab, editor_tabs);
    bind!("file.next_tab", "ctrl-tab", NextTab, editor_tabs);
    bind!(
        "file.previous_tab",
        "ctrl-shift-tab",
        PreviousTab,
        editor_tabs
    );
    bind!(
        "file.new",
        "secondary-n",
        NewFile,
        Some("!AgentCompletion && !AgentPicker")
    );
    bind!("window.new", "secondary-shift-n", NewWindow, None);
    bind!(
        "file.open",
        "secondary-shift-o",
        OpenLocalFile,
        Some(OUTSIDE_TERMINAL)
    );
    bind!(
        "file.open_standalone",
        "secondary-alt-o",
        OpenLocalFileStandalone,
        Some(OUTSIDE_TERMINAL)
    );
    bind!(
        "file.save_as",
        "secondary-shift-s",
        SaveFileAs,
        Some(OUTSIDE_TERMINAL)
    );
    bind!("window.close", "secondary-shift-w", CloseWindow, None);
    bind!("app.quit", "secondary-q", QuitApp, None);
    bind!(
        "editor.language",
        "secondary-alt-l",
        SelectLanguage,
        editor_tabs
    );
    bind!("window.minimize", "secondary-m", MinimizeWindow, None);
    bind!("window.zoom", "f11", ZoomWindow, None);
    if mac {
        bind!("app.hide", "cmd-h", HideApp, None);
    }

    bind!("editor.undo", "secondary-z", input::Undo, Some("GitReview"));
    bind!(
        "editor.redo",
        if mac { "cmd-shift-z" } else { "ctrl-y" },
        input::Redo,
        Some("GitReview")
    );
    if !mac {
        bind!(
            "editor.redo",
            "ctrl-shift-z",
            input::Redo,
            Some("GitReview")
        );
    }
    let history = Some("(WorkspaceEditor || WorkspaceDocs) && !Terminal && !Locator");
    bind!(
        "editor.back",
        if mac { "ctrl--" } else { "alt-left" },
        SourceBack,
        history
    );
    bind!(
        "editor.forward",
        if mac { "ctrl-shift--" } else { "alt-right" },
        SourceForward,
        history
    );
    bind!(
        "editor.next_diagnostic",
        "f8",
        NextDiagnostic,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "editor.previous_diagnostic",
        "shift-f8",
        PreviousDiagnostic,
        Some(SOURCE_EDITOR)
    );
    raw!("editor.next_diagnostic", "f8", "DiagnosticList");
    raw!("editor.previous_diagnostic", "shift-f8", "DiagnosticList");
    let find = Some(
        "(WorkspaceEditor > ((Input && mode == editor && !Locator) || (Reader && !Locator))) || (AgentThread && !AgentPicker && !AgentSessionManager)",
    );
    if mac {
        bind!("editor.find_next", "cmd-g", FindNextMatch, find);
        bind!(
            "editor.find_previous",
            "cmd-shift-g",
            FindPreviousMatch,
            find
        );
    }
    bind!("editor.find_next", "f3", FindNextMatch, find);
    bind!("editor.find_previous", "shift-f3", FindPreviousMatch, find);
    bind!(
        "editor.signature",
        "secondary-shift-space",
        ShowSignatureHelp,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "editor.go_to_line",
        "ctrl-g",
        GoToLine,
        Some("WorkspaceEditor && !Terminal && !Locator && !LargeFile && !AgentPanel")
    );
    unassigned!(
        "editor.toggle_inlay_hints",
        ToggleInlayHints,
        Some(OUTSIDE_TERMINAL)
    );
    unassigned!(
        "editor.toggle_line_numbers",
        ToggleLineNumbers,
        Some(OUTSIDE_TERMINAL)
    );
    unassigned!(
        "editor.toggle_whitespace",
        ToggleRenderWhitespace,
        Some(OUTSIDE_TERMINAL)
    );
    unassigned!(
        "editor.toggle_language_wrap",
        ToggleLanguageWrap,
        Some("WorkspaceEditor && !Terminal && !Locator && !AgentPanel")
    );
    bind!(
        "lean.toggle_infoview",
        "alt-shift-i",
        ToggleLeanInfoView,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "lean.pin_goal",
        "alt-shift-p",
        PinLeanGoal,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "lean.restart_file",
        "alt-shift-r",
        RestartLeanFile,
        Some(SOURCE_EDITOR)
    );
    bind!(
        "conflict.next",
        "alt-f7",
        NextConflict,
        Some("ConflictEditor && !Locator")
    );
    bind!(
        "conflict.previous",
        "alt-shift-f7",
        PreviousConflict,
        Some("ConflictEditor && !Locator")
    );
    bind!(
        "conflict.mark_resolved",
        if mac { "cmd-enter" } else { "ctrl-enter" },
        MarkConflictResolved,
        Some("ConflictEditor || (ConflictEditor > Input)")
    );

    bind!(
        "tree.copy_relative_path",
        if mac {
            "alt-cmd-shift-c"
        } else {
            "ctrl-shift-c"
        },
        file_tree::CopyTreeRelativePath,
        Some(FILE_TREE)
    );
    bind!(
        "tree.preview",
        "space",
        file_tree::OpenTreeFile { preview: true },
        Some("FileTree && !Input && !VimTree")
    );
    bind!(
        "tree.open",
        if mac { "cmd-down" } else { "enter" },
        file_tree::OpenTreeFile { preview: false },
        Some(FILE_TREE)
    );
    if mac {
        bind!(
            "tree.open",
            "enter",
            file_tree::OpenTreeFile { preview: false },
            Some("FileTree && !WorkspaceFileTree && !Input"),
            alias
        );
    }
    bind!(
        "tree.rename",
        "f2",
        file_tree::RenameTreeEntry,
        Some(WORKSPACE_TREE)
    );
    if mac {
        bind!(
            "tree.rename",
            "enter",
            file_tree::RenameTreeEntry,
            Some(WORKSPACE_TREE)
        );
    }
    bind!(
        "tree.delete",
        if mac { "cmd-backspace" } else { "delete" },
        file_tree::DeleteTreeEntry,
        Some(WORKSPACE_TREE)
    );
    bind!(
        "tree.refresh",
        "f5",
        file_tree::RefreshTree,
        Some(WORKSPACE_TREE)
    );
    bind!(
        "tree.copy",
        "secondary-c",
        CopyTreeEntry,
        Some(WORKSPACE_TREE)
    );
    bind!(
        "tree.cut",
        "secondary-x",
        CutTreeEntry,
        Some(WORKSPACE_TREE)
    );
    bind!(
        "tree.paste",
        "secondary-v",
        PasteTreeEntry,
        Some(WORKSPACE_TREE)
    );
    if mac {
        bind!(
            "tree.move_clipboard",
            "alt-cmd-v",
            MoveTreeClipboard,
            Some(WORKSPACE_TREE)
        );
    }

    raw!("locator.reveal", "alt-enter", "Locator");
    raw!("editor.find", "secondary-f", "LargeFile");
    raw!("editor.copy", "secondary-c", "LargeFile");
    raw!("large_file.go_to_line", "secondary-g", "LargeFile");
    raw!("large_file.refresh", "f5", "LargeFile");
    raw!("image.previous", "left", "ImageViewer");
    raw!("image.previous", "up", "ImageViewer");
    raw!("image.next", "right", "ImageViewer");
    raw!("image.next", "down", "ImageViewer");
    if !mac {
        raw!("git.reword", "f2", "GitHistory");
    }
    raw!("git.move_commit_up", "alt-up", "GitCommitOrder");
    raw!("git.move_commit_down", "alt-down", "GitCommitOrder");
    bind!(
        "git.submit_commit",
        "ctrl-enter",
        SubmitCommit,
        Some("GitCommitMessage || (GitCommitMessage > Input)")
    );
    if mac {
        bind!(
            "git.submit_commit",
            "cmd-enter",
            SubmitCommit,
            Some("GitCommitMessage || (GitCommitMessage > Input)")
        );
    }
    bind!(
        "git.submit_history_edit",
        "ctrl-enter",
        SubmitHistoryEdit,
        Some("GitHistoryEdit || (GitHistoryEdit > Input)")
    );
    if mac {
        bind!(
            "git.submit_history_edit",
            "cmd-enter",
            SubmitHistoryEdit,
            Some("GitHistoryEdit || (GitHistoryEdit > Input)")
        );
    }
    rules
}

fn fixed_bindings() -> Vec<KeyBinding> {
    const DIALOG_VIM_NAV: &str = "Dialog && !Input && !Select && !Combobox && !PopupMenu && !List && !Tree && !DatePicker && !TimeField && !ColorPicker && !NumberInput && !PopoverContent && !GitCommitOrder";
    let mut bindings = vec![
        KeyBinding::new("h", gpui_base::actions::SelectLeft, Some(DIALOG_VIM_NAV)),
        KeyBinding::new("l", gpui_base::actions::SelectRight, Some(DIALOG_VIM_NAV)),
        KeyBinding::new("escape", input::Escape, Some("Locator")),
        KeyBinding::new("escape", input::Escape, Some("Locator > Input")),
        KeyBinding::new("escape", CloseSettings, Some("SettingsPage")),
        KeyBinding::new("escape", CloseRepositoryPicker, Some("RepoPicker")),
        KeyBinding::new("escape", CloseRepositoryPicker, Some("RepoPicker > Input")),
        KeyBinding::new("down", NextRepositoryPath, Some("RepoPicker > Input")),
        KeyBinding::new(
            "down",
            NextRepositoryPath,
            Some("RepoPathSuggestions > Input"),
        ),
        KeyBinding::new(
            "up",
            PreviousRepositoryPath,
            Some("RepoPathSuggestions > Input"),
        ),
        KeyBinding::new(
            "tab",
            CompleteRepositoryPath,
            Some("RepoPathSuggestions > Input"),
        ),
        KeyBinding::new("tab", CompleteSuggestion, Some("SuggestionPopup > Input")),
        KeyBinding::new("up", file_tree::NavigateTree::Up, Some(FILE_TREE)),
        KeyBinding::new("down", file_tree::NavigateTree::Down, Some(FILE_TREE)),
        KeyBinding::new("left", file_tree::NavigateTree::Left, Some(FILE_TREE)),
        KeyBinding::new("right", file_tree::NavigateTree::Right, Some(FILE_TREE)),
        KeyBinding::new(
            "shift-up",
            file_tree::ExtendTreeSelection::Up,
            Some(WORKSPACE_TREE),
        ),
        KeyBinding::new(
            "shift-down",
            file_tree::ExtendTreeSelection::Down,
            Some(WORKSPACE_TREE),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            file_tree::SelectAllTreeEntries,
            Some(WORKSPACE_TREE),
        ),
        KeyBinding::new(
            "escape",
            file_tree::ClearTreeSelection,
            Some(WORKSPACE_TREE),
        ),
        KeyBinding::new(
            "ctrl-w",
            input::DeleteToPreviousWordStart,
            Some("AgentComposer"),
        ),
        KeyBinding::new(
            "ctrl-n",
            input::MoveDown,
            Some(
                "AgentCompletion || AgentPicker || (AgentCompletion > Input) || (AgentPicker > Input)",
            ),
        ),
        KeyBinding::new(
            "ctrl-p",
            input::MoveUp,
            Some(
                "AgentCompletion || AgentPicker || (AgentCompletion > Input) || (AgentPicker > Input)",
            ),
        ),
    ];
    for (key, action) in [
        ("tab", NavigateLocator::NextTab),
        ("shift-tab", NavigateLocator::PreviousTab),
        ("ctrl-tab", NavigateLocator::NextControl),
        ("ctrl-shift-tab", NavigateLocator::PreviousControl),
    ] {
        bindings.push(KeyBinding::new(
            key,
            action,
            Some("(LocatorTabs > Input) || LocatorTabs"),
        ));
    }
    let clipboard = if cfg!(target_os = "macos") {
        ["cmd-c", "cmd-v"]
    } else {
        ["ctrl-shift-c", "ctrl-shift-v"]
    };
    for key in [
        "tab",
        "shift-tab",
        "ctrl-c",
        "ctrl-f",
        "ctrl-v",
        "shift-insert",
    ]
    .into_iter()
    .chain(clipboard)
    {
        bindings.push(KeyBinding::new(key, NoAction, Some(TERMINAL_INPUT)));
    }
    bindings
}

#[derive(Clone, Copy)]
struct SharedCommand {
    id: &'static str,
    keep_in_other_inputs: bool,
}

fn shared_command(binding: &KeyBinding) -> Option<SharedCommand> {
    let context = binding.predicate()?.to_string();
    let action = binding.action().as_any();
    let mut keep_in_other_inputs = false;
    let id = if context == INPUT || context == INPUT_PASTE_ALIAS {
        keep_in_other_inputs = true;
        if action.is::<input::Copy>() {
            "editor.copy"
        } else if action.is::<input::Cut>() {
            "editor.cut"
        } else if action.is::<input::Paste>() {
            "editor.paste"
        } else if action.is::<input::SelectAll>() {
            "editor.select_all"
        } else if action.is::<input::Undo>() {
            "editor.undo"
        } else if action.is::<input::Redo>() {
            "editor.redo"
        } else if action.is::<input::Search>() {
            "editor.find"
        } else if action.is::<input::Replace>() {
            "editor.replace"
        } else if action.is::<input::ToggleCodeActions>() {
            "editor.code_actions"
        } else if action.is::<input::Indent>() {
            "editor.indent"
        } else if action.is::<input::Outdent>() {
            "editor.outdent"
        } else {
            return None;
        }
    } else if context == "Diff" && action.is::<input::Copy>() {
        "editor.copy"
    } else if context == "Diff" && action.is::<input::SelectAll>() {
        "editor.select_all"
    } else if binding.action().name().rsplit("::").next() == Some("RenameSymbol")
        && context == EDITOR
    {
        "editor.rename_symbol"
    } else if context == "Input && LineCommands" {
        let key = binding.keystrokes().first()?.inner();
        match (key.key.as_str(), key.modifiers.alt, key.modifiers.shift) {
            ("k", _, _) => "editor.delete_line",
            ("/", _, _) => "editor.toggle_comment",
            ("up", true, false) => "editor.move_line_up",
            ("down", true, false) => "editor.move_line_down",
            ("up", _, true) => "editor.duplicate_line_up",
            ("down", _, true) => "editor.duplicate_line_down",
            _ => return None,
        }
    } else if context == EDITOR_MULTI_CURSOR {
        if action.is::<input::AddCursorAbove>() {
            "editor.add_cursor_above"
        } else if action.is::<input::AddCursorBelow>() {
            "editor.add_cursor_below"
        } else if action.is::<input::SelectNextOccurrence>() {
            "editor.select_next_occurrence"
        } else if action.is::<input::SkipNextOccurrence>() {
            "editor.skip_next_occurrence"
        } else if action.is::<input::SelectAllOccurrences>() {
            "editor.select_all_occurrences"
        } else if action.is::<input::AddCursorsToLineEnds>() {
            "editor.add_cursors_to_line_ends"
        } else if action.is::<input::UndoCursor>() {
            "editor.undo_cursor"
        } else if action.is::<input::RedoCursor>() {
            "editor.redo_cursor"
        } else {
            return None;
        }
    } else if context == SEARCH_PANEL_MULTI_CURSOR && action.is::<input::SelectAllSearchMatches>() {
        "editor.select_all_search_matches"
    } else {
        return None;
    };
    Some(SharedCommand {
        id,
        keep_in_other_inputs,
    })
}

fn registered_bindings(cx: &App, skip: usize) -> Vec<KeyBinding> {
    cx.key_bindings()
        .borrow()
        .bindings()
        .skip(skip)
        .cloned()
        .collect()
}

pub(super) struct ShortcutState {
    source: Option<PathBuf>,
    original: Vec<KeyBinding>,
    requested: Overrides,
    active: BTreeMap<&'static str, Vec<KeyBinding>>,
    error: Option<String>,
    installed_count: usize,
}
impl Global for ShortcutState {}

pub(super) fn ensure(cx: &mut App) {
    if cx.has_global::<ShortcutState>() {
        return;
    }
    let mut original = registered_bindings(cx, 0);
    if !cfg!(target_os = "macos") {
        original.push(KeyBinding::new("ctrl-shift-z", input::Redo, Some(INPUT)));
    }
    if cfg!(any(target_os = "linux", target_os = "windows")) {
        // GPUI dispatches bindings before the editor's Vim key handler.
        original.push(KeyBinding::new(
            "shift-insert",
            input::Paste,
            Some(INPUT_PASTE_ALIAS),
        ));
    }
    let compiled =
        compile(&Overrides::new(), &original, cx).expect("the built-in shortcuts must be valid");
    let active = compiled.active;
    cx.set_global(ShortcutState {
        source: None,
        original,
        requested: Overrides::new(),
        active,
        error: None,
        installed_count: 0,
    });
    install(compiled.bindings, false, cx);
    cx.on_keyboard_layout_change(|cx| {
        let state = cx.global::<ShortcutState>();
        let requested = state.requested.clone();
        refresh(&requested, cx);
    })
    .detach();
}

pub(super) fn initialize(file: &ConfigFile, cx: &mut App) {
    ensure(cx);
    if cx.global::<ShortcutState>().source.is_none() {
        let source = file.path().ok().map(PathBuf::from);
        cx.global_mut::<ShortcutState>().source = source;
        refresh(&file.current().keyboard.shortcuts, cx);
    }
}

pub(super) fn reload(file: &ConfigFile, cx: &mut App) {
    let Some(state) = cx.try_global::<ShortcutState>() else {
        return;
    };
    if state.source.as_deref() == file.path().ok()
        && state.requested != file.current().keyboard.shortcuts
    {
        refresh(&file.current().keyboard.shortcuts, cx);
    }
}

fn refresh(overrides: &Overrides, cx: &mut App) {
    let result = compile(overrides, &cx.global::<ShortcutState>().original, cx);
    cx.global_mut::<ShortcutState>().requested = overrides.clone();
    match result {
        Ok(compiled) => {
            let state = cx.global_mut::<ShortcutState>();
            state.active = compiled.active;
            state.error = None;
            install(compiled.bindings, true, cx);
        }
        Err(error) => cx.global_mut::<ShortcutState>().error = Some(error.to_string()),
    }
}

fn install(bindings: Vec<KeyBinding>, retain_late: bool, cx: &mut App) {
    let state = cx.global::<ShortcutState>();
    let late = if retain_late {
        registered_bindings(cx, state.installed_count)
    } else {
        Vec::new()
    };
    cx.global_mut::<ShortcutState>().installed_count = bindings.len();
    cx.clear_key_bindings();
    cx.bind_keys(bindings.into_iter().chain(late));
    app_menu::sync_app_menus(cx);
}

pub(super) fn validate(overrides: &Overrides, cx: &App) -> Result<()> {
    if let Some(state) = cx.try_global::<ShortcutState>() {
        compile(overrides, &state.original, cx)?;
    } else {
        compile(overrides, &registered_bindings(cx, 0), cx)?;
    }
    Ok(())
}

pub(super) fn error(cx: &App) -> Option<&str> {
    cx.try_global::<ShortcutState>()?.error.as_deref()
}

pub(super) fn command_ids(cx: &App) -> Vec<&'static str> {
    let rules = rules();
    let mut ids: Vec<_> = rules.iter().map(|rule| rule.id).collect();
    if let Some(state) = cx.try_global::<ShortcutState>() {
        ids.extend(
            state
                .original
                .iter()
                .filter_map(|binding| shared_command(binding).map(|command| command.id)),
        );
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(super) fn label(id: &str) -> String {
    t!(format!("shortcut.command.{id}")).into_owned()
}

pub(super) fn display(id: &str, cx: &App) -> Option<String> {
    effective(id, cx)
        .first()
        .and_then(|binding| binding.keystrokes().first())
        .map(|stroke| Kbd::format(stroke.inner()))
}

pub(super) fn hint(label: &str, id: &str, cx: &App) -> String {
    display(id, cx).map_or_else(
        || label.to_owned(),
        |key| t!("shortcut.hint", label = label, key = key).into_owned(),
    )
}

pub(super) fn format_key(key: &str, cx: &App) -> String {
    Keystroke::parse_with_os(key, cx.platform_info().os)
        .map_or_else(|_| key.to_owned(), |key| Kbd::format(&key))
}

pub(super) fn configured_keys(id: &str, cx: &App) -> Vec<(String, String)> {
    let mut keys = Vec::new();
    let os = cx.platform_info().os;
    for binding in effective(id, cx) {
        if binding
            .predicate()
            .is_some_and(|predicate| predicate.to_string().contains("terminal_backquote"))
        {
            continue;
        }
        for stroke in binding.keystrokes() {
            let key = stroke.inner().unparse(os);
            if !keys.iter().any(|(existing, _)| existing == &key) {
                keys.push((key, Kbd::format(stroke.inner())));
            }
        }
    }
    keys
}

fn effective<'a>(id: &str, cx: &'a App) -> &'a [KeyBinding] {
    cx.try_global::<ShortcutState>()
        .and_then(|state| state.active.get(id))
        .map_or(&[], Vec::as_slice)
}

pub(super) fn matches(id: &str, key: &Keystroke, cx: &App) -> bool {
    effective(id, cx)
        .iter()
        .any(|binding| binding.match_keystrokes(std::slice::from_ref(key)) == Some(false))
}

pub(super) fn capture(key: &Keystroke, cx: &App) -> Option<String> {
    let string = key.unparse(cx.platform_info().os);
    parse(&string, cx).ok()?;
    Some(string)
}

fn parse(key: &str, cx: &App) -> Result<Keystroke> {
    let error = || anyhow::anyhow!(t!("shortcut.invalid_key", key = key));
    ensure!(
        key.split_whitespace().count() == 1 && key.trim() == key && !key.contains("->"),
        error()
    );
    let parsed = Keystroke::parse_with_os(key, cx.platform_info().os).map_err(|_| error())?;
    let name = parsed.key.as_str();
    let named = matches!(
        name,
        "escape"
            | "enter"
            | "tab"
            | "backspace"
            | "delete"
            | "insert"
            | "space"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
    );
    let function = name
        .strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=35).contains(&number));
    let printable = name.chars().count() == 1
        && name
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace());
    ensure!(named || function || printable, error());
    ensure!(
        parsed.modifiers.modified() || function || !matches!(name, "escape" | "tab" | "backspace"),
        t!("shortcut.reserved_key", key = key)
    );
    Ok(parsed)
}

fn predicate(context: Option<&str>) -> Option<Rc<KeyBindingContextPredicate>> {
    context.map(|context| {
        Rc::new(KeyBindingContextPredicate::parse(context).expect("invalid shortcut context"))
    })
}

fn load(
    key: &str,
    action: Box<dyn Action>,
    context: Option<Rc<KeyBindingContextPredicate>>,
    cx: &App,
) -> Result<KeyBinding> {
    Ok(KeyBinding::load(key, action, context, false, None, cx)?)
}

struct Compiled {
    bindings: Vec<KeyBinding>,
    active: BTreeMap<&'static str, Vec<KeyBinding>>,
}

struct Candidate {
    id: Option<&'static str>,
    binding: KeyBinding,
    custom: bool,
    originally_assigned: bool,
    installed: bool,
}

fn compile(overrides: &Overrides, original: &[KeyBinding], cx: &App) -> Result<Compiled> {
    let mut result = Compiled {
        bindings: Vec::new(),
        active: BTreeMap::new(),
    };
    let mut candidates = Vec::new();
    let mut replacements = Vec::new();
    let mut original_keys = Vec::new();
    let mut layout_aliases = Vec::new();
    let mut add = |id: Option<&'static str>,
                   binding: KeyBinding,
                   raw: bool,
                   custom: bool,
                   originally_assigned: bool| {
        if let Some(id) = id {
            result.active.entry(id).or_default().push(binding.clone());
        }
        if !raw {
            result.bindings.push(binding.clone());
        }
        candidates.push(Candidate {
            id,
            binding,
            custom,
            originally_assigned,
            installed: !raw,
        });
    };
    for binding in original {
        let Some(command) = shared_command(binding) else {
            add(None, binding.clone(), false, false, true);
            continue;
        };
        let id = command.id;
        let context = if command.keep_in_other_inputs {
            predicate(Some(EDITOR))
        } else {
            binding.predicate()
        };
        if overrides.contains_key(id) {
            if command.keep_in_other_inputs {
                let key = binding.keystrokes()[0]
                    .inner()
                    .unparse(cx.platform_info().os);
                let preserved = load(
                    &key,
                    binding.action().boxed_clone(),
                    predicate(Some("Input && mode != editor")),
                    cx,
                )?;
                add(None, preserved, false, false, true);
            }
            original_keys.push((
                id,
                binding.action().boxed_clone(),
                context.clone(),
                binding.keystrokes()[0]
                    .inner()
                    .unparse(cx.platform_info().os),
            ));
            replacements.push((id, binding.action().boxed_clone(), context, false));
        } else {
            add(Some(id), binding.clone(), false, false, true);
        }
    }

    for binding in fixed_bindings() {
        add(None, binding, false, false, true);
    }

    for (keys, context) in [
        (&["ctrl-d", "ctrl-z", "ctrl-\\"][..], TERMINAL_INPUT),
        (
            &["up", "down"][..],
            "GitHistory || GitCommitOrder || DiagnosticList || Locator",
        ),
        (
            &[
                "ctrl-[", "ctrl-\\", "ctrl-b", "ctrl-d", "ctrl-e", "ctrl-f", "ctrl-i", "ctrl-o",
                "ctrl-r", "ctrl-u", "ctrl-v", "ctrl-w", "ctrl-x", "ctrl-a", "ctrl-y",
            ][..],
            "VimSource || VimReader || VimTree",
        ),
    ] {
        for key in keys {
            let reserved = KeyBinding::new(key, NoAction, Some(context));
            add(None, reserved, true, false, true);
        }
    }

    let mut unassigned_ids = Vec::new();
    for rule in rules() {
        let context = predicate(rule.context);
        let id = rule.id;
        if overrides.contains_key(id) {
            if let Some(key) = rule.key {
                let default_key = Keystroke::parse_with_os(key, cx.platform_info().os)?
                    .unparse(cx.platform_info().os);
                original_keys.push((
                    id,
                    rule.action.boxed_clone(),
                    context.clone(),
                    default_key.clone(),
                ));
                if rule.default_only {
                    layout_aliases.push((id, default_key, context));
                } else {
                    replacements.push((id, rule.action, context, rule.raw));
                }
            } else {
                replacements.push((id, rule.action, context, rule.raw));
            }
        } else if let Some(key) = rule.key {
            let binding = load(key, rule.action, context, cx)?;
            add(Some(id), binding, rule.raw, false, true);
        } else {
            unassigned_ids.push(id);
        }
    }

    let mut unique = Vec::new();
    for (id, action, context, raw) in replacements {
        if unique.iter().any(
            |(other_id, other_action, other_context, other_raw): &(&str, Box<dyn Action>, _, _)| {
                *other_id == id
                    && action.partial_eq(other_action.as_ref())
                    && *other_context == context
                    && *other_raw == raw
            },
        ) {
            continue;
        }
        unique.push((id, action, context, raw));
    }

    let mut normalized = BTreeMap::new();
    for (id, action, context, raw) in unique {
        let keys = match normalized.entry(id) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let mut keys = Vec::new();
                for source in &overrides[id] {
                    let key = parse(source, cx)
                        .map_err(|error| anyhow::anyhow!("{}: {error}", label(id)))?;
                    ensure!(
                        key.key != "space" && key.key.chars().count() != 1
                            || key.modifiers.control
                            || key.modifiers.platform
                            || key.modifiers.alt
                            || id == "tree.preview"
                                && key.key == "space"
                                && !key.modifiers.modified(),
                        t!("shortcut.text_key", key = source)
                    );
                    let key = key.unparse(cx.platform_info().os);
                    ensure!(
                        !keys.contains(&key),
                        t!("shortcut.duplicate_key", command = label(id), key = key)
                    );
                    keys.push(key);
                }
                entry.insert(keys)
            }
        };
        for key in keys {
            let context = if let Some((_, _, alias_context)) = layout_aliases
                .iter()
                .find(|(alias_id, alias_key, _)| *alias_id == id && alias_key == key)
            {
                alias_context.clone()
            } else if cx.platform_info().is_mac()
                && matches!(id, "view.documents" | "view.editor" | "view.git")
                && Keystroke::parse_with_os(key, cx.platform_info().os)?
                    .modifiers
                    .platform
            {
                predicate(Some(COMMAND_VIEWS))
            } else {
                context.clone()
            };
            let binding = load(key, action.boxed_clone(), context.clone(), cx)?;
            let originally_assigned = original_keys.iter().any(
                |(original_id, original_action, original_context, original_key)| {
                    *original_id == id
                        && *original_key == *key
                        && *original_context == context
                        && action.partial_eq(original_action.as_ref())
                },
            );
            add(Some(id), binding, raw, true, originally_assigned);
        }
    }
    drop(add);
    for id in unassigned_ids {
        result.active.entry(id).or_default();
    }
    // GPUI selects the last equally scoped binding for in-app menu labels.
    // Keep configured keys in user order in the model and reverse the installed alternatives.
    if let Some(first) = candidates.iter().position(|candidate| candidate.custom) {
        let installed_custom = candidates[first..]
            .iter()
            .filter(|candidate| candidate.installed)
            .count();
        let start = result.bindings.len() - installed_custom;
        result.bindings[start..].reverse();
    }
    check_conflicts(&candidates)?;
    Ok(result)
}

fn check_conflicts(candidates: &[Candidate]) -> Result<()> {
    if !candidates.iter().any(|candidate| candidate.custom) {
        return Ok(());
    }
    let stacks = context_stacks();
    for candidate in candidates.iter().filter(|candidate| candidate.custom) {
        let id = candidate.id.unwrap();
        let key = candidate.binding.keystrokes()[0].inner();
        for other in candidates {
            if other.id == Some(id)
                || candidate.originally_assigned && other.originally_assigned
                || other
                    .binding
                    .match_keystrokes(std::slice::from_ref(key))
                    .is_none()
            {
                continue;
            }
            if other.binding.action().as_any().is::<NoAction>()
                && other.id.is_none()
                && id.starts_with("terminal.")
                && matches!(id, "terminal.copy" | "terminal.paste")
                && !(key.modifiers.control
                    && !key.modifiers.shift
                    && matches!(key.key.as_str(), "c" | "v" | "d" | "f" | "z" | "\\"))
                && !matches!(key.key.as_str(), "tab")
            {
                continue;
            }
            let enabled = |binding: &KeyBinding, stack: &[KeyContext]| {
                binding
                    .predicate()
                    .is_none_or(|predicate| predicate.depth_of(stack).is_some())
            };
            if let Some((scope, _)) = stacks.iter().find(|(_, stack)| {
                enabled(&candidate.binding, stack) && enabled(&other.binding, stack)
            }) {
                let other = other
                    .id
                    .map_or_else(|| t!("shortcut.control_binding").into_owned(), label);
                anyhow::bail!(t!(
                    "shortcut.conflict",
                    command = label(id),
                    key = Kbd::format(key),
                    other = other,
                    scope = t!(format!("shortcut.scope.{scope}"))
                ));
            }
        }
    }
    Ok(())
}

fn context_stacks() -> Vec<(&'static str, Vec<KeyContext>)> {
    [
        ("app", &[""][..]),
        ("settings", &["SettingsPage", "Input"]),
        ("settings", &["SettingsPage"]),
        (
            "editor",
            &["WorkspaceEditor", "Input mode=editor LineCommands"],
        ),
        (
            "editor",
            &[
                "WorkspaceEditor",
                "ConflictEditor",
                "Input mode=editor LineCommands",
            ],
        ),
        (
            "editor",
            &[
                "WorkspaceEditor VimMode",
                "Input mode=editor LineCommands VimSource",
            ],
        ),
        ("reader", &["Reader WorkspaceDocs", "Text"]),
        ("reader", &["Reader WorkspaceDocs", "Text VimReader"]),
        ("editor", &["WorkspaceEditor", "Reader"]),
        ("finder", &["WorkspaceEditor", "DocumentFind", "Input"]),
        ("finder", &["WorkspaceEditor", "SearchPanel", "Input"]),
        ("tree", &["WorkspaceEditor", "FileTree WorkspaceFileTree"]),
        (
            "tree",
            &["WorkspaceEditor", "FileTree WorkspaceFileTree VimTree"],
        ),
        (
            "tree",
            &["WorkspaceEditor", "FileTree WorkspaceFileTree", "Input"],
        ),
        ("tree", &["Reader", "GitReview", "FileTree"]),
        (
            "terminal",
            &["WorkspaceEditor TerminalOpen", "Terminal", "TerminalInput"],
        ),
        (
            "terminal",
            &[
                "WorkspaceEditor TerminalOpen",
                "Terminal",
                "SearchPanel",
                "Input",
            ],
        ),
        (
            "terminal",
            &[
                "WorkspaceEditor TerminalOpen",
                "Input mode=editor LineCommands",
            ],
        ),
        ("locator", &["WorkspaceEditor", "Locator", "Input"]),
        (
            "locator",
            &["WorkspaceEditor", "Locator LocatorTabs", "Input"],
        ),
        (
            "locator",
            &[
                "WorkspaceEditor",
                "Locator LocatorTabs",
                "LocatorPreview",
                "Input mode=editor LineCommands",
            ],
        ),
        (
            "repository",
            &[
                "WorkspaceEditor",
                "RepoPicker",
                "RepoPathSuggestions",
                "Input",
            ],
        ),
        (
            "git",
            &["Reader", "GitReview", "Input mode=editor LineCommands"],
        ),
        ("git", &["Reader", "GitReview", "Diff"]),
        (
            "git",
            &[
                "Reader VimMode",
                "GitReview",
                "Input mode=editor LineCommands VimSource",
            ],
        ),
        ("git", &["Reader", "GitReview", "GitCommitMessage", "Input"]),
        ("git", &["Reader", "GitHistory"]),
        ("git", &["Reader", "GitHistoryEdit", "GitCommitOrder"]),
        ("git", &["Reader", "GitHistoryEdit", "Input"]),
        ("large_file", &["WorkspaceEditor", "LargeFile"]),
        ("image", &["WorkspaceEditor", "ImageViewer"]),
        ("diagnostics", &["WorkspaceEditor", "DiagnosticList"]),
    ]
    .into_iter()
    .map(|(name, stack)| {
        (
            name,
            stack
                .iter()
                .map(|context| KeyContext::parse(context).expect("invalid shortcut context stack"))
                .collect(),
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, FocusHandle, InteractiveElement as _, IntoElement, Render, TestAppContext,
        VisualTestContext, Window, div,
    };

    use super::*;

    struct Probe {
        focus: FocusHandle,
        saves: usize,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("shortcut-probe")
                .key_context("WorkspaceEditor")
                .track_focus(&self.focus)
                .on_action(cx.listener(|probe, _: &SaveFile, _, _| probe.saves += 1))
        }
    }

    #[::core::prelude::v1::test]
    fn reload_replaces_aliases_and_keeps_the_last_valid_shortcuts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        let mut file = ConfigFile::load(Some(path.clone()));
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_component::init(cx);
            initialize(&file, cx);
        });
        let (first, visual) = app.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Probe { focus, saves: 0 }
        });
        let first_window = visual.update(|window, _| window.window_handle());
        let (second, visual) = app.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Probe { focus, saves: 0 }
        });
        let second_window = visual.update(|window, _| window.window_handle());
        std::fs::write(
            &path,
            "[keyboard.shortcuts]\n\"file.save\" = [\"f9\", \"f6\"]\n",
        )?;
        file.reload()?;
        app.update(|cx| {
            reload(&file, cx);
            assert_eq!(display("file.save", cx).as_deref(), Some("F9"));
        });
        let native = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        for window in [first_window, second_window] {
            let mut visual = VisualTestContext::from_window(window, &app);
            visual.simulate_keystrokes(native);
            visual.simulate_keystrokes("f9 f6");
        }
        app.update(|cx| {
            assert_eq!(first.read(cx).saves, 2);
            assert_eq!(second.read(cx).saves, 2);
        });

        std::fs::write(
            &path,
            "[editor]\nline_numbers = false\n[keyboard.shortcuts]\n\"file.save\" = [\"f11\"]\n",
        )?;
        file.reload()?;
        app.update(|cx| {
            reload(&file, cx);
            assert!(error(cx).is_some());
            assert_eq!(display("file.save", cx).as_deref(), Some("F9"));
            assert!(!file.current().editor.line_numbers);
        });

        for (text, count) in [
            ("[keyboard.shortcuts]\n\"file.save\" = []\n", 2),
            ("[keyboard]\nvim_mode = false\n", 3),
        ] {
            std::fs::write(&path, text)?;
            file.reload()?;
            app.update(|cx| {
                reload(&file, cx);
                assert!(error(cx).is_none());
            });
            let mut visual = VisualTestContext::from_window(first_window, &app);
            visual.simulate_keystrokes("f9 f6");
            visual.simulate_keystrokes(native);
            visual.update(|_, cx| assert_eq!(first.read(cx).saves, count));
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn validation_reports_overlapping_contexts_and_preserves_scoped_defaults() {
        let app = TestAppContext::single();
        app.update(|cx| {
            gpui_component::init(cx);
            ensure(cx);
            assert!(command_ids(cx).contains(&"editor.rename_symbol"));
            for id in [
                "editor.add_cursor_above",
                "editor.add_cursor_below",
                "editor.select_next_occurrence",
                "editor.skip_next_occurrence",
                "editor.select_all_occurrences",
                "editor.add_cursors_to_line_ends",
                "editor.undo_cursor",
                "editor.redo_cursor",
                "editor.select_all_search_matches",
            ] {
                assert!(command_ids(cx).contains(&id), "missing command {id}");
            }
            let config = |entries: &[(&str, &[&str])]| {
                entries
                    .iter()
                    .map(|(id, keys)| {
                        (
                            (*id).to_owned(),
                            keys.iter().map(|key| (*key).to_owned()).collect(),
                        )
                    })
                    .collect::<Overrides>()
            };
            validate(
                &config(&[
                    ("file.next_tab", &["f9"]),
                    ("terminal.next_tab", &["f9"]),
                    ("future.command", &["future key syntax"]),
                ]),
                cx,
            )
            .unwrap();
            for entries in [
                vec![("file.save", &["f9"][..]), ("app.quit", &["f9"])],
                vec![("file.save", &["ctrl-k ctrl-s"])],
                vec![("file.save", &["f9", "F9"])],
                vec![("terminal.paste", &["ctrl-c"])],
                vec![("terminal.copy", &["ctrl-d"])],
                vec![("terminal.find", &["ctrl-f"])],
            ] {
                assert!(validate(&config(&entries), cx).is_err(), "{entries:?}");
            }
            validate(
                &config(&[
                    ("editor.rename_symbol", &["f2", "f9"]),
                    ("git.submit_history_edit", &["ctrl-enter", "f10"]),
                    ("editor.toggle_inlay_hints", &["alt-shift-h"]),
                ]),
                cx,
            )
            .unwrap();
        });
    }

    #[::core::prelude::v1::test]
    fn unassigned_toggle_commands_and_go_to_line_register_and_accept_overrides() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        let mut file = ConfigFile::load(Some(path.clone()));
        let app = TestAppContext::single();
        app.update(|cx| {
            gpui_component::init(cx);
            initialize(&file, cx);
            for id in [
                "editor.go_to_line",
                "editor.toggle_inlay_hints",
                "editor.toggle_line_numbers",
                "editor.toggle_whitespace",
                "editor.toggle_language_wrap",
            ] {
                assert!(command_ids(cx).contains(&id), "missing command {id}");
            }
            assert!(!configured_keys("editor.go_to_line", cx).is_empty());
            for id in [
                "editor.toggle_inlay_hints",
                "editor.toggle_line_numbers",
                "editor.toggle_whitespace",
                "editor.toggle_language_wrap",
            ] {
                assert!(
                    configured_keys(id, cx).is_empty(),
                    "{id} must default unassigned"
                );
            }
        });

        std::fs::write(
            &path,
            "[keyboard.shortcuts]\n\"editor.toggle_inlay_hints\" = [\"f9\"]\n",
        )?;
        file.reload()?;
        app.update(|cx| {
            reload(&file, cx);
            assert!(error(cx).is_none());
            assert_eq!(
                display("editor.toggle_inlay_hints", cx).as_deref(),
                Some("F9")
            );
        });
        Ok(())
    }
}
