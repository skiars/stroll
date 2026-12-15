use std::{
    cell::Cell,
    collections::HashMap,
    ops::Range,
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, ElementExt as _, ThemeStyled as _, h_flex, scroll::popup_scrollbar, v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use super::{
    Palette, Workspace, WorkspaceView, plain_key,
    source::{self, ExAction, parse_ex_command},
};
use crate::{
    language::resources::LanguageResources,
    remote::Request,
    workspace::{file_icons, icon, ui_code_font, untitled},
};

const MAX_CMDLINE_BYTES: usize = 512;
const MAX_EX_HISTORY: usize = 50;
const MAX_PATH_COMPLETIONS: usize = 80;
const COMPLETION_WIDTH: Pixels = px(420.);
const COMPLETION_ROW_HEIGHT: Pixels = px(28.);
const COMPLETION_MAX_HEIGHT: Pixels = px(224.);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompletionContextKind {
    Commands,
    Paths,
    FileTypes,
    Options,
}

#[derive(Clone)]
enum CompletionKind {
    Command { takes_arg: bool },
    Directory,
    File { path: PathBuf, open_tab: bool },
    FileType { active: bool },
    Option { expects_value: bool },
}

#[derive(Clone)]
struct CompletionItem {
    label: String,
    insert_text: String,
    replace_range: Range<usize>,
    detail: String,
    kind: CompletionKind,
}

impl CompletionItem {
    fn enters_next_level(&self) -> bool {
        matches!(
            self.kind,
            CompletionKind::Directory
                | CompletionKind::Command { takes_arg: true }
                | CompletionKind::Option {
                    expects_value: true
                }
        )
    }

    fn applied_text(&self) -> String {
        match self.kind {
            CompletionKind::Command { takes_arg: true } => format!("{} ", self.insert_text),
            _ => self.insert_text.clone(),
        }
    }
}

struct CompletionState {
    open: bool,
    dismissed_for: Option<String>,
    items: Vec<CompletionItem>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    popup_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    context_kind: CompletionContextKind,
    path_task: Task<()>,
    remote_dir_cache: HashMap<PathBuf, Vec<crate::repository::Entry>>,
}

impl Default for CompletionState {
    fn default() -> Self {
        Self {
            open: false,
            dismissed_for: None,
            items: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            popup_bounds: Rc::new(Cell::new(None)),
            context_kind: CompletionContextKind::Commands,
            path_task: Task::ready(()),
            remote_dir_cache: HashMap::new(),
        }
    }
}

impl CompletionState {
    fn close(&mut self) {
        self.open = false;
        self.selected = None;
        self.items.clear();
        self.popup_bounds.set(None);
        self.path_task = Task::ready(());
    }

    fn set_items(&mut self, items: Vec<CompletionItem>, kind: CompletionContextKind, open: bool) {
        self.context_kind = kind;
        self.items = items;
        self.selected = None;
        self.open = open && !self.items.is_empty();
        if self.open {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    fn move_selection(&mut self, next: bool) -> bool {
        let count = self.items.len();
        if count == 0 {
            return false;
        }
        let target = match (self.selected, next) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(idx), true) => (idx + 1) % count,
            (Some(idx), false) => (idx + count - 1) % count,
        };
        self.open = true;
        self.selected = Some(target);
        self.scroll.scroll_to_item(target, ScrollStrategy::Center);
        true
    }
}

pub(super) struct ExCmdline {
    pub(super) input: String,
    pub(super) cursor: usize,
    pub(super) focus: FocusHandle,
    pub(super) text_scroll: ScrollHandle,
    _focus_out: Subscription,
    visual_rows: Option<(usize, usize)>,
    history_index: Option<usize>,
    history_draft: String,
    completion: CompletionState,
}

impl ExCmdline {
    pub(super) fn completion_contains(&self, position: Point<Pixels>) -> bool {
        self.completion.open
            && self
                .completion
                .popup_bounds
                .get()
                .is_some_and(|bounds| bounds.contains(&position))
    }

    pub(super) fn split_at_cursor(&self) -> (&str, &str) {
        let idx = self.cursor.min(self.input.len());
        (&self.input[..idx], &self.input[idx..])
    }

    fn set_input(&mut self, value: String) {
        self.cursor = value.len();
        self.input = value;
        self.completion.dismissed_for = None;
    }

    fn insert_str(&mut self, text: &str) {
        let sanitized: String = text
            .chars()
            .filter(|ch| !matches!(ch, '\n' | '\r' | '\0'))
            .collect();
        if sanitized.is_empty() || self.input.len() >= MAX_CMDLINE_BYTES {
            return;
        }
        let remaining = MAX_CMDLINE_BYTES - self.input.len();
        let mut insert_len = 0;
        for ch in sanitized.chars() {
            if insert_len + ch.len_utf8() > remaining {
                break;
            }
            insert_len += ch.len_utf8();
        }
        if insert_len == 0 {
            return;
        }
        let slice = &sanitized[..insert_len];
        self.input.insert_str(self.cursor, slice);
        self.cursor += slice.len();
        self.completion.dismissed_for = None;
    }

    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return self.input.is_empty();
        }
        let prev = prev_char_boundary(&self.input, self.cursor);
        self.input.drain(prev..self.cursor);
        self.cursor = prev;
        self.completion.dismissed_for = None;
        false
    }

    fn delete_forward(&mut self) {
        if self.cursor >= self.input.len() {
            return;
        }
        let next = next_char_boundary(&self.input, self.cursor);
        self.input.drain(self.cursor..next);
        self.completion.dismissed_for = None;
    }

    fn delete_word_backward(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut idx = self.cursor;
        let bytes = self.input.as_bytes();
        while idx > 0 && bytes[idx - 1].is_ascii_whitespace() {
            idx -= 1;
        }
        if idx > 0 && bytes[idx - 1] == b'/' {
            idx -= 1;
        }
        while idx > 0 {
            let prev = prev_char_boundary(&self.input, idx);
            let ch = self.input[prev..idx].chars().next().unwrap_or(' ');
            if ch.is_ascii_whitespace() || ch == '/' {
                break;
            }
            idx = prev;
        }
        self.input.drain(idx..self.cursor);
        self.cursor = idx;
        self.completion.dismissed_for = None;
    }

    fn delete_to_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.input.drain(..self.cursor);
        self.cursor = 0;
        self.completion.dismissed_for = None;
    }

    fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = prev_char_boundary(&self.input, self.cursor);
        }
    }

    fn move_right(&mut self) {
        if self.cursor < self.input.len() {
            self.cursor = next_char_boundary(&self.input, self.cursor);
        }
    }

    fn apply_item(&mut self, index: usize) -> Option<CompletionItem> {
        let item = self.completion.items.get(index)?.clone();
        let replacement = item.applied_text();
        let start = item.replace_range.start.min(self.input.len());
        let end = item.replace_range.end.min(self.input.len());
        self.input.replace_range(start..end, &replacement);
        self.cursor = start + replacement.len();
        self.completion.dismissed_for = None;
        Some(item)
    }
}

#[derive(Clone, Copy)]
enum SpecDesc {
    Key(&'static str),
}

impl SpecDesc {
    fn resolve(self) -> String {
        match self {
            Self::Key(key) => t!(key).into_owned(),
        }
    }
}

struct CommandSpec {
    name: &'static str,
    takes_arg: bool,
    desc: SpecDesc,
}

const COMMAND_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "w",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_write"),
    },
    CommandSpec {
        name: "write",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_write"),
    },
    CommandSpec {
        name: "wq",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_wq"),
    },
    CommandSpec {
        name: "x",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_wq"),
    },
    CommandSpec {
        name: "wa",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_wall"),
    },
    CommandSpec {
        name: "wqa",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_wqall"),
    },
    CommandSpec {
        name: "q",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_quit"),
    },
    CommandSpec {
        name: "quit",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_quit"),
    },
    CommandSpec {
        name: "qa",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_qall"),
    },
    CommandSpec {
        name: "bd",
        takes_arg: false,
        desc: SpecDesc::Key("vim.close_tab"),
    },
    CommandSpec {
        name: "bn",
        takes_arg: false,
        desc: SpecDesc::Key("vim.next_tab"),
    },
    CommandSpec {
        name: "bp",
        takes_arg: false,
        desc: SpecDesc::Key("vim.previous_tab"),
    },
    CommandSpec {
        name: "e",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_edit"),
    },
    CommandSpec {
        name: "edit",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_edit"),
    },
    CommandSpec {
        name: "enew",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_enew"),
    },
    CommandSpec {
        name: "tabe",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_tabedit"),
    },
    CommandSpec {
        name: "tabedit",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_tabedit"),
    },
    CommandSpec {
        name: "tabnew",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_tabedit"),
    },
    CommandSpec {
        name: "f",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_file"),
    },
    CommandSpec {
        name: "file",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_file"),
    },
    CommandSpec {
        name: "sav",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_saveas"),
    },
    CommandSpec {
        name: "saveas",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_saveas"),
    },
    CommandSpec {
        name: "filetype",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_filetype"),
    },
    CommandSpec {
        name: "ft",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_filetype"),
    },
    CommandSpec {
        name: "setf",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_setfiletype"),
    },
    CommandSpec {
        name: "setfiletype",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_setfiletype"),
    },
    CommandSpec {
        name: "set",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_set"),
    },
    CommandSpec {
        name: "setlocal",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_set"),
    },
    CommandSpec {
        name: "retab",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_retab"),
    },
    CommandSpec {
        name: "retab!",
        takes_arg: true,
        desc: SpecDesc::Key("vim.ex_desc_retab_bang"),
    },
    CommandSpec {
        name: "noh",
        takes_arg: false,
        desc: SpecDesc::Key("vim.ex_desc_noh"),
    },
];

struct OptionSpec {
    name: &'static str,
    expects_value: bool,
    desc: SpecDesc,
}

const SET_OPTION_SPECS: &[OptionSpec] = &[
    OptionSpec {
        name: "filetype=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_filetype"),
    },
    OptionSpec {
        name: "ft=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_filetype"),
    },
    OptionSpec {
        name: "filetype?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_filetype_query"),
    },
    OptionSpec {
        name: "wrap",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_wrap_on"),
    },
    OptionSpec {
        name: "nowrap",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_wrap_off"),
    },
    OptionSpec {
        name: "wrap!",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_wrap_toggle"),
    },
    OptionSpec {
        name: "wrap?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_wrap_query"),
    },
    OptionSpec {
        name: "number",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_number_on"),
    },
    OptionSpec {
        name: "nonumber",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_number_off"),
    },
    OptionSpec {
        name: "number!",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_number_toggle"),
    },
    OptionSpec {
        name: "number?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_number_query"),
    },
    OptionSpec {
        name: "tabstop=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_tabstop_set"),
    },
    OptionSpec {
        name: "ts=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_tabstop_set"),
    },
    OptionSpec {
        name: "tabstop?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_tabstop_query"),
    },
    OptionSpec {
        name: "shiftwidth=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_shiftwidth_set"),
    },
    OptionSpec {
        name: "sw=",
        expects_value: true,
        desc: SpecDesc::Key("vim.ex_desc_shiftwidth_set"),
    },
    OptionSpec {
        name: "shiftwidth?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_shiftwidth_query"),
    },
    OptionSpec {
        name: "expandtab",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_on"),
    },
    OptionSpec {
        name: "et",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_on"),
    },
    OptionSpec {
        name: "noexpandtab",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_off"),
    },
    OptionSpec {
        name: "noet",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_off"),
    },
    OptionSpec {
        name: "expandtab!",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_toggle"),
    },
    OptionSpec {
        name: "expandtab?",
        expects_value: false,
        desc: SpecDesc::Key("vim.ex_desc_expandtab_query"),
    },
];

enum ParsedCompletionContext {
    Commands {
        query: String,
        replace_range: Range<usize>,
    },
    Paths {
        query: String,
        replace_range: Range<usize>,
    },
    FileTypes {
        query: String,
        replace_range: Range<usize>,
    },
    Options {
        query: String,
        replace_range: Range<usize>,
    },
    None,
}

fn parse_completion_context(input: &str, cursor: usize) -> ParsedCompletionContext {
    let cursor = cursor.min(input.len());
    let prefix = &input[..cursor];
    let leading_ws = prefix.len() - prefix.trim_start().len();
    let body = &prefix[leading_ws..];

    let Some(ws_idx) = body.find(char::is_whitespace) else {
        if body.starts_with('%')
            || body.starts_with("s/")
            || body.starts_with("substitute/")
            || (!body.is_empty() && (body.bytes().all(|b| b.is_ascii_digit()) || body == "$"))
        {
            return ParsedCompletionContext::None;
        }
        if let Some(eq_idx) = body.find('=') {
            let name = &body[..eq_idx];
            if matches!(name, "ft" | "filetype") {
                let start = leading_ws + eq_idx + 1;
                return ParsedCompletionContext::FileTypes {
                    query: input[start..cursor].to_owned(),
                    replace_range: start..cursor,
                };
            }
            return ParsedCompletionContext::None;
        }
        if body.ends_with('?') {
            return ParsedCompletionContext::None;
        }
        return ParsedCompletionContext::Commands {
            query: body.to_owned(),
            replace_range: leading_ws..cursor,
        };
    };

    let head = &body[..ws_idx];
    let cmd_name = head.strip_suffix('!').unwrap_or(head);
    let after_cmd = &body[ws_idx..];
    let arg_start = leading_ws + ws_idx + (after_cmd.len() - after_cmd.trim_start().len());
    let arg_prefix = &input[arg_start..cursor];

    match cmd_name {
        "e" | "edit" | "tabe" | "tabedit" | "tabnew" | "f" | "fi" | "fil" | "file" | "w"
        | "write" | "sav" | "saveas" => ParsedCompletionContext::Paths {
            query: arg_prefix.to_owned(),
            replace_range: arg_start..cursor,
        },
        "ft" | "filetype" | "setf" | "setfiletype" => {
            if let Some(rest) = arg_prefix.strip_prefix('=') {
                let start = arg_start + 1 + (rest.len() - rest.trim_start().len());
                ParsedCompletionContext::FileTypes {
                    query: input[start..cursor].to_owned(),
                    replace_range: start..cursor,
                }
            } else {
                ParsedCompletionContext::FileTypes {
                    query: arg_prefix.to_owned(),
                    replace_range: arg_start..cursor,
                }
            }
        }
        "se" | "set" | "setl" | "setlocal" => {
            let token_offset = arg_prefix.rfind(char::is_whitespace).map_or(0, |i| i + 1);
            let token_start = arg_start + token_offset;
            let token = &arg_prefix[token_offset..];
            if let Some(sep) = token.find(['=', ':']) {
                if matches!(&token[..sep], "ft" | "filetype") {
                    let start = token_start + sep + 1;
                    ParsedCompletionContext::FileTypes {
                        query: input[start..cursor].to_owned(),
                        replace_range: start..cursor,
                    }
                } else {
                    ParsedCompletionContext::None
                }
            } else {
                ParsedCompletionContext::Options {
                    query: token.to_owned(),
                    replace_range: token_start..cursor,
                }
            }
        }
        _ => ParsedCompletionContext::None,
    }
}

impl Workspace {
    pub(super) fn active_vim_ex_command(&self, _window: &Window, _cx: &App) -> Option<String> {
        if !self.config.current().keyboard.vim_mode {
            return None;
        }
        self.vim
            .ex_cmdline
            .as_ref()
            .map(|cmd| format!(":{}", cmd.input))
    }

    pub(in crate::workspace) fn active_vim_ex_command_parts(&self) -> Option<(&str, &str)> {
        if !self.config.current().keyboard.vim_mode {
            return None;
        }
        self.vim.ex_cmdline.as_ref().map(ExCmdline::split_at_cursor)
    }

    pub(super) fn can_start_ex_cmdline(&self, window: &Window, cx: &App) -> bool {
        if self.view != WorkspaceView::Editor
            || self.vim.ex_cmdline.is_some()
            || self.terminal_focused(window, cx)
        {
            return false;
        }
        if let Some(file) = self.vim_source(window, cx) {
            let editor = file.editor.read(cx);
            return file.vim.accepts_leader()
                && !editor.is_composing()
                && !editor.completion_menu_state().open
                && !editor.code_action_menu_state().open;
        }
        self.vim_reader(window, cx).is_some()
            || self.vim_non_text_preview_focused(window)
            || self.vim_large_file_focused(window, cx)
            || (self.tree.tree_focus.is_focused(window) && self.tree.tree_edit.is_none())
            || self.focus.is_focused(window)
    }

    pub(super) fn start_ex_cmdline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = window.focused(cx) else {
            return;
        };
        let visual_rows = self
            .vim_source(window, cx)
            .and_then(|file| file.vim.visual_line_range(&file.editor.read(cx)));
        let focus_out = cx.on_focus_out(&focus, window, |this, _, _, cx| {
            if this.vim.ex_cmdline.take().is_some() {
                cx.notify();
            }
        });
        self.vim.hint = None;
        self.vim.reader_prefix = false;
        self.vim.tree_g_prefix = false;
        self.vim.ex_cmdline = Some(ExCmdline {
            input: String::new(),
            cursor: 0,
            focus,
            text_scroll: ScrollHandle::new(),
            _focus_out: focus_out,
            visual_rows,
            history_index: None,
            history_draft: String::new(),
            completion: CompletionState::default(),
        });
        cx.notify();
    }

    pub(super) fn advance_ex_cmdline(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(focused) = self
            .vim
            .ex_cmdline
            .as_ref()
            .map(|cmd| cmd.focus.is_focused(window))
        else {
            return false;
        };
        if !focused {
            self.vim.ex_cmdline = None;
            cx.notify();
            return false;
        }
        if key.is_modifier_key() {
            return false;
        }
        if super::is_escape_key(key) {
            self.vim.ex_cmdline = None;
            cx.notify();
            return true;
        }

        let control = key.modifiers.control
            && !key.modifiers.shift
            && !key.modifiers.alt
            && !key.modifiers.platform
            && !key.modifiers.function;
        let plain = plain_key(key);

        if is_cmdline_paste(key) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                && let Some(cmd) = self.vim.ex_cmdline.as_mut()
            {
                cmd.history_index = None;
                cmd.insert_str(&text);
                self.refresh_ex_completions(false, window, cx);
                cx.notify();
            }
            return true;
        }

        if control {
            match key.key.as_str() {
                "e" => {
                    if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                        let value = cmd.input.clone();
                        cmd.completion.close();
                        cmd.completion.dismissed_for = Some(value);
                        cx.notify();
                    }
                    return true;
                }
                "w" => {
                    if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                        cmd.history_index = None;
                        cmd.delete_word_backward();
                        self.refresh_ex_completions(false, window, cx);
                        cx.notify();
                    }
                    return true;
                }
                "u" => {
                    if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                        cmd.history_index = None;
                        cmd.delete_to_start();
                        self.refresh_ex_completions(false, window, cx);
                        cx.notify();
                    }
                    return true;
                }
                "a" => {
                    if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                        cmd.cursor = 0;
                        self.refresh_ex_completions(false, window, cx);
                        cx.notify();
                    }
                    return true;
                }
                "n" | "p" => {
                    let down = key.key == "n";
                    self.move_ex_selection_or_history(down, window, cx);
                    return true;
                }
                _ => return true,
            }
        }

        match key.key.as_str() {
            "tab" if !key.modifiers.alt && !key.modifiers.platform && !key.modifiers.function => {
                self.handle_ex_tab(!key.modifiers.shift, window, cx);
                cx.notify();
                return true;
            }
            "up" | "down" if !key.modifiers.modified() => {
                self.move_ex_selection_or_history(key.key == "down", window, cx);
                return true;
            }
            "left" if !key.modifiers.modified() => {
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.move_left();
                    self.refresh_ex_completions(false, window, cx);
                    cx.notify();
                }
                return true;
            }
            "right" if !key.modifiers.modified() => {
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.move_right();
                    self.refresh_ex_completions(false, window, cx);
                    cx.notify();
                }
                return true;
            }
            "home" if !key.modifiers.modified() => {
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.cursor = 0;
                    self.refresh_ex_completions(false, window, cx);
                    cx.notify();
                }
                return true;
            }
            "end" if !key.modifiers.modified() => {
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.cursor = cmd.input.len();
                    self.refresh_ex_completions(false, window, cx);
                    cx.notify();
                }
                return true;
            }
            "backspace" if !key.modifiers.modified() => {
                let close = self
                    .vim
                    .ex_cmdline
                    .as_mut()
                    .is_some_and(ExCmdline::backspace);
                if close {
                    self.vim.ex_cmdline = None;
                } else {
                    if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                        cmd.history_index = None;
                    }
                    self.refresh_ex_completions(false, window, cx);
                }
                cx.notify();
                return true;
            }
            "delete" if !key.modifiers.modified() => {
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.history_index = None;
                    cmd.delete_forward();
                    self.refresh_ex_completions(false, window, cx);
                    cx.notify();
                }
                return true;
            }
            "enter" if !key.modifiers.modified() => {
                self.handle_ex_enter(window, cx);
                return true;
            }
            _ => {}
        }

        if let Some(ch) = plain {
            if let Some(cmd) = self.vim.ex_cmdline.as_mut()
                && cmd.completion.open
                && let Some(selected) = cmd.completion.selected
                && let Some(item) = cmd.completion.items.get(selected).cloned()
            {
                if ch == '/' && matches!(item.kind, CompletionKind::Directory) {
                    cmd.history_index = None;
                    cmd.apply_item(selected);
                    self.refresh_ex_completions(true, window, cx);
                    cx.notify();
                    return true;
                }
                if ch == ' ' && matches!(item.kind, CompletionKind::Command { .. }) {
                    cmd.history_index = None;
                    let text = format!("{} ", item.insert_text);
                    let start = item.replace_range.start.min(cmd.input.len());
                    let end = item.replace_range.end.min(cmd.input.len());
                    cmd.input.replace_range(start..end, &text);
                    cmd.cursor = start + text.len();
                    cmd.completion.dismissed_for = None;
                    self.refresh_ex_completions(true, window, cx);
                    cx.notify();
                    return true;
                }
            }
            if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                cmd.history_index = None;
                let mut buf = [0u8; 4];
                cmd.insert_str(ch.encode_utf8(&mut buf));
                self.refresh_ex_completions(false, window, cx);
                cx.notify();
            }
        }
        true
    }

    fn move_ex_selection_or_history(
        &mut self,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cmd) = self.vim.ex_cmdline.as_mut() else {
            return;
        };
        if cmd.completion.open && !cmd.completion.items.is_empty() {
            cmd.completion.move_selection(down);
            cx.notify();
            return;
        }
        let history = &self.vim.ex_history;
        if history.is_empty() {
            return;
        }
        if !down {
            let next_idx = match cmd.history_index {
                None => {
                    cmd.history_draft = cmd.input.clone();
                    0
                }
                Some(idx) => (idx + 1).min(history.len() - 1),
            };
            cmd.history_index = Some(next_idx);
            cmd.set_input(history[next_idx].clone());
            cmd.completion.close();
        } else {
            match cmd.history_index {
                None => return,
                Some(0) => {
                    cmd.history_index = None;
                    let draft = std::mem::take(&mut cmd.history_draft);
                    cmd.set_input(draft);
                    cmd.completion.close();
                }
                Some(idx) => {
                    let next_idx = idx - 1;
                    cmd.history_index = Some(next_idx);
                    cmd.set_input(history[next_idx].clone());
                    cmd.completion.close();
                }
            }
        }
        let _ = window;
        cx.notify();
    }

    fn handle_ex_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let needs_open = self
            .vim
            .ex_cmdline
            .as_ref()
            .is_some_and(|cmd| !cmd.completion.open || cmd.completion.items.is_empty());
        if needs_open {
            if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                cmd.completion.dismissed_for = None;
            }
            self.refresh_ex_completions(true, window, cx);
        }
        let Some(cmd) = self.vim.ex_cmdline.as_mut() else {
            return;
        };
        let count = cmd.completion.items.len();
        if count == 0 {
            return;
        }
        if count == 1 {
            cmd.history_index = None;
            let item = cmd.apply_item(0);
            if item.as_ref().is_some_and(CompletionItem::enters_next_level) {
                self.refresh_ex_completions(true, window, cx);
            } else if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                cmd.completion.close();
            }
            return;
        }
        if cmd.completion.selected.is_none()
            && let Some(prefix) = common_completion_prefix(&cmd.completion.items, &cmd.input)
        {
            let range = cmd.completion.items[0].replace_range.clone();
            let start = range.start.min(cmd.input.len());
            let end = range.end.min(cmd.input.len());
            if prefix.len() > end.saturating_sub(start) {
                cmd.history_index = None;
                cmd.input.replace_range(start..end, &prefix);
                cmd.cursor = start + prefix.len();
                cmd.completion.dismissed_for = None;
                self.refresh_ex_completions(true, window, cx);
                return;
            }
        }
        cmd.completion.move_selection(forward);
    }

    fn handle_ex_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected_apply = self.vim.ex_cmdline.as_mut().and_then(|cmd| {
            let idx = cmd
                .completion
                .open
                .then_some(cmd.completion.selected)
                .flatten()?;
            cmd.apply_item(idx)
        });
        if let Some(item) = selected_apply
            && item.enters_next_level()
        {
            self.refresh_ex_completions(true, window, cx);
            cx.notify();
            return;
        }
        let Some(cmd) = self.vim.ex_cmdline.take() else {
            return;
        };
        self.execute_ex_cmdline(cmd, window, cx);
    }

    fn click_ex_completion(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cmd) = self.vim.ex_cmdline.as_mut() else {
            return;
        };
        let Some(item) = cmd.apply_item(index) else {
            return;
        };
        if item.enters_next_level() {
            self.refresh_ex_completions(true, window, cx);
            cx.notify();
            return;
        }
        let Some(cmd) = self.vim.ex_cmdline.take() else {
            return;
        };
        self.execute_ex_cmdline(cmd, window, cx);
    }

    fn execute_ex_cmdline(&mut self, cmd: ExCmdline, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = cmd.input.trim();
        if !trimmed.is_empty() {
            self.vim.ex_history.retain(|entry| entry != trimmed);
            self.vim.ex_history.insert(0, trimmed.to_owned());
            self.vim.ex_history.truncate(MAX_EX_HISTORY);
        }

        let parsed = parse_ex_command(&format!(":{}", cmd.input));
        let action = if let Some(file) = self.vim_source(window, cx) {
            let path = file.path.clone();
            let locked = self.file_editor_locked(file);
            let file = self.files.get_mut(&path).unwrap();
            let editable = !locked && file.editor.read(cx).is_editable();
            file.vim
                .execute_ex_action(&file.editor, editable, parsed, cmd.visual_rows, window, cx)
        } else {
            match parsed {
                ExAction::Workspace(action) => action,
                _ => source::Action::Handled,
            }
        };

        if !matches!(
            action,
            source::Action::Save
                | source::Action::SaveForce
                | source::Action::SaveAndClose
                | source::Action::SaveAndCloseForce
                | source::Action::SaveAs { .. }
                | source::Action::RenameFile(_)
                | source::Action::SetOption(_)
                | source::Action::SetFileType { .. }
        ) || self.active_file().is_some()
        {
            self.vim_source_action(action, window, cx);
        }
        cx.notify();
    }

    fn refresh_ex_completions(
        &mut self,
        force_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cmd) = self.vim.ex_cmdline.as_mut() else {
            return;
        };
        if !force_open && cmd.input.is_empty() {
            cmd.completion.close();
            return;
        }
        if !force_open && cmd.completion.dismissed_for.as_deref() == Some(cmd.input.as_str()) {
            return;
        }
        let context = parse_completion_context(&cmd.input, cmd.cursor);
        let should_open = force_open || !cmd.input.is_empty();
        cmd.completion.path_task = Task::ready(());

        match context {
            ParsedCompletionContext::None => {
                cmd.completion.close();
            }
            ParsedCompletionContext::Commands {
                query,
                replace_range,
            } => {
                let items = self.command_completions(&query, replace_range);
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.completion
                        .set_items(items, CompletionContextKind::Commands, should_open);
                }
            }
            ParsedCompletionContext::FileTypes {
                query,
                replace_range,
            } => {
                let items = self.filetype_completions(&query, replace_range, cx);
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.completion
                        .set_items(items, CompletionContextKind::FileTypes, should_open);
                }
            }
            ParsedCompletionContext::Options {
                query,
                replace_range,
            } => {
                let items = self.option_completions(&query, replace_range);
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.completion
                        .set_items(items, CompletionContextKind::Options, should_open);
                }
            }
            ParsedCompletionContext::Paths {
                query,
                replace_range,
            } => {
                self.refresh_ex_path_completions(query, replace_range, should_open, window, cx);
            }
        }
    }

    fn command_completions(&self, query: &str, replace_range: Range<usize>) -> Vec<CompletionItem> {
        let lower = query.to_ascii_lowercase();
        let mut prefix_matches = Vec::new();
        let mut substring_matches = Vec::new();
        for spec in COMMAND_SPECS {
            let item = CompletionItem {
                label: spec.name.to_owned(),
                insert_text: spec.name.to_owned(),
                replace_range: replace_range.clone(),
                detail: spec.desc.resolve(),
                kind: CompletionKind::Command {
                    takes_arg: spec.takes_arg,
                },
            };
            if lower.is_empty() || spec.name.starts_with(&lower) {
                let rank = u8::from(spec.name != lower);
                prefix_matches.push((rank, item));
            } else if spec.name.contains(&lower) {
                substring_matches.push((2u8, item));
            }
        }
        let mut ranked = if prefix_matches.is_empty() {
            substring_matches
        } else {
            prefix_matches
        };
        ranked.sort_by(|(r1, a), (r2, b)| r1.cmp(r2).then_with(|| a.label.cmp(&b.label)));
        ranked.into_iter().map(|(_, item)| item).collect()
    }

    fn option_completions(&self, query: &str, replace_range: Range<usize>) -> Vec<CompletionItem> {
        let lower = query.to_ascii_lowercase();
        let mut prefix_matches = Vec::new();
        let mut substring_matches = Vec::new();
        for spec in SET_OPTION_SPECS {
            let item = CompletionItem {
                label: spec.name.to_owned(),
                insert_text: spec.name.to_owned(),
                replace_range: replace_range.clone(),
                detail: spec.desc.resolve(),
                kind: CompletionKind::Option {
                    expects_value: spec.expects_value,
                },
            };
            if lower.is_empty() || spec.name.starts_with(&lower) {
                let rank = u8::from(spec.name != lower);
                prefix_matches.push((rank, item));
            } else if spec.name.contains(&lower) {
                substring_matches.push((2u8, item));
            }
        }
        let mut ranked = if prefix_matches.is_empty() {
            substring_matches
        } else {
            prefix_matches
        };
        ranked.sort_by(|(r1, a), (r2, b)| r1.cmp(r2).then_with(|| a.label.cmp(&b.label)));
        ranked.into_iter().map(|(_, item)| item).collect()
    }

    fn filetype_completions(
        &self,
        query: &str,
        replace_range: Range<usize>,
        cx: &App,
    ) -> Vec<CompletionItem> {
        let needle = query.trim().to_ascii_lowercase();
        let active_file = self.active_file();
        let (resources, active_override, detected_label) = match active_file {
            Some(file) => {
                let eff = self
                    .effective_detection_path(&file.path)
                    .unwrap_or(&file.path);
                (
                    self.source_resources(eff),
                    file.language_override.as_deref(),
                    self.auto_detected_language_display(&file.path, file.editor.read(cx).text()),
                )
            }
            None => (
                LanguageResources::for_file(self.repository.as_deref(), Path::new("")),
                None,
                SharedString::from("Plain Text"),
            ),
        };

        let mut ranked: Vec<(u8, String, CompletionItem)> = Vec::new();
        let push_if_match = |ranked: &mut Vec<(u8, String, CompletionItem)>,
                             id: &str,
                             label: &str,
                             aliases: &[String],
                             detail: String,
                             active: bool| {
            let id_lower = id.to_ascii_lowercase();
            let label_lower = label.to_ascii_lowercase();
            let rank = if needle.is_empty() {
                3
            } else if id_lower == needle || label_lower == needle {
                0
            } else if id_lower.starts_with(&needle) || label_lower.starts_with(&needle) {
                1
            } else if aliases
                .iter()
                .any(|a| a.to_ascii_lowercase().starts_with(&needle))
            {
                2
            } else if id_lower.contains(&needle)
                || label_lower.contains(&needle)
                || aliases
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(&needle))
            {
                3
            } else {
                return;
            };
            ranked.push((
                rank,
                id_lower,
                CompletionItem {
                    label: id.to_owned(),
                    insert_text: id.to_owned(),
                    replace_range: replace_range.clone(),
                    detail,
                    kind: CompletionKind::FileType { active },
                },
            ));
        };

        let auto_detail = t!(
            "language_picker.auto_detect",
            language = detected_label.as_ref()
        )
        .into_owned();
        push_if_match(
            &mut ranked,
            "auto",
            "Auto Detect",
            &["reset".to_owned()],
            auto_detail,
            active_file.is_some() && active_override.is_none(),
        );
        push_if_match(
            &mut ranked,
            "text",
            "Plain Text",
            &[
                "plain".to_owned(),
                "plaintext".to_owned(),
                "none".to_owned(),
            ],
            "Plain Text".to_owned(),
            active_override == Some("text"),
        );

        for option in resources.available_languages() {
            if option.id.eq_ignore_ascii_case("text") {
                continue;
            }
            let detail = if option.label.eq_ignore_ascii_case(&option.id) {
                String::new()
            } else {
                option.label.to_string()
            };
            let active = active_override == Some(option.id.as_str());
            push_if_match(
                &mut ranked,
                &option.id,
                &option.label,
                &option.aliases,
                detail,
                active,
            );
        }

        ranked.sort_by(|(r1, id1, _), (r2, id2, _)| r1.cmp(r2).then_with(|| id1.cmp(id2)));
        ranked.into_iter().map(|(_, _, item)| item).collect()
    }

    fn refresh_ex_path_completions(
        &mut self,
        query: String,
        replace_range: Range<usize>,
        should_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unescaped = unescape_ex_spaces(&query);
        let (dir_raw, name_prefix) = match unescaped.rfind(['/', std::path::MAIN_SEPARATOR]) {
            Some(idx) => (&unescaped[..=idx], &unescaped[idx + 1..]),
            None => ("", unescaped.as_str()),
        };
        let dir_raw = dir_raw.to_owned();
        let name_prefix = name_prefix.to_owned();

        if let Some(repo) = &self.repository
            && let Some(session) = &repo.ssh
        {
            let rel_dir = PathBuf::from(dir_raw.trim_start_matches("./").trim_end_matches('/'));
            let cached = repo.children.get(&rel_dir).cloned().or_else(|| {
                self.vim
                    .ex_cmdline
                    .as_ref()
                    .and_then(|cmd| cmd.completion.remote_dir_cache.get(&rel_dir).cloned())
            });
            if let Some(entries) = cached {
                let items =
                    self.build_remote_path_items(&entries, &dir_raw, &name_prefix, replace_range);
                if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                    cmd.completion
                        .set_items(items, CompletionContextKind::Paths, should_open);
                }
                return;
            }
            let session = session.clone();
            let request_dir = rel_dir.clone();
            let expected_input = self
                .vim
                .ex_cmdline
                .as_ref()
                .map(|cmd| cmd.input.clone())
                .unwrap_or_default();
            let task = cx.spawn_in(window, async move |this, cx| {
                let listing = cx
                    .background_spawn(async move {
                        session
                            .call::<std::collections::BTreeMap<PathBuf, Vec<crate::repository::Entry>>>(
                                Request::TreeDirectories(vec![request_dir.clone()]),
                            )
                            .ok()
                    })
                    .await;
                _ = this.update_in(cx, |this, _, cx| {
                    let entries = listing
                        .and_then(|mut map| map.remove(&rel_dir))
                        .unwrap_or_default();
                    let Some(cmd) = this.vim.ex_cmdline.as_mut() else {
                        return;
                    };
                    cmd.completion
                        .remote_dir_cache
                        .insert(rel_dir, entries.clone());
                    if cmd.input != expected_input {
                        return;
                    }
                    let items = this.build_remote_path_items(
                        &entries,
                        &dir_raw,
                        &name_prefix,
                        replace_range,
                    );
                    if let Some(cmd) = this.vim.ex_cmdline.as_mut() {
                        cmd.completion.set_items(
                            items,
                            CompletionContextKind::Paths,
                            should_open,
                        );
                    }
                    cx.notify();
                });
            });
            if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                cmd.completion.path_task = task;
            }
            return;
        }

        let Some(scan_dir) = self.resolve_completion_scan_dir(&dir_raw) else {
            if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
                cmd.completion.close();
            }
            return;
        };
        let expected_input = self
            .vim
            .ex_cmdline
            .as_ref()
            .map(|cmd| cmd.input.clone())
            .unwrap_or_default();
        let dir_raw_clone = dir_raw.clone();
        let name_prefix_clone = name_prefix.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let entries = cx
                .background_spawn(async move { scan_local_dir(&scan_dir, &name_prefix_clone) })
                .await;
            _ = this.update_in(cx, |this, _, cx| {
                let Some(cmd) = this.vim.ex_cmdline.as_ref() else {
                    return;
                };
                if cmd.input != expected_input {
                    return;
                }
                let items = this.build_local_path_items(
                    entries,
                    &dir_raw_clone,
                    &name_prefix,
                    replace_range,
                );
                if let Some(cmd) = this.vim.ex_cmdline.as_mut() {
                    cmd.completion
                        .set_items(items, CompletionContextKind::Paths, should_open);
                }
                cx.notify();
            });
        });
        if let Some(cmd) = self.vim.ex_cmdline.as_mut() {
            cmd.completion.path_task = task;
        }
    }

    fn resolve_completion_scan_dir(&self, dir_raw: &str) -> Option<PathBuf> {
        let home = self.ex_home_dir();
        let expanded = if dir_raw == "~/" {
            home?
        } else if let Some(rest) = dir_raw.strip_prefix("~/") {
            home?.join(rest)
        } else {
            PathBuf::from(dir_raw)
        };
        if let Some(repo) = &self.repository {
            let abs = if expanded.is_absolute() {
                expanded
            } else {
                repo.root.join(expanded)
            };
            let normalized = normalize_lexical_path(&abs);
            let canonical_dir = normalized.canonicalize().ok()?;
            let repo_root = repo
                .root
                .canonicalize()
                .unwrap_or_else(|_| repo.root.clone());
            let rel = canonical_dir.strip_prefix(&repo_root).ok()?;
            if rel.components().any(|c| c.as_os_str() == ".git") {
                return None;
            }
            return Some(canonical_dir);
        }

        let active = self.tabs.active();
        let base = active
            .and_then(|active| {
                if untitled::is_untitled(active) {
                    self.standalone_state
                        .untitled_destinations
                        .get(active)
                        .and_then(|dest| dest.parent())
                        .map(Path::to_path_buf)
                } else {
                    active.parent().map(Path::to_path_buf)
                }
            })
            .or_else(|| self.ex_home_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
        Some(normalize_lexical_path(&abs))
    }

    fn build_remote_path_items(
        &self,
        entries: &[crate::repository::Entry],
        dir_raw: &str,
        name_prefix: &str,
        replace_range: Range<usize>,
    ) -> Vec<CompletionItem> {
        let show_hidden = name_prefix.starts_with('.');
        let lower = name_prefix.to_ascii_lowercase();
        let mut raw_entries = Vec::new();
        for entry in entries {
            let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == ".git" || (!show_hidden && name.starts_with('.')) {
                continue;
            }
            if !lower.is_empty() && !name.to_ascii_lowercase().contains(&lower) {
                continue;
            }
            raw_entries.push((name.to_owned(), entry.directory, entry.path.clone()));
        }
        self.finish_path_items(raw_entries, dir_raw, name_prefix, replace_range)
    }

    fn build_local_path_items(
        &self,
        entries: Vec<(String, bool, PathBuf)>,
        dir_raw: &str,
        name_prefix: &str,
        replace_range: Range<usize>,
    ) -> Vec<CompletionItem> {
        self.finish_path_items(entries, dir_raw, name_prefix, replace_range)
    }

    fn finish_path_items(
        &self,
        entries: Vec<(String, bool, PathBuf)>,
        dir_raw: &str,
        name_prefix: &str,
        replace_range: Range<usize>,
    ) -> Vec<CompletionItem> {
        let lower = name_prefix.to_ascii_lowercase();
        let repo_root = self
            .repository
            .as_ref()
            .filter(|repo| repo.ssh.is_none())
            .map(|repo| {
                repo.root
                    .canonicalize()
                    .unwrap_or_else(|_| repo.root.clone())
            });
        let mut ranked = Vec::new();
        for (name, is_dir, full_or_rel_path) in entries {
            let name_lower = name.to_ascii_lowercase();
            let rank = if name_prefix.is_empty() {
                2
            } else if name.starts_with(name_prefix) {
                0
            } else if name_lower.starts_with(&lower) {
                1
            } else if name_lower.contains(&lower) {
                2
            } else {
                continue;
            };
            let suffix = if is_dir { "/" } else { "" };
            let label = format!("{name}{suffix}");
            let insert_text = escape_ex_spaces(&format!("{dir_raw}{label}"));
            let tab_key = if let Some(root) = &repo_root {
                full_or_rel_path
                    .strip_prefix(root)
                    .unwrap_or(&full_or_rel_path)
                    .to_path_buf()
            } else {
                full_or_rel_path.clone()
            };
            let open_tab = !is_dir
                && (self.tabs.index(&tab_key).is_some()
                    || self
                        .standalone_state
                        .untitled_destinations
                        .values()
                        .any(|dest| *dest == full_or_rel_path));
            let detail = if is_dir {
                t!("vim.ex_directory").into_owned()
            } else if open_tab {
                t!("vim.ex_open_tab").into_owned()
            } else {
                String::new()
            };
            let kind = if is_dir {
                CompletionKind::Directory
            } else {
                CompletionKind::File {
                    path: tab_key,
                    open_tab,
                }
            };
            ranked.push((
                (rank, !is_dir, name_lower),
                CompletionItem {
                    label,
                    insert_text,
                    replace_range: replace_range.clone(),
                    detail,
                    kind,
                },
            ));
        }
        ranked.sort_by(|(k1, _), (k2, _)| k1.cmp(k2));
        ranked.truncate(MAX_PATH_COMPLETIONS);
        ranked.into_iter().map(|(_, item)| item).collect()
    }

    pub(in crate::workspace) fn vim_ex_completion_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.config.current().keyboard.vim_mode || self.view != WorkspaceView::Editor {
            return None;
        }
        let cmd = self.vim.ex_cmdline.as_ref()?;
        if !cmd.completion.open || cmd.completion.items.is_empty() || !cmd.focus.is_focused(window)
        {
            return None;
        }
        let colors = Palette::for_mode(cx.theme().mode);
        let code_font = ui_code_font(cx);
        let ui_size = super::super::text_base_size(cx);
        let items = cmd.completion.items.clone();
        let count = items.len();
        let selected = cmd.completion.selected;
        let scroll = cmd.completion.scroll.clone();
        let header_label = match cmd.completion.context_kind {
            CompletionContextKind::Commands => t!("vim.ex_commands"),
            CompletionContextKind::Paths => t!("vim.ex_paths"),
            CompletionContextKind::FileTypes => t!("vim.ex_filetypes"),
            CompletionContextKind::Options => t!("vim.ex_options"),
        };
        let list_height = (COMPLETION_ROW_HEIGHT * count as f32).min(COMPLETION_MAX_HEIGHT);
        let width = COMPLETION_WIDTH.min(window.viewport_size().width - px(24.));
        let workspace = cx.weak_entity();
        let associations = self.config.file_associations.clone();
        let repository = self.repository.clone();

        let list = uniform_list("vim-ex-completion-list", count, move |range, _, _| {
            range
                .filter_map(|index| {
                    let item = items.get(index)?.clone();
                    let is_selected = selected == Some(index);
                    let workspace = workspace.clone();
                    let row_icon = match &item.kind {
                        CompletionKind::Directory => icon(
                            IconName::Folder,
                            if is_selected {
                                colors.accent
                            } else {
                                colors.muted
                            },
                            14.,
                        ),
                        CompletionKind::File { path, .. } => file_icons::file_type_icon(
                            repository.as_deref(),
                            &associations,
                            path,
                            None,
                            colors,
                            14.,
                        ),
                        CompletionKind::FileType { active } => icon(
                            if *active {
                                IconName::Check
                            } else {
                                IconName::Code
                            },
                            if *active || is_selected {
                                colors.accent
                            } else {
                                colors.muted
                            },
                            14.,
                        ),
                        CompletionKind::Option { .. } => icon(
                            IconName::Settings2,
                            if is_selected {
                                colors.accent
                            } else {
                                colors.muted
                            },
                            14.,
                        ),
                        CompletionKind::Command { .. } => icon(
                            IconName::Terminal,
                            if is_selected {
                                colors.accent
                            } else {
                                colors.muted
                            },
                            14.,
                        ),
                    };
                    let detail_color = match &item.kind {
                        CompletionKind::File { open_tab: true, .. }
                        | CompletionKind::FileType { active: true } => colors.accent,
                        _ => colors.muted,
                    };
                    Some(
                        h_flex()
                            .id(("vim-ex-completion-item", index))
                            .debug_selector(move || format!("vim-ex-completion-item:{index}"))
                            .w_full()
                            .h(COMPLETION_ROW_HEIGHT)
                            .px_2()
                            .gap_2()
                            .rounded(px(5.))
                            .items_center()
                            .cursor_pointer()
                            .when(is_selected, |row| row.bg(colors.accent.opacity(0.14)))
                            .hover(|row| row.bg(colors.hover))
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.click_ex_completion(index, window, cx);
                                });
                                cx.stop_propagation();
                            })
                            .child(row_icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(code_font.clone())
                                    .text_size(px(ui_size - 0.5))
                                    .text_color(if is_selected {
                                        colors.accent
                                    } else {
                                        colors.ink
                                    })
                                    .child(item.label),
                            )
                            .when(!item.detail.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(ui_size - 1.))
                                        .text_color(detail_color)
                                        .child(item.detail),
                                )
                            }),
                    )
                })
                .collect::<Vec<_>>()
        })
        .w_full()
        .h(list_height)
        .track_scroll(&scroll);

        let popup_bounds = cmd.completion.popup_bounds.clone();
        let panel = v_flex()
            .id("vim-ex-completion")
            .debug_selector(|| "vim-ex-completion".into())
            .occlude()
            .popover_style(cx)
            .w(width)
            .p_1()
            .gap_1()
            .on_prepaint(move |bounds, _, _| {
                popup_bounds.set(Some(bounds));
            })
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .justify_between()
                    .items_center()
                    .text_size(px(ui_size - 1.5))
                    .text_color(colors.muted)
                    .child(format!("{header_label} · {count}"))
                    .child(div().font_family(ui_code_font(cx)).child("Tab  ↑↓  ↵")),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(list_height)
                    .child(list)
                    .child(div().absolute().inset_0().child(popup_scrollbar(&scroll))),
            );

        Some(
            deferred(
                div()
                    .absolute()
                    .left(px(12.))
                    .bottom(px(super::STATUS_HEIGHT + 8.))
                    .child(panel),
            )
            .with_priority(gpui_base::POPUP_PRIORITY - 1),
        )
    }
}

fn scan_local_dir(dir: &Path, name_prefix: &str) -> Vec<(String, bool, PathBuf)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let show_hidden = name_prefix.starts_with('.');
    let lower = name_prefix.to_ascii_lowercase();
    let mut entries = Vec::new();
    for entry in read.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == ".git" || (!show_hidden && name_str.starts_with('.')) {
            continue;
        }
        if !lower.is_empty() && !name_str.to_ascii_lowercase().contains(&lower) {
            continue;
        }
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| {
                if ft.is_symlink() {
                    path.is_dir()
                } else {
                    ft.is_dir()
                }
            })
            .unwrap_or(false);
        entries.push((name_str.to_owned(), is_dir, path));
    }
    entries
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.is_absolute() {
                    normalized.push(component);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}

fn unescape_ex_spaces(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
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
    out
}

fn escape_ex_spaces(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == ' ' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn common_completion_prefix(items: &[CompletionItem], input: &str) -> Option<String> {
    let first = items.first()?;
    let range = &first.replace_range;
    if items.iter().any(|item| item.replace_range != *range) {
        return None;
    }
    let mut prefix = first.insert_text.as_str();
    for item in items.iter().skip(1) {
        let len = prefix
            .char_indices()
            .zip(item.insert_text.chars())
            .take_while(|((_, a), b)| a == b)
            .map(|((i, a), _)| i + a.len_utf8())
            .last()
            .unwrap_or(0);
        prefix = &prefix[..len];
        if prefix.is_empty() {
            return None;
        }
    }
    let current = input.get(range.start..range.end).unwrap_or("");
    (prefix.len() > current.len()).then(|| prefix.to_owned())
}

fn prev_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx == 0 {
        return 0;
    }
    idx -= 1;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    if idx >= s.len() {
        return s.len();
    }
    idx += 1;
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn is_cmdline_paste(key: &Keystroke) -> bool {
    if key.key == "insert"
        && key.modifiers
            == (Modifiers {
                shift: true,
                ..Modifiers::none()
            })
    {
        return true;
    }
    let paste_mods = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Modifiers::none()
        }
    } else {
        Modifiers {
            control: true,
            ..Modifiers::none()
        }
    };
    key.modifiers == paste_mods && key.key.eq_ignore_ascii_case("v")
}
