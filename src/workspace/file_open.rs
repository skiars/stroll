use super::*;

pub(super) const EDITOR_JUMP_CONTEXT_LINES: usize = 5;

pub(in crate::workspace) enum FileOpen {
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
    pub(in crate::workspace) fn is_image_browse(&self) -> bool {
        matches!(
            self,
            Self::ImageBrowse | Self::DocumentLink { line: None, .. }
        )
    }
}

pub(in crate::workspace) enum SourcePosition {
    Lsp(lsp_types::Position),
    Terminal(Option<lsp_types::Position>),
    MarkdownFragment(String),
    Diff(DiffSource),
}

pub(in crate::workspace) struct DiffSource {
    pub(in crate::workspace) row: usize,
    pub(in crate::workspace) snapshot: Option<Task<Option<Rope>>>,
}

pub(super) fn map_diff_source_row(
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

pub(super) fn reveal_editor_range(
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

pub(super) fn flash_editor_range(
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

pub(in crate::workspace) type ReviewBufferCallback =
    Box<dyn FnOnce(&mut Workspace, Result<()>, &mut Window, &mut Context<Workspace>)>;

#[derive(Clone)]
pub(in crate::workspace) struct FileBuffer {
    pub(in crate::workspace) document: Document,
    pub(in crate::workspace) text: Rope,
    pub(in crate::workspace) saved: Rope,
    pub(in crate::workspace) lsp_config: Option<Arc<crate::language::worktree::WorktreeLsp>>,
}

impl FileBuffer {
    pub(in crate::workspace) fn new(mut document: Document) -> Self {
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

    pub(in crate::workspace) fn with_project(
        mut self,
        repo: &Repository,
        path: &Path,
    ) -> (Self, Option<ServerProject>) {
        let config = repo.worktree_lsp.read().unwrap().clone();
        let language = initial_shebang_lsp_language(Some(repo), path, &self.text);
        let project = ServerProject::with_config(repo, path, &config, language.as_deref());
        self.lsp_config = Some(config);
        (self, project)
    }
}

impl Workspace {
    pub(super) fn resolve_local_link_path(&self, path: PathBuf) -> Result<PathBuf> {
        if !path.is_absolute() {
            Ok(path)
        } else if let Some(repo) = &self.repository {
            repo.local_file_key(&path)
        } else {
            crate::repository::canonical_local_file(&path)
        }
    }

    pub(super) fn fragment_source_position(
        is_markdown: bool,
        fragment: String,
    ) -> Option<SourcePosition> {
        if let Some((line_str, col_str)) = fragment.split_once(',')
            && let Some(line) = docs::single_line_fragment(line_str)
            && let Some(column) = col_str.parse::<u32>().ok().and_then(|c| c.checked_sub(1))
        {
            return Some(SourcePosition::Lsp(lsp_types::Position::new(line, column)));
        }
        if let Some(line) = docs::line_fragment(&fragment) {
            return Some(SourcePosition::Lsp(lsp_types::Position::new(line, 0)));
        }
        is_markdown.then_some(SourcePosition::MarkdownFragment(fragment))
    }

    pub(super) fn open_file(
        &mut self,
        path: PathBuf,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository_ui.opening.is_none() && !self.tab_bar.confirming_close {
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

    pub(super) fn cancel_file_open(&mut self) {
        self.file_task = Task::ready(());
        self.loading_file = None;
    }

    pub(super) fn request_file(
        &mut self,
        path: PathBuf,
        request: FileOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(request, FileOpen::Startup | FileOpen::Restore { .. }) {
            if self
                .tree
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
            && !(self.standalone_state.standalone
                && (path.is_absolute() || untitled::is_untitled(&path)))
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
                        let defer_preview = matches!(
                            request,
                            FileOpen::Tree { preview: true }
                                | FileOpen::Select { preview: true, .. }
                        );
                        if defer_preview {
                            this.lsp.preview_lsp_debounce = Some(path.clone());
                        }
                        this.install_editor_load(&path, load, window, cx);
                        this.select_loaded_file(path, request, window, cx);
                        this.lsp.preview_lsp_debounce = None;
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

    pub(super) fn select_loaded_file(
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
            FileOpen::Locate { position, .. } => (true, None, position, None),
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
                        toast::transient_info(
                            window,
                            cx,
                            t!("docs.fragment_missing", fragment = fragment),
                        );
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
                toast::transient_info(window, cx, t!("locator.stale"));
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

    pub(super) fn prepare_file_diff_position(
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

    pub(super) fn reveal_diff_source(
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

    pub(super) fn reveal_diff_row(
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

    pub(super) fn select_file_tab(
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
        let preview = preview && !self.standalone_state.standalone && !self.tab_is_dirty(path);
        if let Some(replaced) = self.tabs.open(path.to_owned(), preview) {
            if let Some(mut old) = self.files.remove(&replaced) {
                Self::detach_open_file_lsp(&mut old, cx);
            }
            self.lsp.external_origins.remove(&replaced);
            self.large_files.remove(&replaced);
            self.file_information.remove(&replaced);
            self.remove_image_tab(&replaced, window);
            self.forget_editor_preview(&replaced);
            self.forget_lean_infoview(&replaced);
            self.sync_lsp_registry(cx);
        }
        self.finish_tab_selection_with_options(
            previous.as_deref(),
            tree_preview.unwrap_or(self.tree.tree_keyboard_path == path),
            reveal_tree,
            window,
            cx,
        );
    }

    pub(super) fn load_file_buffer(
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

    pub(super) fn ensure_review_buffer(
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
                        let attach_only = !this.should_auto_start_review_lsp(cx);
                        this.install_file_with_options(
                            &path,
                            buffer,
                            project,
                            attach_only,
                            window,
                            cx,
                        );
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

    pub(super) fn source_resources(
        &self,
        path: &Path,
    ) -> &crate::language::resources::LanguageResources {
        crate::language::resources::LanguageResources::for_file(self.repository.as_deref(), path)
    }

    pub(super) fn effective_detection_path<'a>(&'a self, path: &'a Path) -> Option<&'a Path> {
        if untitled::is_untitled(path) {
            self.standalone_state
                .untitled_destinations
                .get(path)
                .map(PathBuf::as_path)
        } else {
            Some(path)
        }
    }

    pub(super) fn detect_language(&self, path: &Path, source: &Rope) -> DetectedLanguage {
        let eff = self.effective_detection_path(path);
        let resources = self.source_resources(eff.unwrap_or(path));
        let base = self.detect_base_language(eff, resources, source);
        if let Some(eff) = eff
            && let Some((id, syntax)) = self.associated_highlight(eff)
        {
            return DetectedLanguage {
                id: id.to_owned(),
                editor_language: base.id,
                syntax,
                display: resources.display_name_for_id(id),
            };
        }
        base
    }

    fn detect_base_language(
        &self,
        eff: Option<&Path>,
        resources: &crate::language::resources::LanguageResources,
        source: &Rope,
    ) -> DetectedLanguage {
        if let Some(eff) = eff {
            if let Some((id, syntax)) = resources.for_path_with_id(eff) {
                return DetectedLanguage {
                    id: id.to_owned(),
                    editor_language: id.to_owned(),
                    syntax,
                    display: resources.display_name_for_id(id),
                };
            }
            let builtin = language_for(eff);
            if builtin != "text" {
                return DetectedLanguage {
                    id: builtin.to_owned(),
                    editor_language: builtin.to_owned(),
                    syntax: resources.syntax_for_language(builtin),
                    display: resources.display_name_for_id(builtin),
                };
            }
        }
        if eff.is_none_or(|path| path.extension().is_none()) {
            let first_line = first_line_of(source);
            if let Some((id, syntax)) = resources.for_first_line(&first_line) {
                return DetectedLanguage {
                    id: id.to_owned(),
                    editor_language: id.to_owned(),
                    syntax,
                    display: resources.display_name_for_id(id),
                };
            }
            if let Some(shebang) = gpui_component::highlighter::shebang_language(&first_line) {
                return DetectedLanguage {
                    id: shebang.to_owned(),
                    editor_language: shebang.to_owned(),
                    syntax: resources.syntax_for_language(shebang),
                    display: resources.display_name_for_id(shebang),
                };
            }
        }
        if let Some((id, syntax)) = resources.for_modeline_source(source) {
            return DetectedLanguage {
                id: id.to_owned(),
                editor_language: id.to_owned(),
                syntax,
                display: resources.display_name_for_id(id),
            };
        }
        DetectedLanguage {
            id: "text".to_owned(),
            editor_language: "text".to_owned(),
            syntax: SharedString::from("text"),
            display: SharedString::from("Plain Text"),
        }
    }

    pub(super) fn source_language(&self, path: &Path, source: &Rope) -> SharedString {
        self.detect_language(path, source).syntax
    }

    pub(super) fn associated_highlight(&self, path: &Path) -> Option<(&str, SharedString)> {
        associated_highlight(
            &self.config.file_associations,
            self.source_resources(path),
            path,
        )
    }

    pub(super) fn path_highlight_override(&self, path: &Path) -> Option<SharedString> {
        self.associated_highlight(path)
            .map(|(_, syntax)| syntax)
            .or_else(|| self.source_resources(path).for_path(path))
            .or_else(|| {
                let language = language_for(path);
                (language != "text")
                    .then(|| self.source_resources(path).syntax_for_language(language))
            })
    }

    pub(super) fn install_large_file(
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

    pub(super) fn active_large_file(&self) -> Option<(&Path, &Entity<large_file::LargeFileView>)> {
        let path = self.tabs.active()?;
        Some((path, self.large_files.get(path)?))
    }

    pub(super) fn install_file(
        &mut self,
        path: &Path,
        buffer: FileBuffer,
        project: Option<ServerProject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_file_with_options(path, buffer, project, false, window, cx);
    }

    pub(super) fn install_file_with_options(
        &mut self,
        path: &Path,
        buffer: FileBuffer,
        project: Option<ServerProject>,
        attach_only: bool,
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
        let detected = lexical_kind
            .is_none()
            .then(|| self.detect_language(path, &buffer.text));
        let detected_id: SharedString = if let Some(kind) = lexical_kind {
            SharedString::from(kind.language_id())
        } else {
            SharedString::from(detected.as_ref().unwrap().id.clone())
        };
        let editor_language: SharedString = if let Some(kind) = lexical_kind {
            SharedString::from(kind.language_id())
        } else {
            SharedString::from(detected.as_ref().unwrap().editor_language.clone())
        };
        let syntax = if !use_syntax {
            None
        } else {
            detected.as_ref().and_then(|detected| {
                (detected.syntax.as_ref() != detected.editor_language.as_str())
                    .then(|| detected.syntax.clone())
            })
        };
        if !large_file {
            let eff = self.effective_detection_path(path).unwrap_or(path);
            self.source_resources(eff)
                .configure_editor_for_id(&detected_id, cx);
        }
        if self.standalone_state.standalone && !untitled::is_untitled(path) {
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
            .unwrap_or_else(|| {
                !large_file
                    && self
                        .config
                        .current()
                        .editor
                        .effective_soft_wrap(&detected_id)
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
        let project = if large_file {
            None
        } else if path.is_absolute()
            && let Some(origin) = self.lsp.external_origins.get(path)
        {
            Some(origin.clone())
        } else if stale_project {
            None
        } else {
            project
        };
        let FileBuffer {
            mut document,
            text,
            saved,
            ..
        } = buffer;
        let committed_invalid_utf8 = document.take_editor_invalid_utf8();
        let resolved_indent = crate::indentation::resolve_indentation(
            &self.config.current().editor,
            &detected_id,
            &text,
        );
        let render_whitespace = self.config.current().editor.render_whitespace.to_editor();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .progressive_wrap()
                .line_clipboard()
                .line_commands()
                .navigable_overview_ruler()
                .language(editor_language)
                .folding(!large_file)
                .soft_wrap(wrap)
                .line_number(line_numbers)
                .render_whitespace(render_whitespace)
                .tab_size(resolved_indent.tab)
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
                && (detected_id == "markdown"
                    || self
                        .effective_detection_path(path)
                        .is_some_and(docs::is_markdown))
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
        let lean_gutter = super::lean_gutter::LeanGutterState::new(&editor, cx);
        let conflict = conflict_editor::ConflictBufferState::new(&editor, cx);
        let inlay_hints = inlay_hints::InlayHints::new(&editor, cx);
        inlay_hints.set_enabled(!large_file && self.config.current().editor.inlay_hints, cx);
        let diagnostic_settler = Rc::new(RefCell::new(
            super::language_service::DiagnosticSettler::default(),
        ));
        {
            let weak_workspace = cx.weak_entity();
            let path_owned = path.to_owned();
            diagnostic_settler.borrow_mut().set_on_flush(move |cx| {
                let weak_workspace = weak_workspace.clone();
                let path_owned = path_owned.clone();
                cx.defer(move |cx| {
                    _ = weak_workspace.update(cx, |this, cx| {
                        this.sync_lean_gutter_indicators(&path_owned, cx);
                    });
                });
            });
        }
        let changes = cx.subscribe_in(
            &editor,
            window,
            move |this, editor, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.editor_changed(editor.clone(), window, cx),
                InputEvent::Focus if this.config.current().keyboard.vim_mode => cx.notify(),
                InputEvent::Blur => {
                    if this.config.current().keyboard.vim_mode {
                        this.cancel_vim_keys(cx);
                        cx.notify();
                    }
                    if let Some(path) = this
                        .files
                        .values()
                        .find(|file| &file.editor == editor)
                        .map(|file| file.path.clone())
                    {
                        this.auto_save_on_focus_change(vec![path], window, cx);
                    }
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
                InputEvent::GutterIconClick(action) => {
                    if let Some(path) = this
                        .files
                        .values()
                        .find(|file| &file.editor == editor)
                        .map(|file| file.path.clone())
                    {
                        this.handle_lean_gutter_icon_click(&path, *action, window, cx);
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
                detected_language: detected_id,
                _shebang_lsp_task: Task::ready(()),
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
                lsp_folding_task: Task::ready(()),
                auto_save_task: Task::ready(()),
                diagnostic_settler,
                lean_gutter,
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
                line_numbers,
                indentation_override: None,
                indentation_source: resolved_indent.source,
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
            if attach_only {
                self.attach_file_if_service_running(path, cx);
            } else {
                self.refresh_file_language_service(path, cx);
            }
            if stale_project && !attach_only {
                self.resolve_file_language_service(path, cx);
            }
        }
        if self.standalone_state.standalone && !untitled::is_untitled(path) {
            self.sync_standalone_watcher(window, cx);
        }
    }

    pub(super) fn restore_active_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_active_file_with_options(None, false, window, cx);
    }

    pub(super) fn restore_active_file_preserving_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_active_file_with_options(None, true, window, cx);
    }

    pub(super) fn restore_active_file_with_options(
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

    pub(super) fn language_source_path(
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

    pub(super) fn open_definition(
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
        let origin_project = self
            .active_file()
            .and_then(|file| file.server_project.clone())
            .or_else(|| {
                (self.view == WorkspaceView::Git).then(|| {
                    self.git.as_ref().and_then(|panel| {
                        let panel = panel.read(cx);
                        panel.review_origin_file_path().and_then(|row_path| {
                            self.files
                                .get(Path::new(row_path))
                                .and_then(|file| file.server_project.clone())
                        })
                    })
                })?
            });
        let Some(path) = path else {
            toast::info(window, cx, t!("workspace.external_definition"));
            return;
        };
        if path.is_absolute()
            && let Some(reused) = origin_project
                .as_ref()
                .and_then(|origin| origin.reuse_for_external(&path, None))
        {
            self.lsp.external_origins.insert(path.clone(), reused);
        }
        if !has_position
            && self.standalone_state.standalone
            && self.standalone_active_path() != Some(path.as_path())
        {
            self.open_local_window(path, fragment.map(|value| value.into_owned()), window, cx);
            return;
        }
        if self.view == WorkspaceView::Git {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }

        let position = fragment
            .and_then(|fragment| {
                Self::fragment_source_position(docs::is_markdown(&path), fragment.into_owned())
            })
            .or_else(|| {
                params
                    .selection
                    .map(|range| SourcePosition::Lsp(range.start))
            });
        self.request_file(
            path,
            FileOpen::Select {
                preview: true,
                position,
            },
            window,
            cx,
        );
    }

    pub(super) fn editor_changed(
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
        if self.standalone_state.standalone {
            file.dirty = file.has_unsaved_changes();
            file.revision += 1;
            file.pending_draft = true;
            let path = path.clone();
            let revision = file.revision;
            let editor = editor.clone();
            if let Some(resync_path) = resync {
                self.sync_document_paths(vec![resync_path], window, cx);
            }
            self.schedule_draft_write(window, cx);
            self.schedule_auto_save_delay(path.clone(), window, cx);
            self.refresh_auto_language(&path, true, window, cx);
            self.schedule_lsp_folding_refresh(&path, 250, cx);
            self.schedule_lean_symbols_refresh(&path, 250, cx);
            self.on_lean_file_edited(&path, revision);
            self.refresh_lean_infoview(&editor, false, cx);
            cx.notify();
            return;
        }
        file.git.clear_hunk(&editor, cx);
        file.revision += 1;
        file.pending_draft = true;
        let revision = file.revision;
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
        self.schedule_auto_save_delay(path.clone(), window, cx);
        self.refresh_auto_language(&path, true, window, cx);
        self.schedule_lsp_folding_refresh(&path, super::lean_gutter::FOLD_DEBOUNCE_MS, cx);
        self.schedule_lean_symbols_refresh(&path, super::lean_gutter::SYMBOL_DEBOUNCE_MS, cx);
        self.on_lean_file_edited(&path, revision);
        self.refresh_lean_infoview(&editor, false, cx);
        cx.notify();
    }

    pub(super) fn schedule_draft_write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn flush_before_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
}

pub(super) fn file_name(path: &Path) -> &str {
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

pub(super) fn associated_highlight<'a>(
    associations: &'a crate::config::FileAssociations,
    resources: &crate::language::resources::LanguageResources,
    path: &Path,
) -> Option<(&'a str, SharedString)> {
    let id = associations.language_for(path)?;
    Some((id, resources.syntax_for_id(id)?))
}

pub(super) fn source_highlighter_factory(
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

pub(super) struct DetectedLanguage {
    pub(super) id: String,
    pub(super) editor_language: String,
    pub(super) syntax: SharedString,
    pub(super) display: SharedString,
}

pub(crate) fn first_line_of(source: &Rope) -> String {
    let raw: String = source
        .chars()
        .take(256)
        .take_while(|&ch| ch != '\n')
        .collect();
    raw.trim_start_matches('\u{feff}')
        .trim_end_matches('\r')
        .to_owned()
}

pub(super) fn initial_shebang_lsp_language(
    repo: Option<&Repository>,
    path: &Path,
    text: &Rope,
) -> Option<String> {
    if language_for(path) != "text" {
        return None;
    }
    let resources = crate::language::resources::LanguageResources::for_file(repo, path);
    if resources.for_path(path).is_some() {
        return None;
    }
    if path.extension().is_none() {
        let first_line = first_line_of(text);
        if let Some((id, _)) = resources.for_first_line(&first_line) {
            return Some(id.to_owned());
        }
        if let Some(language) = gpui_component::highlighter::shebang_language(&first_line) {
            return Some(language.to_owned());
        }
    }
    resources
        .for_modeline_source(text)
        .filter(|(id, _)| *id != "text")
        .map(|(id, _)| id.to_owned())
}

pub(crate) fn language_for_source(path: &Path, source: &Rope) -> &'static str {
    let by_path = language_for(path);
    if by_path != "text" {
        return by_path;
    }
    if path.extension().is_none()
        && let Some(language) =
            gpui_component::highlighter::shebang_language(&first_line_of(source))
    {
        return language;
    }
    crate::language::resources::LanguageResources::builtin_for_modeline_source(source)
        .unwrap_or("text")
}

pub(crate) fn language_for(path: &Path) -> &'static str {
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
        Some("lean") => "lean4",
        _ => {
            crate::language::resources::LanguageResources::builtin_for_path(path).unwrap_or("text")
        }
    }
}

pub(super) fn preview_click(event: &ClickEvent) -> bool {
    !matches!(event, ClickEvent::Touch(_)) && event.click_count() < 2
}
