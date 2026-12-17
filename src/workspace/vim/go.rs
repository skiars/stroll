use gpui::*;

use super::{GoCommand, GoScope, Workspace};
use crate::workspace::{SourcePosition, WorkspaceView};

impl Workspace {
    pub(super) fn vim_go_scope(&self, window: &Window, cx: &App) -> Option<GoScope> {
        if let Some(file) = self.vim_source(window, cx) {
            let editor = file.editor.read(cx);
            return (file.vim.accepts_leader()
                && !editor.is_composing()
                && !editor.completion_menu_state().open
                && !editor.code_action_menu_state().open)
                .then_some(GoScope::Source);
        }
        if self.vim_reader(window, cx).is_some() {
            return Some(GoScope::Reader);
        }
        if self.vim_non_text_preview_focused(window) && self.tabs.paths().len() > 1 {
            return Some(GoScope::Preview);
        }
        if self.view == WorkspaceView::Git
            && let Some(panel) = &self.git
        {
            let panel = panel.read(cx);
            if panel.vim_diff_accepts_leader(window, cx) {
                return Some(GoScope::Diff);
            }
            if panel.vim_changed_file(window, cx).is_some() {
                return Some(GoScope::ChangedFiles);
            }
        }
        if self.agent_transcript_focused(window, cx) {
            return Some(GoScope::AgentTranscript);
        }
        None
    }

    pub(super) fn vim_go_available(
        &self,
        scope: GoScope,
        command: GoCommand,
        window: &Window,
        cx: &App,
    ) -> bool {
        match (scope, command) {
            (GoScope::Source, GoCommand::Top)
            | (GoScope::Reader, GoCommand::Top | GoCommand::File)
            | (GoScope::Diff, GoCommand::Top)
            | (GoScope::ChangedFiles, GoCommand::File)
            | (GoScope::AgentTranscript, GoCommand::Top) => true,
            (GoScope::Source | GoScope::Reader | GoScope::Preview, GoCommand::Tab(_)) => {
                self.view == WorkspaceView::Editor && self.tabs.paths().len() > 1
            }
            (GoScope::Source, command) => self.vim_source(window, cx).is_some_and(|file| {
                let editor = file.editor.read(cx);
                match command {
                    GoCommand::Definition => editor.context_menu_capabilities().has_definition(),
                    GoCommand::References => {
                        !file.missing
                            && file
                                .language_server
                                .as_ref()
                                .is_some_and(|server| server.document.supports_references())
                    }
                    GoCommand::Comment => {
                        !file.vim.mode().visual()
                            && !self.file_editor_locked(file)
                            && editor.is_editable()
                    }
                    GoCommand::Join => !self.file_editor_locked(file) && editor.is_editable(),
                    _ => false,
                }
            }),
            (GoScope::Diff, GoCommand::Definition | GoCommand::Join) => {
                self.git.as_ref().is_some_and(|panel| {
                    panel
                        .read(cx)
                        .vim_diff_go_available(command == GoCommand::Join, window, cx)
                })
            }
            (GoScope::Diff, GoCommand::File) => self
                .git
                .as_ref()
                .is_some_and(|panel| panel.read(cx).vim_diff_has_file(window, cx)),
            (GoScope::ChangedFiles, GoCommand::Docs) => self.git.as_ref().is_some_and(|panel| {
                panel
                    .read(cx)
                    .vim_changed_file(window, cx)
                    .is_some_and(|path| crate::docs::is_markdown(std::path::Path::new(path)))
            }),
            _ => false,
        }
    }

    pub(super) fn run_vim_go(
        &mut self,
        scope: GoScope,
        command: GoCommand,
        stroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (scope, command) {
            (GoScope::Source | GoScope::Reader | GoScope::Preview, GoCommand::Tab(forward)) => {
                self.cycle_tabs(forward, window, cx);
            }
            (GoScope::AgentTranscript, GoCommand::Top) => {
                self.agent_panel
                    .transcript_view
                    .update(cx, |view, cx| view.scroll_to_top(cx));
            }
            (GoScope::Reader, GoCommand::Top) => {
                if let Some(reader) = self.vim_reader(window, cx) {
                    reader.update(cx, |reader, cx| {
                        reader.vim_key(stroke, Some('g'), true, true, window, cx);
                    });
                }
            }
            (GoScope::Reader, GoCommand::File) => {
                if let Some(reader) = self.vim_reader(window, cx) {
                    let reader = reader.read(cx);
                    let path = reader.path.clone();
                    let line = reader.session_position(cx).and_then(|position| {
                        let offset = position
                            .line
                            .map(|line| line.source_offset)
                            .or(position.source_offset)?;
                        let source = reader.source_text();
                        let bytes = source.as_bytes().get(..offset)?;
                        u32::try_from(bytes.iter().filter(|&&byte| byte == b'\n').count()).ok()
                    });
                    let from = self
                        .editor_preview_history_location(window, cx)
                        .unwrap_or_else(|| self.locator_history_origin(window, cx));
                    let position =
                        line.map(|line| SourcePosition::Lsp(lsp_types::Position::new(line, 0)));
                    self.open_source_jump(path, position, from, window, cx);
                }
            }
            (GoScope::Diff | GoScope::ChangedFiles, GoCommand::File | GoCommand::Docs) => {
                if let Some(panel) = self.git.clone() {
                    panel.update(cx, |panel, cx| {
                        panel.vim_open_git_file(command == GoCommand::Docs, window, cx);
                    });
                }
            }
            (GoScope::Source, _) => {
                let Some(file) = self.vim_source(window, cx) else {
                    return;
                };
                let origin = self.source_location(cx);
                let path = file.path.clone();
                let locked = self.file_editor_locked(file);
                let file = self.files.get_mut(&path).unwrap();
                let prefix = ["g", "c"];
                let prefix = if command == GoCommand::Comment {
                    &prefix[..]
                } else {
                    &prefix[..1]
                };
                let keys = prefix.iter().map(|key| Keystroke::parse(key).unwrap());
                let mut pending_action = None;
                let mut jumped = false;
                for key in keys.chain(std::iter::once(stroke.clone())) {
                    if let Some(action) =
                        file.vim
                            .key_down(&file.editor, locked, &key, file.wrap, window, cx)
                    {
                        jumped |= file.vim.take_recorded_jump().is_some();
                        if !matches!(action, super::source::Action::Handled) {
                            pending_action = Some(action);
                            break;
                        }
                    }
                }
                if let Some(action) = pending_action {
                    self.vim_source_action(action, window, cx);
                }
                if jumped {
                    self.record_source_jump(origin, cx);
                }
            }
            (GoScope::Diff, _) => {
                let Some(panel) = self.git.clone() else {
                    return;
                };
                let focus = window.focused(cx);
                let stroke = stroke.clone();
                // Projected edits read the workspace's live buffers.
                window.defer(cx, move |window, cx| {
                    if window.focused(cx) == focus {
                        panel.update(cx, |panel, cx| {
                            panel.vim_diff_key(&Keystroke::parse("g").unwrap(), window, cx);
                            panel.vim_diff_key(&stroke, window, cx);
                        });
                    }
                });
            }
            _ => {}
        }
    }
}
