use std::{ops::Range, rc::Rc, sync::LazyLock, time::Duration};

use gpui::{App, ClipboardItem, Context, Entity, Keystroke, Modifiers, Window, point, px};
use gpui_component::{
    ActiveTheme as _,
    input::{
        self, EditorState, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Rope,
        RopeExt as _,
    },
};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

use super::{Workspace, plain_key};

mod block;
mod edits;
mod motion;
mod surround;

use block::{Block, Row};
use edits::{BlockEditRequest, OperateRequest};
use motion::{
    clip_to_char, count_prefix, first_non_blank, last_row, line, line_end, motion, move_cursor,
    next, parse_target, previous, row_boundary, selection_motion, selection_range,
    text_object_expanding,
};
use surround::{SurroundSpec, SurroundTarget};

/// Parameters for applying a Vim `*`, `#`, or visual-mode search query.
struct SearchQueryRequest {
    word: String,
    whole_word: bool,
    previous: bool,
    origin: usize,
    jump_from: usize,
    count: usize,
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Debug)]
pub(in crate::workspace) enum Mode {
    #[default]
    Normal,
    Insert,
    Replace,
    Visual,
    VisualLine,
    VisualBlock,
}

impl Mode {
    pub(super) const ALL: [Self; 6] = [
        Self::Normal,
        Self::Insert,
        Self::Replace,
        Self::Visual,
        Self::VisualLine,
        Self::VisualBlock,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Replace => "REPLACE",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
            Self::VisualBlock => "V-BLOCK",
        }
    }

    pub(in crate::workspace) fn visual(self) -> bool {
        matches!(self, Self::Visual | Self::VisualLine | Self::VisualBlock)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ExLineAddress {
    Line(usize),
    Current,
    Last,
    VisualStart,
    VisualEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ExLineRange {
    All,
    Single(ExLineAddress),
    Span(ExLineAddress, ExLineAddress),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum SetOptionOp {
    FileTypeSet(String),
    FileTypeQuery,
    Wrap(Option<bool>),
    WrapQuery,
    LineNumbers(Option<bool>),
    LineNumbersQuery,
    TabStopSet(usize),
    TabStopQuery,
    ShiftWidthSet(usize),
    ShiftWidthQuery,
    ExpandTab(Option<bool>),
    ExpandTabQuery,
    InvalidOptionValue(String),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum Action {
    Handled,
    Comment,
    Definition,
    References,
    Find(bool),
    Close,
    ClosePrevious,
    ForceClose,
    Save,
    SaveForce,
    SaveAs {
        path: String,
        force: bool,
        saveas: bool,
    },
    SaveAndClose,
    SaveAndCloseForce,
    SaveAll,
    CloseAll,
    ForceCloseAll,
    SaveAndCloseAll,
    Tab(bool),
    Hunk(bool),
    FileInfo,
    RenameFile(String),
    Edit {
        path: Option<String>,
        force: bool,
    },
    EditNew,
    SetOption(Vec<SetOptionOp>),
    SetFileType {
        language: String,
        force: bool,
    },
    Retab {
        range: Option<ExLineRange>,
        bang: bool,
        tab_size: Option<usize>,
    },
    CommandError(String),
    UnknownCommand(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExAction {
    Workspace(Action),
    GoToLine(Option<usize>),
    ClearSearch,
    Substitute(SubstituteCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubstituteCommand {
    pub all_lines: bool,
    pub pattern: String,
    pub replacement: String,
    pub global: bool,
    pub case_insensitive: Option<bool>,
}

pub(super) fn parse_ex_command(raw: &str) -> ExAction {
    let cmd = raw.strip_prefix(':').unwrap_or(raw).trim();
    if cmd.is_empty() {
        return ExAction::Workspace(Action::Handled);
    }
    if cmd == "$" {
        return ExAction::GoToLine(None);
    }
    if cmd.bytes().all(|b| b.is_ascii_digit())
        && let Ok(line_num) = cmd.parse::<usize>()
    {
        return ExAction::GoToLine(Some(line_num));
    }
    if let Some(sub) = parse_substitute(cmd) {
        return ExAction::Substitute(sub);
    }

    let Some((range, after_range)) = parse_ex_range(cmd) else {
        return ExAction::Workspace(Action::UnknownCommand(cmd.to_owned()));
    };
    let (head, raw_arg) = match after_range.find(char::is_whitespace) {
        Some(idx) => (&after_range[..idx], after_range[idx..].trim_start()),
        None => (after_range, ""),
    };
    let (name, force) = match head.strip_suffix('!') {
        Some(name) => (name, true),
        None => (head, false),
    };
    let arg = parse_ex_arg(raw_arg);

    if range.is_none()
        && !force
        && arg.is_none()
        && let Some(value) = name
            .strip_prefix("ft=")
            .or_else(|| name.strip_prefix("filetype="))
    {
        return ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeSet(
            value.to_owned(),
        )]));
    }

    match (range, name, force, arg) {
        (range, "ret" | "retab", bang, arg) => match parse_retab_tab_size(arg) {
            Ok(tab_size) => ExAction::Workspace(Action::Retab {
                range,
                bang,
                tab_size,
            }),
            Err(msg) => ExAction::Workspace(Action::CommandError(msg)),
        },
        (None, "noh" | "nohl" | "nohlsearch", false, None) => ExAction::ClearSearch,
        (None, "f" | "fi" | "fil" | "file", _, None) => ExAction::Workspace(Action::FileInfo),
        (None, "f" | "fi" | "fil" | "file", _, Some(path)) => {
            ExAction::Workspace(Action::RenameFile(path))
        }
        (None, "w" | "write", false, None) => ExAction::Workspace(Action::Save),
        (None, "w" | "write", true, None) => ExAction::Workspace(Action::SaveForce),
        (None, "w" | "write", force, Some(path)) => ExAction::Workspace(Action::SaveAs {
            path,
            force,
            saveas: false,
        }),
        (None, "sav" | "saveas", force, Some(path)) => ExAction::Workspace(Action::SaveAs {
            path,
            force,
            saveas: true,
        }),
        (None, "sav" | "saveas", _, None) => {
            ExAction::Workspace(Action::UnknownCommand(cmd.to_owned()))
        }
        (None, "wq" | "x" | "xit", false, None) => ExAction::Workspace(Action::SaveAndClose),
        (None, "wq" | "x" | "xit", true, None) => ExAction::Workspace(Action::SaveAndCloseForce),
        (None, "wa" | "wall", false, None) => ExAction::Workspace(Action::SaveAll),
        (None, "q" | "quit", false, None) => ExAction::Workspace(Action::Close),
        (None, "q" | "quit", true, None) => ExAction::Workspace(Action::ForceClose),
        (None, "qa" | "qall", false, None) => ExAction::Workspace(Action::CloseAll),
        (None, "qa" | "qall", true, None) => ExAction::Workspace(Action::ForceCloseAll),
        (None, "wqa" | "xa" | "wqall" | "xall", false, None) => {
            ExAction::Workspace(Action::SaveAndCloseAll)
        }
        (None, "bd" | "bdelete", false, None) => ExAction::Workspace(Action::Close),
        (None, "bd" | "bdelete", true, None) => ExAction::Workspace(Action::ForceClose),
        (None, "bn" | "bnext", false, None) => ExAction::Workspace(Action::Tab(true)),
        (None, "bp" | "bprev" | "bprevious", false, None) => {
            ExAction::Workspace(Action::Tab(false))
        }
        (None, "e" | "edit", force, path) => ExAction::Workspace(Action::Edit { path, force }),
        (None, "ene" | "enew", false, None) => ExAction::Workspace(Action::EditNew),
        (None, "tabe" | "tabedit" | "tabnew", _, None) => ExAction::Workspace(Action::EditNew),
        (None, "tabe" | "tabedit" | "tabnew", force, Some(path)) => {
            ExAction::Workspace(Action::Edit {
                path: Some(path),
                force,
            })
        }
        (None, "ft?" | "filetype?", false, None) | (None, "ft" | "filetype", false, None) => {
            ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeQuery]))
        }
        (None, "ft=" | "filetype=", false, Some(arg)) => ExAction::Workspace(Action::SetOption(
            vec![SetOptionOp::FileTypeSet(arg.trim().to_owned())],
        )),
        (None, "ft" | "filetype", _, Some(arg)) => {
            let trimmed = arg.trim();
            if trimmed == "?" {
                ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeQuery]))
            } else {
                let value = trimmed.strip_prefix('=').unwrap_or(trimmed).trim();
                ExAction::Workspace(Action::SetOption(vec![SetOptionOp::FileTypeSet(
                    value.to_owned(),
                )]))
            }
        }
        (None, "setf" | "setfiletype", force, opt_arg) => {
            ExAction::Workspace(Action::SetFileType {
                language: opt_arg.unwrap_or_default(),
                force,
            })
        }
        (None, "se" | "set" | "setl" | "setlocal", false, _) => {
            ExAction::Workspace(Action::SetOption(parse_set_options(raw_arg)))
        }
        _ => ExAction::Workspace(Action::UnknownCommand(cmd.to_owned())),
    }
}

fn parse_ex_address(input: &str) -> Option<(ExLineAddress, &str)> {
    if let Some(rest) = input.strip_prefix("'<") {
        return Some((ExLineAddress::VisualStart, rest));
    }
    if let Some(rest) = input.strip_prefix("'>") {
        return Some((ExLineAddress::VisualEnd, rest));
    }
    if let Some(rest) = input.strip_prefix('.') {
        return Some((ExLineAddress::Current, rest));
    }
    if let Some(rest) = input.strip_prefix('$') {
        return Some((ExLineAddress::Last, rest));
    }
    let digits = input
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits > 0 {
        let num = input[..digits].parse::<usize>().ok()?;
        return Some((ExLineAddress::Line(num), &input[digits..]));
    }
    None
}

fn parse_ex_range(cmd: &str) -> Option<(Option<ExLineRange>, &str)> {
    if let Some(rest) = cmd.strip_prefix('%') {
        return Some((Some(ExLineRange::All), rest.trim_start()));
    }
    let Some((first, after_first)) = parse_ex_address(cmd) else {
        return Some((None, cmd));
    };
    let after_ws = after_first.trim_start();
    if let Some(after_comma) = after_ws.strip_prefix(',') {
        let (second, after_second) = parse_ex_address(after_comma.trim_start())?;
        return Some((
            Some(ExLineRange::Span(first, second)),
            after_second.trim_start(),
        ));
    }
    Some((Some(ExLineRange::Single(first)), after_ws))
}

fn parse_retab_tab_size(arg: Option<String>) -> Result<Option<usize>, String> {
    let Some(raw) = arg else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.split_whitespace().count() > 1 {
        return Err(format!("E488: Trailing characters: {trimmed}"));
    }
    let Ok(size) = trimmed.parse::<usize>() else {
        return Err(format!("E474: Invalid argument: {trimmed}"));
    };
    let range = crate::config::EDITOR_TAB_SIZE_RANGE;
    if !range.contains(&size) {
        return Err(format!(
            "E487: Argument must be between {} and {}: {trimmed}",
            range.start(),
            range.end()
        ));
    }
    Ok(Some(size))
}

fn parse_ex_arg(raw_arg: &str) -> Option<String> {
    if raw_arg.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw_arg.len());
    let mut chars = raw_arg.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(' ') => out.push(' '),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == out.len() {
        Some(out)
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_tab_size_option(token: &str, value: &str) -> Result<usize, String> {
    let Ok(n) = value.parse::<usize>() else {
        return Err(format!("E521: Number required after =: {token}"));
    };
    let range = crate::config::EDITOR_TAB_SIZE_RANGE;
    if !range.contains(&n) {
        return Err(format!(
            "E487: Argument must be between {} and {}: {token}",
            range.start(),
            range.end()
        ));
    }
    Ok(n)
}

fn parse_set_options(raw_arg: &str) -> Vec<SetOptionOp> {
    raw_arg
        .split_whitespace()
        .map(|token| {
            if let Some(value) = token
                .strip_prefix("ft=")
                .or_else(|| token.strip_prefix("filetype="))
                .or_else(|| token.strip_prefix("ft:"))
                .or_else(|| token.strip_prefix("filetype:"))
            {
                SetOptionOp::FileTypeSet(value.to_owned())
            } else if matches!(token, "ft?" | "filetype?") {
                SetOptionOp::FileTypeQuery
            } else if let Some(value) = token
                .strip_prefix("ts=")
                .or_else(|| token.strip_prefix("tabstop="))
                .or_else(|| token.strip_prefix("ts:"))
                .or_else(|| token.strip_prefix("tabstop:"))
            {
                match parse_tab_size_option(token, value) {
                    Ok(n) => SetOptionOp::TabStopSet(n),
                    Err(msg) => SetOptionOp::InvalidOptionValue(msg),
                }
            } else if let Some(value) = token
                .strip_prefix("sw=")
                .or_else(|| token.strip_prefix("shiftwidth="))
                .or_else(|| token.strip_prefix("sw:"))
                .or_else(|| token.strip_prefix("shiftwidth:"))
            {
                match parse_tab_size_option(token, value) {
                    Ok(n) => SetOptionOp::ShiftWidthSet(n),
                    Err(msg) => SetOptionOp::InvalidOptionValue(msg),
                }
            } else {
                match token {
                    "wrap" => SetOptionOp::Wrap(Some(true)),
                    "nowrap" => SetOptionOp::Wrap(Some(false)),
                    "wrap!" | "invwrap" => SetOptionOp::Wrap(None),
                    "wrap?" => SetOptionOp::WrapQuery,
                    "nu" | "number" => SetOptionOp::LineNumbers(Some(true)),
                    "nonu" | "nonumber" => SetOptionOp::LineNumbers(Some(false)),
                    "nu!" | "number!" | "invnu" | "invnumber" => SetOptionOp::LineNumbers(None),
                    "nu?" | "number?" => SetOptionOp::LineNumbersQuery,
                    "ts" | "tabstop" | "ts?" | "tabstop?" => SetOptionOp::TabStopQuery,
                    "sw" | "shiftwidth" | "sw?" | "shiftwidth?" => SetOptionOp::ShiftWidthQuery,
                    "et" | "expandtab" => SetOptionOp::ExpandTab(Some(true)),
                    "noet" | "noexpandtab" => SetOptionOp::ExpandTab(Some(false)),
                    "et!" | "expandtab!" | "invet" | "invexpandtab" => SetOptionOp::ExpandTab(None),
                    "et?" | "expandtab?" => SetOptionOp::ExpandTabQuery,
                    _ => SetOptionOp::Unknown(token.to_owned()),
                }
            }
        })
        .collect()
}

fn parse_substitute(cmd: &str) -> Option<SubstituteCommand> {
    let (all_lines, rest) = if let Some(rest) = cmd.strip_prefix('%') {
        (true, rest)
    } else {
        (false, cmd)
    };
    let rest = rest
        .strip_prefix("substitute")
        .or_else(|| rest.strip_prefix('s'))?;
    let delim = rest.chars().next()?;
    if delim.is_ascii_alphanumeric() || delim.is_whitespace() {
        return None;
    }
    let after = &rest[delim.len_utf8()..];
    let mut parts = Vec::with_capacity(3);
    let mut current = String::new();
    let mut escaped = false;
    for ch in after.chars() {
        if escaped {
            if ch != delim {
                current.push('\\');
            }
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == delim && parts.len() < 2 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    if parts.len() < 2 {
        return None;
    }
    let pattern = parts[0].clone();
    let replacement = parts[1].clone();
    let flags = parts.get(2).map_or("", String::as_str);
    let mut global = false;
    let mut case_insensitive = None;
    for flag in flags.chars() {
        match flag {
            'g' => global = true,
            'i' => case_insensitive = Some(true),
            'I' => case_insensitive = Some(false),
            ' ' => {}
            _ => return None,
        }
    }
    Some(SubstituteCommand {
        all_lines,
        pattern,
        replacement,
        global,
        case_insensitive,
    })
}

#[cfg(test)]
pub(super) fn advance_file_command(
    pending: &mut String,
    stroke: &Keystroke,
    key: Option<char>,
) -> Option<Action> {
    match stroke.key.as_str() {
        "enter" => {
            let raw = std::mem::take(pending);
            return Some(match parse_ex_command(&raw) {
                ExAction::Workspace(action) => action,
                _ => Action::Handled,
            });
        }
        "backspace" => {
            pending.pop();
        }
        _ => {
            if let Some(key) = key
                && pending.len() < 256
            {
                pending.push(key);
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
enum Target {
    Key(char),
    FirstLine,
    LastNonBlank,
    BackwardWordEnd(bool),
    Lines,
    Find(char, char, bool),
    ChangeWord(bool),
    PercentLine,
    Selection(SelectionShape),
    Object(char, bool),
    Unmatched {
        open: char,
        close: char,
        forward: bool,
    },
    Mark {
        name: char,
        linewise: bool,
    },
    SearchMatch {
        backward: bool,
    },
}

#[derive(Clone, Copy)]
enum SelectionShape {
    Lines(usize),
    Characters(usize),
    Multiline { rows: usize, last_column: usize },
}

#[derive(Clone, Copy)]
struct Motion {
    target: Target,
    count: usize,
    explicit: bool,
}

#[derive(Clone, Copy)]
enum Operator {
    Delete,
    Change,
    Yank,
    IndentRight,
    IndentLeft,
    Comment,
    Case(CaseOp),
}

#[derive(Clone, Copy)]
enum CaseOp {
    Lower,
    Upper,
    Toggle,
}

#[derive(Clone, Copy)]
enum CaseTarget {
    Motion(Motion),
    Block(block::Shape),
}

#[derive(Clone)]
pub(super) enum Register {
    Characters(String),
    Lines(String),
    Block(Vec<String>, Option<usize>),
}

#[derive(Default)]
struct Registers {
    unnamed: Option<Register>,
    yank: Option<Register>,
    named: [Option<Register>; 26],
}

#[derive(Clone)]
enum Change {
    Delete(Motion, Option<char>),
    Indent(Indent),
    Insert {
        key: char,
        motion: Option<Motion>,
        count: usize,
        input: InsertReplay,
    },
    ReplaceMode {
        count: usize,
        text: String,
    },
    Put(Register, bool, usize, bool),
    IndentedPut(Register, bool, usize),
    VisualPut(Register, SelectionShape),
    BlockPut(Register, block::Shape, usize),
    BlockEdit {
        shape: block::Shape,
        key: char,
        text: String,
    },
    BlockReplace(block::Shape, char),
    Join(usize, bool),
    Replace(char, Motion),
    ToggleCase(usize),
    Case(CaseOp, CaseTarget),
    Comment(Motion),
    Increment {
        delta: i64,
        shape: Option<(SelectionShape, bool)>,
        progressive: bool,
    },
    Surround(SurroundEdit),
}

#[derive(Clone)]
enum InsertReplay {
    Text(String),
    Steps(Vec<InsertStep>),
}

#[derive(Clone)]
enum InsertStep {
    Edit {
        range: Range<isize>,
        value: String,
        selection: Range<isize>,
        reversed: bool,
    },
    Newline {
        shift: bool,
    },
}

#[derive(Clone)]
enum MacroStep {
    Key(Keystroke),
    Insert(InsertReplay),
}

#[derive(Clone, Copy)]
enum IndentTarget {
    Motion(Motion),
    Block(block::Shape),
}

#[derive(Clone, Copy)]
struct Indent {
    target: IndentTarget,
    right: bool,
    levels: usize,
}

#[derive(Clone)]
enum SurroundEdit {
    Add {
        motion: Motion,
        spec: SurroundSpec,
        visual_lines: bool,
        multiline: bool,
    },
    Existing {
        from: SurroundTarget,
        to: Option<SurroundSpec>,
        count: usize,
        multiline: bool,
    },
    Block {
        shape: block::Shape,
        spec: SurroundSpec,
    },
}

enum PendingSurround {
    Add {
        motion: Motion,
        multiline: bool,
    },
    Change {
        from: SurroundTarget,
        count: usize,
        multiline: bool,
    },
}

enum TagTargetKind {
    Add {
        motion: Motion,
        visual_lines: bool,
        multiline: bool,
    },
    Existing {
        from: SurroundTarget,
        count: usize,
        multiline: bool,
    },
    Block(block::Shape),
}

struct PendingTag {
    kind: TagTargetKind,
    preserve_attrs: bool,
    prefix_display: String,
    input: String,
}

struct InsertSession {
    baseline: Rope,
    start: usize,
    revision: u64,
    key: char,
    motion: Option<Motion>,
    count: usize,
    block: Option<(Block, block::Insertion)>,
    newlines: Option<InsertRecording>,
}

struct InsertRecording {
    steps: Vec<InsertStep>,
    baseline: Rope,
    start: usize,
    revision: u64,
}

struct ReplaceSession {
    count: usize,
    entered: String,
    overwritten: Vec<Option<String>>,
}

#[derive(Clone, Copy)]
struct LastVisual {
    mode: Mode,
    start: usize,
    end: usize,
    reversed: bool,
    block_columns: Option<(usize, usize)>,
    block_end: bool,
}

#[derive(Default)]
pub(in crate::workspace) struct Source {
    mode: Mode,
    pending: String,
    pending_register: Option<char>,
    awaiting_register: bool,
    awaiting_mark: bool,
    awaiting_macro_record: bool,
    awaiting_macro_play: bool,
    insert_register_pending: bool,
    oneshot_normal: bool,
    pending_surround: Option<PendingSurround>,
    pending_tag: Option<PendingTag>,
    ex_visual: Option<(usize, usize)>,
    selection: Option<(usize, usize)>,
    block_columns: Option<(usize, usize)>,
    block_end: bool,
    goal_column: Option<usize>,
    page_inset: Option<gpui::Pixels>,
    page_count: Option<usize>,
    last_find: Option<(char, char)>,
    last_change: Option<Change>,
    search_backward: bool,
    registers: Registers,
    marks: [Option<usize>; 26],
    positions_revision: Option<u64>,
    last_jump: Option<usize>,
    last_insert: Option<usize>,
    last_change_pos: Option<usize>,
    last_change_span: Option<(usize, usize)>,
    last_visual: Option<LastVisual>,
    pending_jump: Option<usize>,
    macros: [Vec<MacroStep>; 26],
    recording_macro: Option<(char, Vec<MacroStep>)>,
    last_macro: Option<char>,
    replaying_macro: usize,
    pending_macro_queue: Vec<(Vec<MacroStep>, usize)>,
    insert: Option<InsertSession>,
    replace: Option<ReplaceSession>,
    edit_guard: Option<EditGuard>,
    yank_highlight: Option<RangeDecorationCollection>,
}

pub(in crate::workspace) type EditGuard = Rc<dyn Fn(&[Range<usize>], &App) -> bool>;

const LINEWISE: &str = "stroll.vim.linewise";
const BLOCKWISE: &str = "stroll.vim.blockwise:";
const MAX_MACRO_DEPTH: usize = 64;

pub(in crate::workspace) struct Find {
    editor: Entity<EditorState>,
    origin: usize,
    query: String,
    case_insensitive: bool,
    options: gpui_base::input::SearchOptions,
    backward: bool,
}

fn is_valid_register(key: char) -> bool {
    matches!(
        key,
        '"' | '_' | '0' | 'a'..='z' | 'A'..='Z' | '+' | '*'
    )
}

fn ctrl_bracket(stroke: &Keystroke) -> bool {
    stroke.modifiers
        == (Modifiers {
            control: true,
            ..Modifiers::default()
        })
        && matches!(stroke.key.as_str(), "[" | "bracketleft")
}

impl Source {
    pub(in crate::workspace) fn mode(&self) -> Mode {
        self.mode
    }

    pub(in crate::workspace) fn caret_offset(&self, editor: &EditorState) -> usize {
        self.selection
            .filter(|_| self.mode.visual())
            .map_or_else(|| editor.cursor(), |(_, head)| head)
    }

    pub(in crate::workspace) fn pending(&self) -> &str {
        &self.pending
    }

    pub(in crate::workspace) fn accepts_leader(&self) -> bool {
        !matches!(self.mode, Mode::Insert | Mode::Replace)
            && self.pending.is_empty()
            && self.pending_surround.is_none()
            && self.pending_tag.is_none()
            && !self.awaiting_register
            && !self.awaiting_mark
            && !self.awaiting_macro_record
            && !self.awaiting_macro_play
    }

    pub(in crate::workspace) fn take_recorded_jump(&mut self) -> Option<usize> {
        self.pending_jump.take()
    }

    pub(in crate::workspace) fn wants_insert_key(&self, stroke: &Keystroke) -> bool {
        if self.mode != Mode::Insert {
            return false;
        }
        if self.insert_register_pending {
            return plain_key(stroke).is_some();
        }
        insert_enter(stroke)
            || stroke.modifiers
                == (Modifiers {
                    control: true,
                    ..Modifiers::default()
                })
                && matches!(stroke.key.as_str(), "w" | "u" | "h" | "t" | "d" | "o" | "r")
    }

    pub(in crate::workspace) fn clear_pending(&mut self) -> bool {
        self.pending_surround = None;
        self.pending_tag = None;
        self.pending_register = None;
        self.awaiting_register = false;
        self.awaiting_mark = false;
        self.awaiting_macro_record = false;
        self.awaiting_macro_play = false;
        self.insert_register_pending = false;
        self.ex_visual = None;
        !std::mem::take(&mut self.pending).is_empty()
    }

    pub(in crate::workspace) fn set_edit_guard(&mut self, guard: EditGuard) {
        self.edit_guard = Some(guard);
    }

    fn allows_edit(&self, ranges: &[Range<usize>], cx: &App) -> bool {
        self.edit_guard
            .as_ref()
            .is_none_or(|guard| guard(ranges, cx))
    }

    fn note_jump(&mut self, before: usize, after: usize) {
        if before != after {
            self.last_jump = Some(before);
            self.pending_jump = Some(before);
        }
    }

    fn highlight_yank(
        &mut self,
        editor: &mut EditorState,
        ranges: impl IntoIterator<Item = Range<usize>>,
        cx: &mut Context<EditorState>,
    ) {
        let color = cx.theme().accent.opacity(0.30);
        let decorations = ranges
            .into_iter()
            .filter(|range| !range.is_empty())
            .map(|range| {
                RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        let highlight = editor.create_range_decorations_collection(decorations, cx);
        if let Some(previous) = self.yank_highlight.replace(highlight.clone()) {
            cx.defer(move |cx| previous.dispose(cx));
        }
        let timer = cx.background_executor().timer(Duration::from_millis(180));
        cx.spawn(async move |_, cx| {
            timer.await;
            cx.update(|cx| highlight.dispose(cx));
        })
        .detach();
    }

    #[cfg(test)]
    pub(super) fn yank_highlight_ranges(&self, cx: &App) -> Vec<Range<usize>> {
        self.yank_highlight
            .as_ref()
            .map_or_else(Vec::new, |highlight| highlight.get_ranges(cx))
    }

    pub(in crate::workspace) fn reset(&mut self, state: &Entity<EditorState>, cx: &mut App) {
        if let Some(highlight) = self.yank_highlight.take() {
            highlight.dispose(cx);
        }
        state.update(cx, |editor, cx| {
            if self.insert.take().is_some() || self.replace.take().is_some() {
                editor.end_edit_transaction();
                cx.notify();
            }
            self.mode = Mode::Normal;
            self.oneshot_normal = false;
            self.recording_macro = None;
            self.clear_selection();
            self.clear_pending();
            self.goal_column = None;
            self.page_inset = None;
            self.page_count = None;
            editor.set_modal_editing(false, cx);
        });
    }

    fn clear_selection(&mut self) {
        self.selection = None;
        self.block_columns = None;
        self.block_end = false;
    }

    pub(in crate::workspace) fn escape(
        &mut self,
        state: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let had_pending = !self.accepts_leader();
        let was_active_mode = self.mode != Mode::Normal || had_pending;
        let result = self.escape_inner(state, window, cx);
        if result
            && was_active_mode
            && self.replaying_macro == 0
            && let Some((_, keys)) = &mut self.recording_macro
        {
            keys.push(MacroStep::Key(Keystroke::parse("escape").unwrap()));
        }
        result
    }

    fn escape_inner(
        &mut self,
        state: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.clear_pending() {
            return true;
        }
        if self.mode == Mode::Normal {
            if self.oneshot_normal {
                self.oneshot_normal = false;
            }
            if state.read(cx).search_session().is_active() {
                state.update(cx, |editor, cx| editor.close_search(cx));
                return true;
            }
            return false;
        }
        self.oneshot_normal = false;
        state.update(cx, |editor, cx| {
            self.positions_revision
                .get_or_insert(editor.document_revision());
            let finish_edit = matches!(self.mode, Mode::Insert | Mode::Replace);
            let head = if self.mode == Mode::Insert {
                let head = self.finish_insert(editor, window, cx);
                head
            } else if self.mode == Mode::Replace {
                self.finish_replace(editor, window, cx)
            } else {
                self.remember_visual(editor.text());
                self.selection.map_or(editor.cursor(), |(_, head)| head)
            };
            self.mode = Mode::Normal;
            self.clear_selection();
            self.goal_column = None;
            self.page_inset = None;
            editor.set_modal_editing(true, cx);
            move_cursor(editor, head, cx);
            if finish_edit {
                editor.end_edit_transaction();
            }
        });
        true
    }

    pub(in crate::workspace) fn key_down(
        &mut self,
        state: &Entity<EditorState>,
        locked: bool,
        stroke: &Keystroke,
        soft_wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Action> {
        let editor = state.read(cx);
        self.positions_revision
            .get_or_insert(editor.document_revision());
        if editor.is_composing() {
            return None;
        }
        if (stroke.key.as_str() == "escape" && !stroke.modifiers.modified()) || ctrl_bracket(stroke)
        {
            let _ = self.escape(state, window, cx);
            return Some(Action::Handled);
        }

        let was_oneshot = self.oneshot_normal;
        let record_stroke = self.recording_macro.is_some()
            && self.replaying_macro == 0
            && !stroke.is_modifier_key()
            // The Insert session records text and newlines in edit order.
            && (self.mode != Mode::Insert
                || (stroke.modifiers.control
                    && !stroke.modifiers.shift
                    && !stroke.modifiers.alt
                    && !stroke.modifiers.platform
                    && !stroke.modifiers.function
                    && stroke.key == "o"
                    && !self.insert_register_pending));
        let should_stop_macro = record_stroke
            && self.mode == Mode::Normal
            && self.accepts_leader()
            && plain_key(stroke) == Some('q');

        let result = self.key_down_inner(state, locked, stroke, soft_wrap, window, cx);

        if record_stroke && !should_stop_macro && result.is_some() {
            if let Some((_, keys)) = &mut self.recording_macro {
                keys.push(MacroStep::Key(stroke.clone()));
            }
        }
        if !self.pending_macro_queue.is_empty() && self.replaying_macro < MAX_MACRO_DEPTH {
            let queued = std::mem::take(&mut self.pending_macro_queue);
            self.replaying_macro += 1;
            for (keys, repeat_count) in queued {
                for _ in 0..repeat_count.min(10_000) {
                    for step in &keys {
                        match step {
                            MacroStep::Key(key) => {
                                let _ = self.key_down(state, locked, key, soft_wrap, window, cx);
                            }
                            MacroStep::Insert(input) if !locked && self.mode == Mode::Insert => {
                                state.update(cx, |editor, cx| {
                                    self.replay_insert(editor, input, window, cx);
                                });
                            }
                            MacroStep::Insert(_) => {}
                        }
                    }
                }
            }
            self.replaying_macro -= 1;
        }
        if was_oneshot
            && self.oneshot_normal
            && self.mode == Mode::Normal
            && self.pending.is_empty()
            && self.pending_surround.is_none()
            && self.pending_tag.is_none()
            && !self.awaiting_register
            && !self.awaiting_mark
            && !self.awaiting_macro_record
            && !self.awaiting_macro_play
        {
            self.oneshot_normal = false;
            let at = state.read(cx).cursor();
            let editable = !locked && state.read(cx).is_editable();
            if editable {
                state.update(cx, |editor, cx| {
                    editor.begin_edit_transaction();
                    self.start_insert(editor, at, 'i', None, 1, cx);
                });
            }
        }
        result
    }

    fn key_down_inner(
        &mut self,
        state: &Entity<EditorState>,
        locked: bool,
        stroke: &Keystroke,
        soft_wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Action> {
        let editor = state.read(cx);
        let at = editor.cursor();
        let locked = locked || !self.allows_edit(&[at..at], cx);
        let editable = !locked && editor.is_editable();
        let key = plain_key(stroke);

        if self.pending.starts_with(':') {
            return Some(self.handle_ex_key(state, editable, stroke, key, window, cx));
        }

        if self.pending_tag.is_some() {
            return Some(self.handle_tag_key(state, editable, stroke, key, window, cx));
        }

        if self.mode == Mode::Insert {
            return self.handle_insert_key(state, editable, stroke, key, window, cx);
        }

        if self.mode == Mode::Replace {
            return self.handle_replace_key(state, editable, stroke, key, window, cx);
        }

        let control = stroke.modifiers.control
            && !stroke.modifiers.shift
            && !stroke.modifiers.alt
            && !stroke.modifiers.platform
            && !stroke.modifiers.function;
        let navigation = !stroke.modifiers.modified();
        let (_, pending_rest) = split_count_and_register(&self.pending);

        if control && stroke.key == "g" && pending_rest.is_empty() {
            self.clear_pending();
            return Some(Action::FileInfo);
        }

        if control && matches!(stroke.key.as_str(), "a" | "x") {
            let delta = if stroke.key == "a" { 1i64 } else { -1i64 };
            let (count, rest) = count_prefix(&self.pending);
            let progressive = rest == "g" && self.mode.visual();
            if rest.is_empty() || progressive {
                self.clear_pending();
                if editable {
                    state.update(cx, |editor, cx| {
                        editor.begin_edit_transaction();
                        self.increment_number(editor, delta, count.max(1), progressive, window, cx);
                        editor.end_edit_transaction();
                    });
                }
                return Some(Action::Handled);
            }
        }

        if control && matches!(stroke.key.as_str(), "e" | "y") {
            let (count, rest) = count_prefix(&self.pending);
            if rest.is_empty() {
                self.clear_pending();
                state.update(cx, |editor, cx| {
                    self.scroll_viewport(editor, stroke.key == "e", count.max(1), cx);
                });
                return Some(Action::Handled);
            }
        }

        let (count, pending) = count_prefix(&self.pending);
        let page = match (control, navigation, stroke.key.as_str()) {
            (true, _, "d") => Some((true, true)),
            (true, _, "u") => Some((false, true)),
            (true, _, "f") | (_, true, "pagedown") => Some((true, false)),
            (true, _, "b") | (_, true, "pageup") => Some((false, false)),
            _ => None,
        };
        if let Some((down, half)) = page {
            let explicit = pending.is_empty() && !self.pending.is_empty();
            self.clear_pending();
            state.update(cx, |editor, cx| {
                self.sync_selection(editor);
                let height = editor.line_height().unwrap_or(gpui::px(16.));
                let visible = (editor.input_bounds().size.height / height).max(1.) as usize;
                let rows = if half {
                    if explicit {
                        self.page_count = Some(count);
                    }
                    self.page_count.unwrap_or((visible / 2).max(1))
                } else {
                    visible.saturating_sub(2).max(1).saturating_mul(count)
                };
                if !editor.is_scroll_navigating() {
                    self.page_inset = None;
                }
                let inset = *self
                    .page_inset
                    .get_or_insert_with(|| editor.cursor_viewport_inset().unwrap_or(height));
                if self.mode == Mode::Normal && soft_wrap && editor.line_height().is_some() {
                    let rows = rows.min(isize::MAX as usize) as isize;
                    self.goal_column = None;
                    editor.move_modal_display_rows(if down { rows } else { -rows }, window, cx);
                } else {
                    self.move_head(editor, Target::Key(if down { 'j' } else { 'k' }), rows, cx);
                }
                editor.animate_caret_to_inset(inset, cx);
            });
            return Some(Action::Handled);
        }
        self.page_inset = None;
        if control {
            match stroke.key.as_str() {
                "v" => {
                    self.clear_pending();
                    state.update(cx, |editor, cx| {
                        self.sync_selection(editor);
                        self.toggle_visual(editor, Mode::VisualBlock, cx);
                    });
                }
                "r" if !locked && self.mode == Mode::Normal => {
                    let count = if pending.is_empty() { count } else { 1 };
                    self.clear_pending();
                    for _ in 0..count.min(10_000) {
                        window.dispatch_action(Box::new(input::Redo), cx);
                    }
                }
                _ => return None,
            }
            return Some(Action::Handled);
        }

        let key = key.or_else(|| {
            navigation
                .then(|| match stroke.key.as_str() {
                    "left" | "backspace" => Some('h'),
                    "right" => Some('l'),
                    "up" => Some('k'),
                    "down" => Some('j'),
                    "home" => Some('0'),
                    "end" => Some('$'),
                    "enter" if pending_rest == "r" => Some('\n'),
                    "enter" => Some('+'),
                    "delete" => Some('x'),
                    _ => None,
                })
                .flatten()
        })?;

        if key == 'u' && self.mode == Mode::Normal && pending.is_empty() {
            self.clear_pending();
            if !locked {
                for _ in 0..count.min(10_000) {
                    window.dispatch_action(Box::new(input::Undo), cx);
                }
            }
            return Some(Action::Handled);
        }

        state.update(cx, |editor, cx| {
            editor.begin_edit_transaction();
            let action = self.edit_key(editor, key, editable, soft_wrap, window, cx);
            editor.end_edit_transaction();
            action
        })
    }

    pub(super) fn visual_line_range(&self, editor: &EditorState) -> Option<(usize, usize)> {
        if !self.mode.visual() {
            return None;
        }
        let (anchor, head) = self.selection?;
        let text = editor.text();
        let r1 = text.offset_to_point(anchor.min(head)).row;
        let r2 = text.offset_to_point(anchor.max(head)).row;
        Some((r1, r2))
    }

    pub(super) fn visual_marks_rows(&self, editor: &EditorState) -> Option<(usize, usize)> {
        if let Some(range) = self.visual_line_range(editor) {
            return Some(range);
        }
        let last = self.last_visual?;
        let text = editor.text();
        let start = clip_to_char(text, last.start);
        let end = clip_to_char(text, last.end).max(start);
        let last_char = if last.mode == Mode::Visual && end > start {
            previous(text, end)
        } else {
            end
        };
        let r1 = text.offset_to_point(start).row;
        let r2 = text.offset_to_point(last_char).row;
        Some((r1.min(r2), r1.max(r2)))
    }

    pub(in crate::workspace) fn selection_for_agent(
        &self,
        editor: &EditorState,
    ) -> Option<(u32, u32, String)> {
        if !self.mode.visual() {
            return None;
        }
        let text = editor.text();
        if self.mode == Mode::VisualBlock {
            let span = self.block(editor)?;
            let selected_text = span
                .slices(text, editor.tab_width())
                .map(|slice| slice.selected)
                .collect::<Vec<_>>()
                .join("\n");
            return Some((span.first as u32 + 1, span.last as u32 + 1, selected_text));
        }
        let range = editor.selected_range();
        if range.is_empty() {
            return None;
        }
        let (end_offset, selected_text) = if self.mode == Mode::VisualLine {
            let slice = text.slice(range.start..range.end).to_string();
            let trimmed = slice
                .strip_suffix("\r\n")
                .or_else(|| slice.strip_suffix('\n'));
            if let Some(trimmed) = trimmed {
                (range.start + trimmed.len(), trimmed.to_owned())
            } else {
                (range.end, slice)
            }
        } else {
            let end_pos = text.offset_to_position(range.end);
            let end_offset = if end_pos.character == 0 && range.end > range.start {
                previous(text, range.end)
            } else {
                range.end
            };
            (end_offset, text.slice(range.start..range.end).to_string())
        };
        let start_line = text.offset_to_position(range.start).line + 1;
        let end_line = text.offset_to_position(end_offset).line + 1;
        Some((start_line, end_line, selected_text))
    }

    pub(in crate::workspace) fn exit_visual(&mut self, state: &Entity<EditorState>, cx: &mut App) {
        state.update(cx, |editor, cx| self.exit_visual_mode(editor, cx));
    }

    pub(super) fn exit_visual_mode(
        &mut self,
        editor: &mut EditorState,
        cx: &mut Context<EditorState>,
    ) {
        if self.mode.visual() {
            let head = editor.cursor();
            self.leave_visual(editor, head, cx);
        }
    }

    pub(super) fn execute_ex_action(
        &mut self,
        state: &Entity<EditorState>,
        editable: bool,
        action: ExAction,
        ex_visual: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut App,
    ) -> Action {
        match action {
            ExAction::Workspace(Action::Retab {
                range,
                bang,
                tab_size,
            }) => {
                let range = range.or_else(|| {
                    ex_visual.map(|(r1, r2)| {
                        ExLineRange::Span(ExLineAddress::Line(r1 + 1), ExLineAddress::Line(r2 + 1))
                    })
                });
                Action::Retab {
                    range,
                    bang,
                    tab_size,
                }
            }
            ExAction::Workspace(action) => action,
            ExAction::ClearSearch => {
                state.update(cx, |editor, cx| editor.close_search(cx));
                Action::Handled
            }
            ExAction::GoToLine(line_num) => {
                state.update(cx, |editor, cx| {
                    let before = editor.cursor();
                    let text = editor.text();
                    let row = match line_num {
                        Some(n) => n.saturating_sub(1).min(last_row(text)),
                        None => last_row(text),
                    };
                    let to = first_non_blank(text, text.line_start_offset(row));
                    self.leave_visual(editor, to, cx);
                    self.note_jump(before, editor.cursor());
                });
                Action::Handled
            }
            ExAction::Substitute(sub) => {
                if editable {
                    state.update(cx, |editor, cx| {
                        editor.begin_edit_transaction();
                        self.run_substitute(editor, sub, ex_visual, window, cx);
                        editor.end_edit_transaction();
                    });
                }
                Action::Handled
            }
        }
    }

    fn handle_ex_key(
        &mut self,
        state: &Entity<EditorState>,
        editable: bool,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut App,
    ) -> Action {
        if stroke.key.as_str() == "enter" {
            let raw = std::mem::take(&mut self.pending);
            let ex_visual = self.ex_visual.take();
            return self.execute_ex_action(
                state,
                editable,
                parse_ex_command(&raw),
                ex_visual,
                window,
                cx,
            );
        } else if stroke.key.as_str() == "backspace" {
            self.pending.pop();
            if self.pending.is_empty() {
                self.ex_visual = None;
            }
        } else if let Some(key) = key
            && self.pending.len() < 256
        {
            self.pending.push(key);
        }
        Action::Handled
    }

    fn handle_tag_key(
        &mut self,
        state: &Entity<EditorState>,
        editable: bool,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut App,
    ) -> Action {
        let mut tag = self.pending_tag.take().unwrap();
        let finish = stroke.key.as_str() == "enter"
            || (key == Some('>') && !inside_unclosed_quote(&tag.input));
        if finish {
            self.pending.clear();
            if editable
                && let Some(spec) = SurroundSpec::from_tag_input(&tag.input, tag.preserve_attrs)
            {
                let edit = match tag.kind {
                    TagTargetKind::Add {
                        motion,
                        visual_lines,
                        multiline,
                    } => SurroundEdit::Add {
                        motion,
                        spec,
                        visual_lines,
                        multiline,
                    },
                    TagTargetKind::Existing {
                        from,
                        count,
                        multiline,
                    } => SurroundEdit::Existing {
                        from,
                        to: Some(spec),
                        count,
                        multiline,
                    },
                    TagTargetKind::Block(shape) => SurroundEdit::Block { shape, spec },
                };
                state.update(cx, |editor, cx| {
                    editor.begin_edit_transaction();
                    self.surround(editor, edit, window, cx);
                    editor.end_edit_transaction();
                });
            }
            return Action::Handled;
        }
        if stroke.key.as_str() == "backspace" {
            tag.input.pop();
        } else if let Some(ch) = key
            && tag.input.len() < 64
        {
            tag.input.push(ch);
        }
        self.pending = format!("{}<{}>", tag.prefix_display, tag.input);
        self.pending_tag = Some(tag);
        Action::Handled
    }

    fn handle_insert_key(
        &mut self,
        state: &Entity<EditorState>,
        editable: bool,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Action> {
        if self.insert_register_pending {
            self.insert_register_pending = false;
            if editable
                && let Some(reg_name) = key
                && let Some(reg) = self.read_register(Some(reg_name), window, cx)
            {
                let text = register_as_text(&reg);
                state.update(cx, |editor, cx| {
                    let at = editor.cursor();
                    if self.allows_edit(&[at..at], cx) {
                        editor.edit_ranges(&[(at..at, text.clone())], window, cx);
                        let end = at + text.len();
                        editor.set_selected_range(end..end, cx);
                    }
                });
            }
            return Some(Action::Handled);
        }

        if insert_enter(stroke) && editable {
            state.update(cx, |editor, cx| {
                self.insert_newline(editor, stroke.modifiers.shift, window, cx);
            });
            return Some(Action::Handled);
        }

        let control = stroke.modifiers.control
            && !stroke.modifiers.shift
            && !stroke.modifiers.alt
            && !stroke.modifiers.platform
            && !stroke.modifiers.function;
        if control {
            match stroke.key.as_str() {
                "r" => {
                    self.insert_register_pending = true;
                    return Some(Action::Handled);
                }
                "w" if editable => {
                    state.update(cx, |editor, cx| self.insert_delete_word(editor, window, cx));
                    return Some(Action::Handled);
                }
                "u" if editable => {
                    state.update(cx, |editor, cx| {
                        self.insert_delete_to_line_start(editor, window, cx)
                    });
                    return Some(Action::Handled);
                }
                "h" if editable => {
                    state.update(cx, |editor, cx| {
                        self.insert_delete_char_back(editor, window, cx)
                    });
                    return Some(Action::Handled);
                }
                "t" | "d" if editable => {
                    let right = stroke.key == "t";
                    state.update(cx, |editor, cx| {
                        self.insert_indent_line(editor, right, window, cx)
                    });
                    return Some(Action::Handled);
                }
                "o" => {
                    state.update(cx, |editor, cx| {
                        let head = self.finish_insert(editor, window, cx);
                        self.mode = Mode::Normal;
                        self.oneshot_normal = true;
                        editor.set_modal_editing(true, cx);
                        move_cursor(editor, head, cx);
                        editor.end_edit_transaction();
                    });
                    return Some(Action::Handled);
                }
                _ => {}
            }
        }

        None
    }

    fn handle_replace_key(
        &mut self,
        state: &Entity<EditorState>,
        editable: bool,
        stroke: &Keystroke,
        key: Option<char>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Action> {
        if !editable {
            return Some(Action::Handled);
        }
        if stroke.key.as_str() == "backspace" {
            state.update(cx, |editor, cx| self.replace_backspace(editor, window, cx));
            return Some(Action::Handled);
        }
        let ch = if stroke.key.as_str() == "enter" {
            Some('\n')
        } else {
            key
        };
        if let Some(ch) = ch {
            state.update(cx, |editor, cx| {
                self.replace_type_char(editor, ch, window, cx)
            });
            return Some(Action::Handled);
        }
        None
    }

    pub(in crate::workspace) fn sync_selection(&mut self, editor: &EditorState) -> bool {
        if matches!(self.mode, Mode::Insert | Mode::Replace) || editor.has_modal_selection() {
            return false;
        }
        let selected = editor.selected_range();
        let old_selection = self.selection;
        let before = self.mode;
        self.clear_selection();
        if selected.is_empty() {
            self.mode = Mode::Normal;
        } else {
            let end = previous(editor.text(), selected.end);
            self.selection = Some(if editor.is_selection_reversed() {
                (end, selected.start)
            } else {
                (selected.start, end)
            });
            self.mode = Mode::Visual;
        }
        if self.selection != old_selection || self.mode != before {
            self.goal_column = None;
            return true;
        }
        false
    }

    pub(in crate::workspace) fn adopt_selection(
        &mut self,
        editor: &mut EditorState,
        cx: &mut Context<EditorState>,
    ) {
        if let Some((anchor, head)) = self.selection {
            self.select(editor, anchor, head, cx);
        }
    }

    fn toggle_visual(
        &mut self,
        editor: &mut EditorState,
        mode: Mode,
        cx: &mut Context<EditorState>,
    ) {
        self.goal_column = None;
        let (anchor, head) = self.selection.unwrap_or((editor.cursor(), editor.cursor()));
        if self.mode == mode {
            self.leave_visual(editor, head, cx);
        } else {
            self.mode = mode;
            self.block_end = false;
            self.block_columns = None;
            self.select(editor, anchor, head, cx);
        }
    }

    pub(in crate::workspace) fn locate(
        &mut self,
        editor: &mut EditorState,
        head: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let edit_head = if self.mode == Mode::Insert {
            Some(self.finish_insert(editor, window, cx))
        } else if self.mode == Mode::Replace {
            Some(self.finish_replace(editor, window, cx))
        } else {
            None
        };
        self.oneshot_normal = false;
        self.clear_pending();
        self.page_inset = None;
        self.page_count = None;
        editor.set_modal_editing(true, cx);
        if let Some(edit_head) = edit_head {
            move_cursor(editor, edit_head, cx);
            editor.end_edit_transaction();
        }
        self.leave_visual(editor, head, cx);
    }

    fn remember_visual(&mut self, text: &Rope) {
        if self.mode.visual()
            && let Some((anchor, head)) = self.selection
        {
            let start = clip_to_char(text, anchor.min(head));
            let end = clip_to_char(text, anchor.max(head));
            self.last_visual = Some(LastVisual {
                mode: self.mode,
                start,
                end: if self.mode == Mode::Visual {
                    next(text, end)
                } else {
                    end
                },
                reversed: head < anchor,
                block_columns: self.block_columns,
                block_end: self.block_end,
            });
        }
    }

    fn leave_visual(
        &mut self,
        editor: &mut EditorState,
        head: usize,
        cx: &mut Context<EditorState>,
    ) {
        self.remember_visual(editor.text());
        self.mode = Mode::Normal;
        self.clear_selection();
        self.goal_column = None;
        move_cursor(editor, head, cx);
    }

    fn edit_key(
        &mut self,
        editor: &mut EditorState,
        key: char,
        editable: bool,
        soft_wrap: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> Option<Action> {
        self.sync_selection(editor);
        let prefix = std::mem::take(&mut self.pending);
        let (count, rest) = split_count_and_register(&prefix);
        let count = count.min(100_000);
        let explicit = has_explicit_count(&prefix);
        let handled = Some(Action::Handled);

        if std::mem::take(&mut self.awaiting_register) {
            if is_valid_register(key) {
                self.pending_register = Some(key);
                self.pending = prefix;
                self.pending.push(key);
            } else {
                self.pending_register = None;
            }
            return handled;
        }

        if std::mem::take(&mut self.awaiting_mark) {
            if key.is_ascii_lowercase() {
                let idx = (key as u8 - b'a') as usize;
                self.marks[idx] = Some(editor.cursor());
            }
            return handled;
        }

        if std::mem::take(&mut self.awaiting_macro_record) {
            if key.is_ascii_alphabetic() {
                let lower = key.to_ascii_lowercase();
                if !key.is_ascii_uppercase() {
                    self.macros[(lower as u8 - b'a') as usize].clear();
                }
                self.recording_macro = Some((lower, Vec::new()));
                self.last_macro = Some(lower);
            }
            return handled;
        }

        if std::mem::take(&mut self.awaiting_macro_play) {
            let target = if key == '@' {
                self.last_macro
            } else if key.is_ascii_alphabetic() {
                let lower = key.to_ascii_lowercase();
                self.last_macro = Some(lower);
                Some(lower)
            } else {
                None
            };
            if let Some(reg) = target {
                self.queue_macro(reg, count);
            }
            return handled;
        }

        if let Some(pending) = self.pending_surround.take() {
            match pending {
                PendingSurround::Add { motion, multiline } => {
                    if editable {
                        if matches!(key, 't' | 'T') {
                            self.pending_tag = Some(PendingTag {
                                kind: TagTargetKind::Add {
                                    motion,
                                    visual_lines: false,
                                    multiline,
                                },
                                preserve_attrs: key == 'T',
                                prefix_display: prefix.clone(),
                                input: String::new(),
                            });
                            self.pending = format!("{prefix}<");
                        } else if let Some(spec) = SurroundSpec::from_add_key(key) {
                            self.surround(
                                editor,
                                SurroundEdit::Add {
                                    motion,
                                    spec,
                                    visual_lines: false,
                                    multiline,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                }
                PendingSurround::Change {
                    from,
                    count: surround_count,
                    multiline,
                } => {
                    if editable {
                        if matches!(key, 't' | 'T') {
                            self.pending_tag = Some(PendingTag {
                                kind: TagTargetKind::Existing {
                                    from,
                                    count: surround_count,
                                    multiline,
                                },
                                preserve_attrs: key == 'T',
                                prefix_display: prefix.clone(),
                                input: String::new(),
                            });
                            self.pending = format!("{prefix}<");
                        } else if let Some(spec) = SurroundSpec::from_add_key(key) {
                            self.surround(
                                editor,
                                SurroundEdit::Existing {
                                    from,
                                    to: Some(spec),
                                    count: surround_count,
                                    multiline,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                }
            }
            return handled;
        }

        let reg = self.pending_register;

        match (rest, key) {
            ("r", _) => {
                self.pending_register = None;
                if editable {
                    self.replace_selection_or_count(editor, key, count, window, cx);
                }
                return handled;
            }
            ("S" | "gS", _) if self.mode.visual() => {
                self.pending_register = None;
                let multiline = rest == "gS";
                if editable {
                    if let Some(block) = self.block(editor) {
                        if matches!(key, 't' | 'T') {
                            self.pending_tag = Some(PendingTag {
                                kind: TagTargetKind::Block(block.shape()),
                                preserve_attrs: key == 'T',
                                prefix_display: rest.to_owned(),
                                input: String::new(),
                            });
                            self.pending = format!("{}<", rest);
                        } else if let Some(spec) = SurroundSpec::from_add_key(key) {
                            self.surround(
                                editor,
                                SurroundEdit::Block {
                                    shape: block.shape(),
                                    spec,
                                },
                                window,
                                cx,
                            );
                        }
                    } else {
                        let motion = selection_motion(editor, self.mode);
                        let visual_lines = self.mode == Mode::VisualLine;
                        if matches!(key, 't' | 'T') {
                            self.pending_tag = Some(PendingTag {
                                kind: TagTargetKind::Add {
                                    motion,
                                    visual_lines,
                                    multiline: multiline || visual_lines,
                                },
                                preserve_attrs: key == 'T',
                                prefix_display: rest.to_owned(),
                                input: String::new(),
                            });
                            self.pending = format!("{rest}<");
                        } else if let Some(spec) = SurroundSpec::from_add_key(key) {
                            self.surround(
                                editor,
                                SurroundEdit::Add {
                                    motion,
                                    spec,
                                    visual_lines,
                                    multiline: multiline || visual_lines,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                }
                return handled;
            }
            ("ds", _) => {
                self.pending_register = None;
                if editable && let Some(from) = SurroundTarget::for_key(key) {
                    self.surround(
                        editor,
                        SurroundEdit::Existing {
                            from,
                            to: None,
                            count,
                            multiline: false,
                        },
                        window,
                        cx,
                    );
                }
                return handled;
            }
            ("cs" | "cS", _) => {
                if let Some(from) = SurroundTarget::for_key(key) {
                    let multiline = rest == "cS";
                    self.pending = prefix;
                    self.pending.push(key);
                    self.pending_surround = Some(PendingSurround::Change {
                        from,
                        count,
                        multiline,
                    });
                } else {
                    self.pending_register = None;
                }
                return handled;
            }
            ("z", 't' | 'z' | 'b') => {
                self.pending_register = None;
                if explicit {
                    self.move_head(editor, Target::FirstLine, count, cx);
                }
                let height = editor.line_height().unwrap_or(gpui::px(16.));
                let available = (editor.input_bounds().size.height - height).max(gpui::px(0.));
                let inset = match key {
                    't' => gpui::px(0.),
                    'z' => available / 2.,
                    _ => available,
                };
                editor.animate_caret_to_inset(inset, cx);
                return handled;
            }
            ("", 'v' | 'V') => {
                self.pending_register = None;
                self.toggle_visual(
                    editor,
                    if key == 'v' {
                        Mode::Visual
                    } else {
                        Mode::VisualLine
                    },
                    cx,
                );
                return handled;
            }
            ("", ':') => {
                self.pending_register = None;
                if self.mode.visual()
                    && let Some((anchor, head)) = self.selection
                {
                    let text = editor.text();
                    let r1 = text.offset_to_point(anchor.min(head)).row;
                    let r2 = text.offset_to_point(anchor.max(head)).row;
                    self.ex_visual = Some((r1, r2));
                }
                self.pending.push(':');
                return handled;
            }
            ("", '"') => {
                self.awaiting_register = true;
                self.pending = prefix;
                self.pending.push('"');
                return handled;
            }
            ("", 'm') if !self.mode.visual() => {
                self.pending_register = None;
                self.awaiting_mark = true;
                self.pending = prefix;
                self.pending.push('m');
                return handled;
            }
            ("", 'q') if !self.mode.visual() => {
                self.pending_register = None;
                if let Some((reg_name, keys)) = self.recording_macro.take() {
                    let idx = (reg_name as u8 - b'a') as usize;
                    self.macros[idx].extend(keys);
                } else {
                    self.awaiting_macro_record = true;
                    self.pending = prefix;
                    self.pending.push('q');
                }
                return handled;
            }
            ("", '@') if !self.mode.visual() => {
                self.pending_register = None;
                self.awaiting_macro_play = true;
                self.pending = prefix;
                self.pending.push('@');
                return handled;
            }
            ("", 'K') if !explicit && self.mode == Mode::Normal => {
                self.pending_register = None;
                editor.show_hover_at_caret(window, cx);
                return handled;
            }
            ("", '/' | '?') => {
                self.pending_register = None;
                self.search_backward = key == '?';
                return Some(Action::Find(key == '?'));
            }
            ("", '*' | '#') if self.mode == Mode::Normal => {
                self.pending_register = None;
                self.search_backward = key == '#';
                self.search_word(editor, key == '#', true, count, cx);
                return handled;
            }
            ("", '*' | '#') if self.mode.visual() => {
                self.pending_register = None;
                self.search_backward = key == '#';
                self.search_visual(editor, key == '#', count, cx);
                return handled;
            }
            ("g", '*' | '#') if self.mode == Mode::Normal => {
                self.pending_register = None;
                self.search_backward = key == '#';
                self.search_word(editor, key == '#', false, count, cx);
                return handled;
            }
            ("", 'n' | 'N') => {
                self.pending_register = None;
                let backward = if key == 'N' {
                    !self.search_backward
                } else {
                    self.search_backward
                };
                let before = editor.cursor();
                if let Some(at) = editor.modal_search_match(before, backward, count, cx) {
                    self.jump_head(editor, at, cx);
                    self.note_jump(before, editor.cursor());
                }
                return handled;
            }
            ("", 'H' | 'L') => {
                self.pending_register = None;
                return Some(Action::Tab(key == 'L'));
            }
            ("", 'X') if !self.mode.visual() => {
                self.pending_register = None;
                return Some(Action::ClosePrevious);
            }
            ("", 'R') if !self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    self.start_replace(editor, count, cx);
                }
                return handled;
            }
            ("", 'i' | 'a' | 'I' | 'A' | 'o' | 'O') if !self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    editor.begin_edit_transaction();
                    if let Some(start) = self.insert_point(editor, key, window, cx) {
                        self.start_insert(editor, start, key, None, count, cx);
                    } else {
                        editor.end_edit_transaction();
                    }
                }
                return handled;
            }
            ("", 'o' | 'O') if self.mode.visual() => {
                self.pending_register = None;
                if let Some((anchor, head)) = self.selection {
                    if let Some((left, right)) = self.block_columns {
                        self.block_columns = Some((right, left));
                        if key == 'O' {
                            let row = editor.text().offset_to_point(head).row;
                            let head =
                                Row::new(editor.text(), row, editor.tab_width()).offset(left);
                            self.select(editor, anchor, head, cx);
                            return handled;
                        }
                    }
                    self.select(editor, head, anchor, cx);
                }
                return handled;
            }
            ("", '.') => {
                self.pending_register = None;
                if editable {
                    self.repeat(editor, explicit.then_some(count), window, cx);
                }
                return handled;
            }
            ("", 'p' | 'P') | ("g", 'p' | 'P') => {
                self.pending_register = None;
                let stay_after = rest == "g";
                if editable && let Some(register) = self.read_register(reg, window, cx) {
                    self.put(editor, register, key == 'p', count, stay_after, window, cx);
                }
                return handled;
            }
            ("[" | "]", 'p') => {
                self.pending_register = None;
                if editable && let Some(register) = self.read_register(reg, window, cx) {
                    self.put_indented(editor, register, rest == "]", count, window, cx);
                }
                return handled;
            }
            ("[" | "]", 'd') => {
                self.pending_register = None;
                self.jump_diagnostic(editor, rest == "]", count, cx);
                return handled;
            }
            ("[" | "]", 'c') => {
                self.pending_register = None;
                return Some(Action::Hunk(rest == "]"));
            }
            ("", '~') if self.mode == Mode::Normal => {
                self.pending_register = None;
                if editable {
                    self.toggle_case(editor, count, window, cx);
                }
                return handled;
            }
            ("", 'u' | 'U' | '~') if self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    let op = match key {
                        'u' => CaseOp::Lower,
                        'U' => CaseOp::Upper,
                        _ => CaseOp::Toggle,
                    };
                    self.case_selection(editor, op, window, cx);
                }
                return handled;
            }
            ("g", 'v') if !self.mode.visual() => {
                self.pending_register = None;
                self.restore_last_visual(editor, cx);
                return handled;
            }
            ("g", 'i') if !self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    let pos = self.last_insert.unwrap_or(0).min(editor.text().len());
                    editor.begin_edit_transaction();
                    self.start_insert(editor, pos, 'i', None, count, cx);
                }
                return handled;
            }
            ("g", 'j' | 'k') if self.mode == Mode::Normal => {
                self.pending_register = None;
                let rows = count.min(isize::MAX as usize) as isize;
                self.goal_column = None;
                editor.move_modal_display_rows(if key == 'j' { rows } else { -rows }, window, cx);
                return handled;
            }
            ("g", '0' | '^' | '$') => {
                self.pending_register = None;
                self.move_head(editor, Target::Key(key), count, cx);
                return handled;
            }
            ("g", 'c') if self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    self.comment_selection(editor, window, cx);
                }
                return handled;
            }
            ("", 'd' | 'c' | 's' | 'y' | 'x' | 'X' | 'D' | 'C' | 'Y') if self.mode.visual() => {
                self.pending_register = None;
                let operator = match key {
                    'd' | 'x' | 'X' | 'D' => 'd',
                    'c' | 's' | 'C' => 'c',
                    _ => 'y',
                };
                if editable || operator == 'y' {
                    let span = self.block(editor);
                    if let Some(mut block) = span {
                        if matches!(key, 'D' | 'C') {
                            block.right = None;
                        }
                        self.block_edit(
                            editor,
                            BlockEditRequest {
                                span: block,
                                key: operator,
                                replacement: None,
                                reg,
                            },
                            window,
                            cx,
                        );
                    } else {
                        let linewise = self.mode == Mode::VisualLine || matches!(key, 'Y' | 'X');
                        let range = if linewise && self.mode == Mode::Visual {
                            let text = editor.text();
                            let sel = editor.selected_range();
                            let r1 = text.offset_to_point(sel.start).row;
                            let r2 = text
                                .offset_to_point(previous(text, sel.end).max(sel.start))
                                .row;
                            text.line_start_offset(r1)..row_boundary(text, r2 + 1)
                        } else {
                            editor.selected_range()
                        };
                        let motion = selection_motion(editor, self.mode);
                        self.operate(
                            editor,
                            OperateRequest {
                                operator,
                                range,
                                linewise,
                                motion,
                                reg,
                            },
                            window,
                            cx,
                        );
                    }
                }
                return handled;
            }
            ("", 'I' | 'A') if self.mode == Mode::VisualBlock => {
                self.pending_register = None;
                if editable && let Some(block) = self.block(editor) {
                    self.block_edit(
                        editor,
                        BlockEditRequest {
                            span: block,
                            key,
                            replacement: None,
                            reg,
                        },
                        window,
                        cx,
                    );
                }
                return handled;
            }
            ("", '>' | '<') if self.mode.visual() => {
                self.pending_register = None;
                if editable {
                    self.indent_selection(editor, key == '>', count.max(1), window, cx);
                }
                return handled;
            }
            ("" | "g", 'J') => {
                self.pending_register = None;
                if editable {
                    let count = if self.mode.visual() {
                        let (anchor, head) = self.selection.unwrap();
                        let text = editor.text();
                        text.offset_to_point(anchor)
                            .row
                            .abs_diff(text.offset_to_point(head).row)
                            + 1
                    } else {
                        count
                    };
                    self.join(editor, count.max(2), rest.is_empty(), window, cx);
                }
                return handled;
            }
            ("g", 'd') => {
                self.pending_register = None;
                return Some(Action::Definition);
            }
            ("g", 'r') => {
                self.pending_register = None;
                return Some(Action::References);
            }
            ("g", 't' | 'T') if !self.mode.visual() => {
                self.pending_register = None;
                return Some(Action::Tab(key == 't'));
            }
            ("g", 'c' | 'u' | 'U' | '~') | ("", 'z' | 'r' | '[' | ']' | '\'' | '`') | ("", 'S')
                if key != 'S' || self.mode.visual() =>
            {
                self.pending = prefix;
                self.pending.push(key);
                return handled;
            }
            ("g", 'S') if self.mode.visual() => {
                self.pending = prefix;
                self.pending.push(key);
                return handled;
            }
            ("d" | "c" | "y", 's') | ("c" | "y", 'S') => {
                self.pending = prefix;
                self.pending.push(key);
                return handled;
            }
            _ => {}
        }

        let (operator, tail) = if let Some(tail) = rest.strip_prefix("gc") {
            (Some(Operator::Comment), tail)
        } else if let Some(tail) = rest.strip_prefix("gu") {
            (Some(Operator::Case(CaseOp::Lower)), tail)
        } else if let Some(tail) = rest.strip_prefix("gU") {
            (Some(Operator::Case(CaseOp::Upper)), tail)
        } else if let Some(tail) = rest.strip_prefix("g~") {
            (Some(Operator::Case(CaseOp::Toggle)), tail)
        } else if let Some(tail) = rest.strip_prefix('d') {
            (Some(Operator::Delete), tail)
        } else if let Some(tail) = rest.strip_prefix('c') {
            (Some(Operator::Change), tail)
        } else if let Some(tail) = rest.strip_prefix('y') {
            (Some(Operator::Yank), tail)
        } else if let Some(tail) = rest.strip_prefix('>') {
            (Some(Operator::IndentRight), tail)
        } else if let Some(tail) = rest.strip_prefix('<') {
            (Some(Operator::IndentLeft), tail)
        } else {
            (None, rest)
        };

        let (surround_add, surround_multiline, tail) = if let Some(tail) = rest.strip_prefix("ys") {
            (true, false, tail)
        } else if let Some(tail) = rest.strip_prefix("yS") {
            (true, true, tail)
        } else {
            (false, false, tail)
        };

        let (nested, tail) = count_prefix(tail);
        let count = count.saturating_mul(nested).min(100_000);
        if key.is_ascii_digit()
            && tail.is_empty()
            && (key != '0' || prefix.ends_with(|ch: char| ch.is_ascii_digit()))
        {
            self.pending = prefix;
            if self.pending.len() < 26 {
                self.pending.push(key);
            }
            return handled;
        }

        let doubled = match operator {
            Some(Operator::Delete) => key == 'd',
            Some(Operator::Change) => key == 'c',
            Some(Operator::Yank) => key == 'y',
            Some(Operator::IndentRight) => key == '>',
            Some(Operator::IndentLeft) => key == '<',
            Some(Operator::Comment) => key == 'c',
            Some(Operator::Case(CaseOp::Lower)) => key == 'u',
            Some(Operator::Case(CaseOp::Upper)) => key == 'U',
            Some(Operator::Case(CaseOp::Toggle)) => key == '~',
            None => false,
        };

        let target = if tail.is_empty() && !surround_add && doubled {
            Target::Lines
        } else if tail.is_empty()
            && surround_add
            && ((!surround_multiline && key == 's') || (surround_multiline && key == 'S'))
        {
            Target::Lines
        } else if tail.is_empty()
            && (matches!(
                key,
                'g' | 'f' | 'F' | 't' | 'T' | 'd' | 'c' | 'y' | '>' | '<' | '[' | ']' | '\'' | '`'
            ) || (operator.is_some() || surround_add || self.mode.visual())
                && matches!(key, 'i' | 'a'))
        {
            self.pending = prefix;
            self.pending.push(key);
            return handled;
        } else if tail.is_empty()
            && operator.is_none()
            && !surround_add
            && matches!(key, 'x' | 's' | 'D' | 'C' | 'S' | 'Y')
        {
            self.pending_register = None;
            let (op, target) = match key {
                'x' => ('d', Target::Key('l')),
                's' => ('c', Target::Key('l')),
                'D' => ('d', Target::Key('$')),
                'C' => ('c', Target::Key('$')),
                'S' => ('c', Target::Lines),
                'Y' => ('y', Target::Lines),
                _ => unreachable!(),
            };
            if editable || op == 'y' {
                self.run_operator(
                    editor,
                    op,
                    Motion {
                        target,
                        count,
                        explicit,
                    },
                    reg,
                    window,
                    cx,
                );
            }
            return handled;
        } else {
            let mut keys = tail.to_owned();
            keys.push(key);
            let Some(mut target) = parse_target(&keys, self.last_find) else {
                self.pending_register = None;
                return handled;
            };
            if explicit && matches!(target, Target::Key('%')) {
                target = Target::PercentLine;
            }
            target
        };

        self.pending_register = None;

        if let Target::Find(kind, ch, false) = target {
            self.last_find = Some((kind, ch));
        }

        if surround_add {
            if editable {
                let target = match target {
                    Target::Key('w') => Target::ChangeWord(false),
                    Target::Key('W') => Target::ChangeWord(true),
                    other => other,
                };
                self.pending = prefix;
                self.pending.push(key);
                self.pending_surround = Some(PendingSurround::Add {
                    motion: Motion {
                        target,
                        count,
                        explicit,
                    },
                    multiline: surround_multiline,
                });
            }
        } else if let Some(operator) = operator {
            let motion = Motion {
                target: match (operator, target) {
                    (Operator::Change, Target::Key('w')) => Target::ChangeWord(false),
                    (Operator::Change, Target::Key('W')) => Target::ChangeWord(true),
                    (_, other) => other,
                },
                count,
                explicit,
            };
            match operator {
                Operator::IndentRight | Operator::IndentLeft => {
                    if editable {
                        self.indent(
                            editor,
                            Indent {
                                target: IndentTarget::Motion(motion),
                                right: matches!(operator, Operator::IndentRight),
                                levels: 1,
                            },
                            editor.cursor(),
                            window,
                            cx,
                        );
                    }
                }
                Operator::Comment => {
                    if editable {
                        self.comment_motion(editor, motion, window, cx);
                    }
                }
                Operator::Case(op) => {
                    if editable {
                        self.case_motion(editor, op, motion, window, cx);
                    }
                }
                Operator::Delete | Operator::Change | Operator::Yank => {
                    let op_char = match operator {
                        Operator::Delete => 'd',
                        Operator::Change => 'c',
                        Operator::Yank => 'y',
                        _ => unreachable!(),
                    };
                    if editable || op_char == 'y' {
                        self.run_operator(editor, op_char, motion, reg, window, cx);
                    }
                }
            }
        } else if !explicit
            && self.mode == Mode::Normal
            && soft_wrap
            && editor.line_height().is_some()
            && matches!(target, Target::Key('j' | 'k'))
        {
            self.goal_column = None;
            editor.move_modal_display_rows(
                if matches!(target, Target::Key('j')) {
                    1
                } else {
                    -1
                },
                window,
                cx,
            );
        } else {
            let count = if matches!(target, Target::Key('G')) && !explicit {
                usize::MAX
            } else {
                count
            };
            self.move_head(editor, target, count, cx);
        }
        handled
    }

    fn select(
        &mut self,
        editor: &mut EditorState,
        anchor: usize,
        head: usize,
        cx: &mut Context<EditorState>,
    ) {
        self.selection = Some((anchor, head));
        let text = editor.text();
        if self.mode == Mode::VisualBlock {
            let a_row = text.offset_to_point(anchor).row;
            let h_row = text.offset_to_point(head).row;
            let tab = editor.tab_width();
            self.block_columns.get_or_insert_with(|| {
                (
                    Row::new(text, a_row, tab).column(anchor),
                    Row::new(text, h_row, tab).column(head),
                )
            });
            let span = self.block(editor).unwrap();
            let slices = span.slices(text, tab).collect::<Vec<_>>();
            let active = h_row - span.first;
            let mut endpoints = slices
                .iter()
                .map(|slice| (slice.range.start, slice.range.end))
                .collect::<Vec<_>>();
            endpoints.swap(0, active);
            let geometry = slices
                .into_iter()
                .map(|slice| (slice.range, slice.visual_offsets))
                .collect();
            let row = Row::new(text, h_row, tab);
            let column = self.block_columns.unwrap().1;
            let extra = if self.block_end
                || editor.text().char_at(head) != Some('\t') && head < row.end()
            {
                0
            } else {
                column.saturating_sub(row.column(head))
            };
            editor.set_modal_selection(&endpoints, head, cx);
            editor.set_modal_block(span.first, geometry, extra, cx);
            return;
        }
        let range = anchor.min(head)..anchor.max(head);
        let range = if self.mode == Mode::VisualLine {
            line(text, range.start).start..line(text, range.end).end
        } else {
            range.start..next(text, range.end)
        };
        let endpoints = if head < anchor {
            (range.end, range.start)
        } else {
            (range.start, range.end)
        };
        editor.set_modal_selection(&[endpoints], head, cx);
    }

    fn block(&self, editor: &EditorState) -> Option<Block> {
        let ((anchor, head), (a_col, h_col)) = self.selection.zip(self.block_columns)?;
        let text = editor.text();
        let a_row = text.offset_to_point(anchor).row;
        let h_row = text.offset_to_point(head).row;
        let right = (!self.block_end).then(|| {
            let (row, at, col) = if h_col >= a_col {
                (h_row, head, h_col)
            } else {
                (a_row, anchor, a_col)
            };
            let layout = Row::new(text, row, editor.tab_width());
            if layout.column(at) >= col {
                layout.glyph_end(at).max(col + 1)
            } else {
                col + 1
            }
        });
        Some(Block {
            first: a_row.min(h_row),
            last: a_row.max(h_row),
            left: if self.block_end {
                a_col
            } else {
                a_col.min(h_col)
            },
            right,
        })
    }

    fn search_word(
        &mut self,
        editor: &mut EditorState,
        previous: bool,
        whole_word: bool,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        static WORD: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(&format!("{}+", crate::locator::WORD_CHARACTERS)).unwrap()
        });
        let caret = editor.cursor();
        let bounds = line(editor.text(), caret);
        let row = editor.text().slice(bounds.clone()).to_string();
        let Some(word) = WORD
            .find_iter(&row)
            .find(|word| word.range().contains(&(caret - bounds.start)))
        else {
            return;
        };
        let origin = bounds.start + word.start();
        let word = word.as_str().to_owned();
        self.apply_search_query(
            editor,
            SearchQueryRequest {
                word,
                whole_word,
                previous,
                origin,
                jump_from: caret,
                count,
            },
            cx,
        );
    }

    fn search_visual(
        &mut self,
        editor: &mut EditorState,
        previous: bool,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        let range = editor.selected_range();
        if range.is_empty() {
            return;
        }
        let query = editor.text().slice(range.clone()).to_string();
        let caret = range.start;
        self.leave_visual(editor, caret, cx);
        self.apply_search_query(
            editor,
            SearchQueryRequest {
                word: query,
                whole_word: false,
                previous,
                origin: caret,
                jump_from: caret,
                count,
            },
            cx,
        );
    }

    fn apply_search_query(
        &mut self,
        editor: &mut EditorState,
        request: SearchQueryRequest,
        cx: &mut Context<EditorState>,
    ) {
        let SearchQueryRequest {
            word,
            whole_word,
            previous,
            origin,
            jump_from,
            count,
        } = request;
        let case_insensitive = editor.search_session().case_insensitive;
        if editor.search_session().in_selection {
            editor.set_find_in_selection(false, cx);
        }
        if editor.has_advanced_find() {
            let options = gpui_base::input::SearchOptions {
                whole_word,
                regex: false,
            };
            editor.set_find_query(word, case_insensitive, options, cx);
        } else {
            let query = crate::locator::TextQuery {
                query: word,
                case_sensitive: !case_insensitive,
                whole_word,
                ..Default::default()
            };
            let Ok(pattern) = query.pattern() else {
                return;
            };
            editor.set_search_pattern(
                query.query,
                case_insensitive,
                move |text| crate::workspace::find::scan(&pattern, text, None).unwrap_or_default(),
                cx,
            );
        }
        if let Some(at) = editor.modal_search_match(origin, previous, count, cx) {
            self.jump_head(editor, at, cx);
            self.note_jump(jump_from, editor.cursor());
        }
    }

    pub(in crate::workspace) fn jump_head(
        &mut self,
        editor: &mut EditorState,
        to: usize,
        cx: &mut Context<EditorState>,
    ) {
        self.goal_column = None;
        if let Some((_, column)) = &mut self.block_columns {
            let text = editor.text();
            *column = Row::new(text, text.offset_to_point(to).row, editor.tab_width()).column(to);
            self.block_end = false;
        }
        self.goto_head(editor, to, cx);
    }

    fn goto_head(&mut self, editor: &mut EditorState, to: usize, cx: &mut Context<EditorState>) {
        if let Some((anchor, _)) = self.selection {
            self.select(editor, anchor, to, cx);
        } else {
            move_cursor(editor, to, cx);
        }
    }

    fn resolve_mark(&self, text: &Rope, name: char, linewise: bool) -> Option<usize> {
        let raw = match name {
            '\'' | '`' => self.last_jump?,
            '.' => self.last_change_pos?,
            '^' => self.last_insert?,
            '[' => self.last_change_span?.0,
            ']' => self.last_change_span?.1,
            'a'..='z' => self.marks[(name as u8 - b'a') as usize]?,
            _ => return None,
        };
        let offset = clip_to_char(text, raw);
        Some(if linewise {
            first_non_blank(text, offset)
        } else {
            offset
        })
    }

    fn search_match_range(
        &self,
        editor: &mut EditorState,
        at: usize,
        backward: bool,
        count: usize,
        cx: &mut Context<EditorState>,
    ) -> Option<Range<usize>> {
        if editor.search_session().query.is_empty() {
            return None;
        }
        // Sync matcher without relying on its stepped cursor index.
        let _ = editor.modal_search_match(0, false, 1, cx)?;
        let ranges = editor.search_session().matcher.matched_ranges();
        let len = ranges.len();
        if len == 0 {
            return None;
        }
        let steps = count.saturating_sub(1) % len;
        let idx = if backward {
            let pos = ranges.partition_point(|r| r.start <= at);
            if pos == 0 {
                (len - 1 + len - steps) % len
            } else {
                (pos - 1 + len - steps) % len
            }
        } else {
            let pos = ranges.partition_point(|r| r.end <= at);
            (pos + steps) % len
        };
        ranges.get(idx).cloned()
    }

    fn resolve_motion_range(
        &self,
        editor: &mut EditorState,
        motion: Motion,
        at: usize,
        cx: &mut Context<EditorState>,
    ) -> Option<(Range<usize>, bool)> {
        match motion.target {
            Target::Mark { name, linewise } => {
                let text = editor.text();
                let to = self.resolve_mark(text, name, linewise)?;
                if linewise {
                    Some((
                        line(text, at.min(to)).start..line(text, at.max(to)).end,
                        true,
                    ))
                } else {
                    Some((at.min(to)..at.max(to), false))
                }
            }
            Target::SearchMatch { backward } => self
                .search_match_range(editor, at, backward, motion.count, cx)
                .map(|r| (r, false)),
            _ => motion.range(editor.text(), at),
        }
    }

    fn move_head(
        &mut self,
        editor: &mut EditorState,
        target: Target,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        let head = editor.cursor();
        if let Target::SearchMatch { backward } = target {
            self.goal_column = None;
            if let Some(range) = self.search_match_range(editor, head, backward, count, cx) {
                let text = editor.text();
                let end = previous(text, range.end).max(range.start);
                if self.mode.visual() {
                    let anchor = self.selection.map_or(range.start, |(a, _)| a);
                    let to = if backward { range.start } else { end };
                    self.select(editor, anchor, to, cx);
                } else {
                    self.mode = Mode::Visual;
                    self.select(editor, range.start, end, cx);
                }
            }
            return;
        }
        if let Target::Mark { name, linewise } = target {
            self.goal_column = None;
            if let Some(to) = self.resolve_mark(editor.text(), name, linewise) {
                self.goto_head(editor, to, cx);
                self.note_jump(head, editor.cursor());
            }
            return;
        }
        let text = editor.text();
        let row = text.offset_to_point(head).row;
        let tab = editor.tab_width();
        if let Target::Object(key, around) = target {
            self.goal_column = None;
            let current = if self.mode.visual() {
                Some(editor.selected_range())
            } else {
                None
            };
            if let Some(range) = text_object_expanding(text, current, head, key, around, count) {
                if self.mode.visual() && self.mode != Mode::VisualBlock && !range.is_empty() {
                    let reverse = self.selection.is_some_and(|(anchor, head)| head < anchor);
                    let end = previous(text, range.end).max(range.start);
                    let (anchor, head) = if reverse {
                        (end, range.start)
                    } else {
                        (range.start, end)
                    };
                    self.select(editor, anchor, head, cx);
                }
            }
            return;
        }
        let is_jump = matches!(
            target,
            Target::FirstLine
                | Target::PercentLine
                | Target::Key('G' | '%' | '{' | '}')
                | Target::Unmatched { .. }
        );
        let to = if let Target::Key(key @ ('j' | 'k')) = target {
            let base = Row::new(text, row, tab);
            let col = *self.goal_column.get_or_insert_with(|| base.column(head));
            let row = if key == 'j' {
                row.saturating_add(count)
            } else {
                row.saturating_sub(count)
            };
            let row = row.min(text.lines_len() - 1);
            let dest = Row::new(text, row, tab);
            if let Some((_, h_col)) = &mut self.block_columns {
                if self.block_end {
                    dest.offset(dest.last_column())
                } else {
                    dest.offset(*h_col)
                }
            } else {
                dest.offset(col.min(dest.last_column()))
            }
        } else {
            self.goal_column = None;
            let Some((mut to, _)) = motion(text, head, target, count, text.lines_len() - 1) else {
                return;
            };
            if let Some((_, h_col)) = &mut self.block_columns {
                let dest = Row::new(text, text.offset_to_point(to).row, tab);
                self.block_end = matches!(target, Target::Key('$'));
                *h_col = match target {
                    Target::Key('h') => h_col.saturating_sub(count),
                    Target::Key('l') => h_col.saturating_add(count),
                    Target::Key('$') => dest.last_column(),
                    _ => dest.column(to),
                };
                to = dest.offset(*h_col);
            }
            to
        };
        self.goto_head(editor, to, cx);
        if is_jump {
            self.note_jump(head, editor.cursor());
        }
    }

    fn jump_diagnostic(
        &mut self,
        editor: &mut EditorState,
        next_dir: bool,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        let Some(set) = editor.diagnostics() else {
            return;
        };
        let mut starts: Vec<usize> = set.iter().map(|entry| entry.range.start).collect();
        if starts.is_empty() {
            return;
        }
        starts.sort_unstable();
        starts.dedup();
        let at = editor.cursor();
        let len = starts.len();
        let steps = count.saturating_sub(1) % len;
        let idx = if next_dir {
            let pos = starts.partition_point(|&s| s <= at);
            (pos + steps) % len
        } else {
            let pos = starts.partition_point(|&s| s < at);
            if pos == 0 {
                (len - 1 + len - steps) % len
            } else {
                (pos - 1 + len - steps) % len
            }
        };
        let target = starts[idx];
        self.jump_head(editor, target, cx);
        self.note_jump(at, editor.cursor());
    }

    fn scroll_viewport(
        &mut self,
        editor: &mut EditorState,
        down: bool,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        let height = editor.line_height().unwrap_or(px(16.));
        let delta = height * count as f32;
        let current = editor.scroll_offset();
        let next_y = if down {
            current.y - delta
        } else {
            (current.y + delta).min(px(0.))
        };
        let viewport_h = editor.input_bounds().size.height;
        if let Some(inset) = editor.cursor_viewport_inset() {
            if down && inset < delta {
                let rows = ((delta - inset) / height).ceil().max(1.) as usize;
                self.move_head(editor, Target::Key('j'), rows, cx);
            } else if !down && viewport_h > height && inset + delta > viewport_h - height {
                let overflow = inset + delta - (viewport_h - height);
                let rows = (overflow / height).ceil().max(1.) as usize;
                self.move_head(editor, Target::Key('k'), rows, cx);
            }
        }
        editor.set_scroll_offset(point(current.x, next_y), cx);
    }

    fn restore_last_visual(&mut self, editor: &mut EditorState, cx: &mut Context<EditorState>) {
        let Some(last) = self.last_visual else {
            return;
        };
        let text = editor.text();
        let start = clip_to_char(text, last.start);
        let end = clip_to_char(text, last.end).max(start);
        let last_char = if last.mode == Mode::Visual && end > start {
            previous(text, end)
        } else {
            end
        };
        let (anchor, head) = if last.reversed {
            (last_char, start)
        } else {
            (start, last_char)
        };
        self.mode = last.mode;
        self.block_columns = last.block_columns;
        self.block_end = last.block_end;
        self.select(editor, anchor, head, cx);
    }

    fn queue_macro(&mut self, reg: char, count: usize) {
        if self.replaying_macro >= MAX_MACRO_DEPTH {
            return;
        }
        let idx = (reg.to_ascii_lowercase() as u8 - b'a') as usize;
        let steps = &self.macros[idx];
        if !steps.is_empty() {
            self.pending_macro_queue.push((steps.clone(), count));
        }
    }
}

fn insert_enter(stroke: &Keystroke) -> bool {
    stroke.key == "enter"
        && stroke.modifiers
            == (Modifiers {
                shift: stroke.modifiers.shift,
                ..Modifiers::default()
            })
}

fn split_count_and_register(prefix: &str) -> (usize, &str) {
    if let Some(quote_pos) = prefix.find('"') {
        let before = &prefix[..quote_pos];
        let (c1, _) = count_prefix(before);
        let after_quote = &prefix[quote_pos + 1..];
        let mut chars = after_quote.chars();
        if let Some(reg_ch) = chars.next()
            && is_valid_register(reg_ch)
        {
            let rest_after_reg = &after_quote[reg_ch.len_utf8()..];
            let (c2, tail) = count_prefix(rest_after_reg);
            return (c1.saturating_mul(c2), tail);
        }
    }
    count_prefix(prefix)
}

fn has_explicit_count(prefix: &str) -> bool {
    if let Some(quote_pos) = prefix.find('"') {
        let before = &prefix[..quote_pos];
        if !before.is_empty() {
            return true;
        }
        let after_quote = &prefix[quote_pos + 1..];
        if let Some(reg_ch) = after_quote.chars().next() {
            let rest = &after_quote[reg_ch.len_utf8()..];
            return rest.bytes().next().is_some_and(|b| b.is_ascii_digit());
        }
        false
    } else {
        prefix.bytes().next().is_some_and(|b| b.is_ascii_digit())
    }
}

fn inside_unclosed_quote(input: &str) -> bool {
    let mut quote = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        }
    }
    quote.is_some()
}

fn register_as_text(reg: &Register) -> String {
    match reg {
        Register::Characters(s) | Register::Lines(s) => s.clone(),
        Register::Block(rows, _) => rows.join("\n"),
    }
}

impl Find {
    pub(in crate::workspace) fn capture(
        editor: &Entity<EditorState>,
        backward: bool,
        cx: &App,
    ) -> Self {
        let state = editor.read(cx);
        let previous = state.search_session();
        Self {
            editor: editor.clone(),
            origin: state.cursor(),
            query: previous.query.clone(),
            case_insensitive: previous.case_insensitive,
            options: previous.options,
            backward,
        }
    }

    pub(in crate::workspace) fn is_active(
        &self,
        editor: &Entity<EditorState>,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.editor == *editor
            && input::Editor::search_has_focus(editor, window, cx)
            && !input::Editor::search_is_composing(editor, cx)
    }

    pub(in crate::workspace) fn finish(
        self,
        source: &mut Source,
        commit: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.editor.update(cx, |editor, cx| {
            if commit {
                source.search_backward = self.backward;
                if let Some(at) = editor.modal_search_match(self.origin, self.backward, 1, cx) {
                    source.jump_head(editor, at, cx);
                    source.note_jump(self.origin, editor.cursor());
                }
            } else {
                editor.set_find_query(self.query, self.case_insensitive, self.options, cx);
                editor.close_search(cx);
                source.goto_head(editor, self.origin, cx);
            }
            editor.focus(window, cx);
        });
    }
}

impl Workspace {
    pub(super) fn finish_vim_find(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(find) = &self.vim.search else {
            return false;
        };
        if !self
            .active_file()
            .is_some_and(|file| find.is_active(&file.editor, window, cx))
        {
            return false;
        }
        let origin = self.source_location(cx);
        let find = self.vim.search.take().unwrap();
        let source = &mut self.files.get_mut(self.tabs.active().unwrap()).unwrap().vim;
        find.finish(source, commit, window, cx);
        if source.take_recorded_jump().is_some() {
            self.record_source_jump(origin, cx);
        }
        true
    }

    pub(super) fn vim_source_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            Action::Handled => {}
            Action::Comment => {
                if let Some(file) = self
                    .active_file()
                    .filter(|file| !self.file_editor_locked(file))
                {
                    file.editor
                        .update(cx, |editor, cx| editor.toggle_line_comment(window, cx));
                }
            }
            Action::Definition => window.dispatch_action(Box::new(input::GoToDefinition), cx),
            Action::References => self.find_references(&super::super::FindReferences, window, cx),
            Action::Find(backward) => {
                if let Some(file) = self.active_file() {
                    self.vim.search = Some(Find::capture(&file.editor, backward, cx));
                    self.find(window, cx);
                }
            }
            Action::Close => self.close_active_tab(&super::super::CloseTab, window, cx),
            Action::ForceClose => self.vim_force_close(window, cx),
            Action::ClosePrevious => {
                if let Some(path) = self.tabs.active().map(std::path::Path::to_owned) {
                    let previous = self
                        .tabs
                        .index(&path)
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|index| self.tabs.paths().get(index))
                        .cloned();
                    self.close_tabs_preferring(vec![path], previous, window, cx);
                }
            }
            Action::Save => self.save(&super::super::SaveFile, window, cx),
            Action::SaveForce => self.vim_save_force(window, cx),
            Action::SaveAs {
                path,
                force,
                saveas,
            } => self.vim_save_as(path, force, saveas, window, cx),
            Action::SaveAndClose => self.vim_save_and_close(false, window, cx),
            Action::SaveAndCloseForce => self.vim_save_and_close(true, window, cx),
            Action::SaveAll => self.vim_save_all(window, cx),
            Action::CloseAll => {
                let paths = self.tabs.paths().to_vec();
                self.close_tabs(paths, window, cx);
            }
            Action::ForceCloseAll => self.vim_force_close_all(window, cx),
            Action::SaveAndCloseAll => self.vim_save_and_close_all(window, cx),
            Action::Tab(next) => self.cycle_tabs(next, window, cx),
            Action::Hunk(next) => self.vim_navigate_editor_hunk(next, window, cx),
            Action::FileInfo => self.vim_file_info(window, cx),
            Action::RenameFile(path) => self.vim_rename_buffer(path, window, cx),
            Action::Edit { path, force } => self.vim_edit(path, force, window, cx),
            Action::EditNew => {
                self.create_untitled_tab(window, cx);
            }
            Action::SetOption(ops) => self.vim_set_options(ops, window, cx),
            Action::SetFileType { language, force } => {
                self.vim_set_filetype(language, force, window, cx)
            }
            Action::Retab {
                range,
                bang,
                tab_size,
            } => self.vim_retab(range, bang, tab_size, window, cx),
            Action::CommandError(msg) => {
                super::super::toast::error(window, cx, msg);
            }
            Action::UnknownCommand(cmd) => {
                super::super::toast::error(
                    window,
                    cx,
                    format!("E492: Not an editor command: {cmd}"),
                );
            }
        }
    }
}

pub(super) fn last_row_index(text: &Rope) -> usize {
    last_row(text)
}

#[cfg(test)]
mod unit_tests;
