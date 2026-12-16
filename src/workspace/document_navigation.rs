use super::*;

impl Workspace {
    pub(super) fn focus_document_content(&self, window: &mut Window, cx: &mut App) {
        if let Some(doc) = &self.doc {
            doc.update(cx, |doc, cx| doc.focus_content(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn open_doc(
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
    pub(super) fn open_markdown_in_docs(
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

    pub(super) fn open_history_document(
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

    pub(super) fn pause_document_images(&self, pause: bool, cx: &App) {
        if let Some(doc) = &self.doc {
            doc.read(cx).pause_ssh_images(pause, cx);
        }
    }

    pub(super) fn cancel_document_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.docs_state.doc_loading.take().is_some() {
            self.docs_state.doc_task = Task::ready(());
            toast::set_document_loading(false, window, cx);
        }
    }

    pub(super) fn cancel_document_navigation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .docs_state
            .doc_loading
            .as_ref()
            .is_some_and(|open| open.navigation.is_some())
        {
            self.cancel_document_open(window, cx);
            self.pause_document_images(false, cx);
            cx.notify();
        }
    }

    pub(super) fn finish_document_navigation(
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

    pub(super) fn update_document_title(&mut self, path: &Path, title: Option<&str>) {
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
            self.window_session.session_revision += 1;
        }
    }

    pub(super) fn open_doc_at(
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

    pub(super) fn open_doc_request(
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
            || (navigation.is_some()
                && (self.repository_overlay_open() || self.tab_bar.confirming_close))
            || (self.repository.is_none()
                && !(self.standalone_state.standalone
                    && (path.is_absolute() || untitled::is_untitled(&path))))
        {
            return;
        }
        if matches!(self.loading_file, Some((_, FileOpen::DocumentLink { .. }))) {
            self.cancel_file_open();
        }
        if prepared.is_none() {
            if let Some(pending) = &mut self.docs_state.doc_loading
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
                if navigation.is_some() && self.docs_state.doc_loading.is_some() {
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
                        self.docs_state.docs_tree_reveal =
                            Some(repo_sync::TreeRevealTarget::active_tab(path));
                        self.resume_document_tree_reveal(window, cx);
                    }
                }
                return;
            }
        }
        self.cancel_document_open(window, cx);
        let repo = self.repository.clone();
        let standalone = self.standalone_state.standalone;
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
            self.window_session.session_revision += 1;
            self.doc = None;
            self.docs_state.doc_reload_warning = None;
        }
        self.docs_state.doc_open_failed = false;
        let root = if path.is_absolute() {
            path.parent().unwrap_or(Path::new("")).to_owned()
        } else {
            repo.as_ref().map_or_else(
                || path.parent().unwrap_or(Path::new("")).to_owned(),
                |repo| repo.root.clone(),
            )
        };
        let mut load = prepared.unwrap_or_else(|| {
            let path = path.clone();
            cx.background_spawn(async move {
                Self::prepare_document(repo.as_deref(), &path, &store, local_text)
            })
        });
        self.docs_state.doc_sync = Task::ready(());
        self.docs_state.doc_refresh_after_open = None;
        self.docs_state.doc_loading = Some(DocumentOpen {
            navigation,
            path,
            fragment,
            position,
        });
        let mut progress_delay = cx.background_executor().timer(Duration::from_millis(200));
        self.docs_state.doc_task = cx.spawn_in(window, async move |this, cx| {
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
                }) = this.docs_state.doc_loading.take()
                else {
                    return;
                };
                toast::set_document_loading(false, window, cx);
                let refresh = this.docs_state.doc_refresh_after_open.take().as_ref() == Some(&path);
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
                                this.docs_state.doc_open_failed =
                                    this.view == WorkspaceView::Docs && this.doc.is_none();
                                this.pause_document_images(false, cx);
                                cx.notify();
                                return;
                            }
                        }
                        if navigation.is_some() {
                            this.session.select_document(&path);
                            this.window_session.session_revision += 1;
                        }
                        this.update_document_title(&path, document.title());
                        this.docs_state.docs_tree_reveal = (!path.is_absolute())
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
                        this.docs_state.doc_reload_warning = None;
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
                            this.docs_state.doc_open_failed =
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
        match docs::link_destination_for_repo(from, self.repository.as_deref(), target) {
            Some(Destination::External(url)) => cx.open_url(url.as_str()),
            Some(Destination::Local { path, fragment }) => {
                let resolved = match self.resolve_local_link_path(path.clone()) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        toast::file_failure(
                            self,
                            toast::FileOperation::OpenDocument,
                            &path,
                            error,
                            window,
                            cx,
                        );
                        return;
                    }
                };
                if docs::is_markdown(&resolved) {
                    if let Some(line) = fragment.as_deref().and_then(docs::line_fragment) {
                        self.open_document_source_line(resolved, Some(line), window, cx);
                    } else {
                        self.navigate_document(resolved, fragment, window, cx);
                        if self.standalone_state.standalone {
                            self.sync_standalone_title(window, cx);
                            self.sync_standalone_watcher(window, cx);
                        }
                    }
                } else {
                    let line = fragment.as_deref().and_then(docs::line_fragment);
                    self.open_document_source_line(resolved, line, window, cx);
                }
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

    pub(super) fn open_document_source_line(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Docs {
            if !self.tab_bar.confirming_close && !self.repository_overlay_open() {
                let from = self
                    .document_history_location(cx)
                    .unwrap_or_else(|| SourceLocation::empty(WorkspaceView::Docs));
                self.request_file(path, FileOpen::DocumentLink { from, line }, window, cx);
            }
        } else {
            let position = line.map(|line| SourcePosition::Lsp(lsp_types::Position::new(line, 0)));
            self.open_document_source_at(path, position, window, cx);
        }
    }

    pub(super) fn open_document_source_at(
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

    pub(super) fn open_source_jump(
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
}
