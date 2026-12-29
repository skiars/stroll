use std::path::Path;

use gpui_component::diff::DiffSide;
use gpui_component::input::{Position, Rope};
use rust_i18n::t;

use super::model::*;
use crate::workspace::git_panel::*;

impl GitPanel {
    pub(in crate::workspace) fn refresh_file_associations(
        &mut self,
        associations: &crate::config::FileAssociations,
        repo: Option<&crate::repository::Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let refresh = |editor: &Entity<EditorState>,
                       path: &Path,
                       window: &mut Window,
                       cx: &mut App| {
            let resources = crate::language::resources::LanguageResources::for_file(repo, path);
            let text = editor.read(cx).text();
            let language = crate::workspace::associated_highlight(associations, resources, path)
                .map(|(_, syntax)| syntax)
                .or_else(|| resources.for_path(path))
                .or_else(|| {
                    path.extension()
                        .is_none()
                        .then(|| {
                            resources
                                .for_first_line(&crate::workspace::first_line_of(text))
                                .map(|(_, syntax)| syntax)
                        })
                        .flatten()
                })
                .or_else(|| {
                    (crate::workspace::language_for(path) == "text")
                        .then(|| {
                            resources
                                .for_modeline_source(text)
                                .filter(|(id, _)| *id != "text")
                                .map(|(_, syntax)| syntax)
                        })
                        .flatten()
                })
                .unwrap_or_else(|| {
                    resources.syntax_for_language(crate::workspace::language_for_source(path, text))
                });
            if editor.read(cx).language_name() != language {
                editor.update(cx, |editor, cx| {
                    editor.set_highlighter(language, cx);
                    editor.ensure_highlighter_factory(
                        gpui_component::highlighter::input_highlighter_factory(),
                    );
                    editor.prepare_language(window, cx);
                });
            }
        };
        // Projected diffs take their syntax from these snapshots and the live source editors.
        // Refresh them without replacing the diff documents or their expanded context.
        if let Some(review) = &self.review {
            for (ix, sources) in &review.sources {
                let file = &review.detail.files[*ix];
                for ((_, side), snapshot) in sources {
                    refresh(snapshot.editor(), snapshot_path(file, *side), window, cx);
                }
            }
        }
        if let Some(snapshot) = &self.snapshot
            && let Some(editor) = &snapshot.editor
        {
            let side = if snapshot.side == Side::Old {
                DiffSide::Original
            } else {
                DiffSide::Modified
            };
            refresh(
                editor,
                snapshot_path(&snapshot.detail.files[snapshot.file], side),
                window,
                cx,
            );
        }
        App::notify(cx, self.review_pane.entity_id());
        cx.notify();
    }

    pub(in crate::workspace::git_panel) fn refresh_placeholders(&mut self, cx: &mut Context<Self>) {
        let Some(review) = &mut self.review else {
            return;
        };
        let replacements = review
            .detail
            .files
            .iter()
            .enumerate()
            .filter_map(|(ix, file)| {
                let has_mode_notice = !file.old_mode.is_empty()
                    && !file.new_mode.is_empty()
                    && file.old_mode != file.new_mode
                    && (change_stat(&review.stats, file).binary
                        || review.patch_display[ix].truncated.is_none());
                if (file.conflict() || file.submodule() || has_mode_notice)
                    && let Ok(document) = translated_placeholder(file)
                {
                    review.documents[ix] = document.clone();
                    review.patch_display[ix].content = None;
                    Some(document)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        self.diff
            .update(cx, |diff, cx| diff.replace_files(replacements, cx));
        self.editor.invalidate();
    }

    pub(in crate::workspace::git_panel) fn load_review(
        &mut self,
        selection: Selection,
        preserve: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_review_at(selection, preserve, None, false, window, cx);
    }

    pub(in crate::workspace::git_panel) fn load_review_at(
        &mut self,
        selection: Selection,
        preserve: bool,
        mut position: Option<DiffPosition>,
        restoring: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if restoring
            && selection == Selection::Worktree(Mode::All)
            && let Some(position) = &mut position
            && let Some(path) = position.path.strip_prefix('\0')
        {
            // Old sessions stored the unstaged section under a synthetic path.
            position.path = path.to_owned();
            if position.line.is_some_and(|(original, _)| original) {
                position.line = None;
                position.inset = 0.;
            }
        }
        self.load_review_with_changes(
            selection, preserve, position, restoring, None, false, window, cx,
        );
    }

    pub(in crate::workspace) fn open_blame_commit_in(
        &mut self,
        subrepo: Option<PathBuf>,
        commit: &git::BlameLine,
        source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_subrepo != subrepo {
            self.select_subrepo(subrepo, window, cx);
        }
        self.open_blame_commit(commit, source, window, cx);
    }

    pub(in crate::workspace) fn open_blame_commit(
        &mut self,
        commit: &git::BlameLine,
        source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = &mut self.startup_session {
            session.selection = None;
            session.diff = None;
        }
        self.history_pick.clear();
        let selection = Selection::Commit(commit.oid.clone(), None);
        let position = DiffPosition {
            path: commit.path.clone(),
            line: Some((false, commit.original)),
            inset: 0.,
            horizontal: 0.,
        };
        self.load_review_with_changes(
            selection,
            true,
            Some(position),
            false,
            None,
            source,
            window,
            cx,
        );
    }

    pub(super) fn load_review_with_changes(
        &mut self,
        selection: Selection,
        preserve: bool,
        position: Option<DiffPosition>,
        restoring: bool,
        changed: Option<HashSet<String>>,
        open_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !preserve && self.selection.as_ref() == Some(&selection) && self.detail_error.is_none() {
            return;
        }
        let keep = preserve && self.selection == Some(selection.clone());
        let background = changed.is_some();
        let viewport = position
            .as_ref()
            .map(super::super::diff_anchor)
            .or_else(|| {
                (keep && changed.is_some())
                    .then(|| self.editor.change_anchor(self.diff.read(cx), cx))
                    .flatten()
            });
        let source = position.as_ref().filter(|_| open_source).cloned();
        let blame_navigation = preserve && position.is_some() && !restoring && changed.is_none();
        self.loading_session_diff = position;
        self.pending_file_reveal = None;
        if !keep || !background {
            self.pending_hunk_navigation = None;
            self.pending_editor_open = None;
        }
        self.pending_review_anchor = None;
        self.selection = Some(selection.clone());
        if !keep {
            self.editor.invalidate();
            self.editor.clear_hidden_selections();
        }
        self.detail_loading = true;
        self.loader.live_tasks.clear();
        if !background {
            self.confirm_restore = None;
            self.snapshot_task = Task::ready(());
            self.snapshot = None;
            self.clear_conflict_file();
        }
        if !keep {
            self.detail_error = None;
        }
        self.loader.patch_tasks = std::array::from_fn(|_| Task::ready(()));
        self.loader.patch_loading = [false; 2];
        self.loader.image_queue.clear();
        self.loader.image_task = None;
        self.loader.viewport_reads.clear();
        self.loader.assets_task = Task::ready(());
        self.loader.assets_loading = false;
        self.loader.metadata_tasks = std::array::from_fn(|_| Task::ready(()));
        self.loader.untracked_stats_task = Task::ready(());
        self.loader.stats_loading = false;
        self.loader.patch_requests.clear();
        self.loader.viewport_queue.clear();
        self.loader.prefetch_first = None;
        self.loader.prefetch_forward = true;
        if let Some(review) = &mut self.review {
            for state in &mut review.patches {
                if matches!(state, PatchState::Loading) {
                    *state = PatchState::Pending;
                }
            }
        }
        self.pending_position = None;
        if !keep {
            if let Some(review) = self.review.take() {
                if review.is_uncommitted() {
                    self.worktree_collapsed_files = review.collapsed;
                }
                for (_, images) in review.images {
                    release_diff_images(images, window);
                }
            }
            self.diff.update(cx, |diff, cx| diff.set_files([], cx));
            self.tree_scroll = UniformListScrollHandle::new();
            self.tree_before_filter = None;
            self.tree_followed_row = None;
            self.empty_review_scroll = ScrollHandle::new();
            self.commit.caret.set(None);
            self.layout.show_details = false;
        }
        let restoring_commit = restoring && matches!(selection, Selection::Commit(..));
        let restoring_stash = restoring && matches!(selection, Selection::Stash(..));
        let backend = self.backend.clone();
        let foreign = self
            .foreign_branch()
            .then(|| self.branch_oid())
            .flatten()
            .map(str::to_owned);
        let task = cx.background_spawn(async move {
            let comparison = match selection {
                Selection::Commit(oid, parent) => {
                    let commit = match backend.commit(&oid) {
                        Ok(commit) => commit,
                        Err(_) if restoring_commit && !backend.disconnected() => return Ok(None),
                        Err(error) => return Err(error),
                    };
                    let parent = parent
                        .filter(|parent| !restoring_commit || commit.parents.contains(parent))
                        .or_else(|| commit.parents.first().cloned());
                    Comparison::Commit {
                        commit: Box::new(commit),
                        parent,
                    }
                }
                Selection::Stash(oid) => {
                    let stashes = match backend.stash_list() {
                        Ok(stashes) => stashes,
                        Err(_) if restoring_stash && !backend.disconnected() => return Ok(None),
                        Err(error) => return Err(error),
                    };
                    let Some(entry) = stashes.into_iter().find(|entry| entry.oid == oid) else {
                        if restoring_stash {
                            return Ok(None);
                        }
                        anyhow::bail!(t!("git.management_changed"));
                    };
                    let commit = match backend.commit(&entry.oid) {
                        Ok(commit) => commit,
                        Err(_) if restoring_stash && !backend.disconnected() => return Ok(None),
                        Err(error) => return Err(error),
                    };
                    Comparison::Stash {
                        entry: Box::new(entry),
                        commit: Box::new(commit),
                    }
                }
                Selection::CommitRange { base, newest, .. } => {
                    backend.check_revision_comparison()?;
                    Comparison::Versions {
                        base,
                        target: Some(newest),
                    }
                }
                Selection::Worktree(mode) => Comparison::Worktree {
                    mode,
                    base: foreign,
                },
                Selection::Compare { base, target, .. } => Comparison::Versions { base, target },
            };
            let (detail, needs_stats) = backend.review_files(comparison)?;
            let locale = rust_i18n::locale().to_string();
            let documents = detail
                .files
                .iter()
                .map(translated_placeholder)
                .collect::<Result<Vec<_>>>()?;
            let totals = detail
                .files
                .iter()
                .filter_map(|file| file.counts)
                .fold((0, 0), |(add, del), (a, d)| (add + a, del + d));
            Ok::<_, anyhow::Error>(Some((detail, documents, totals, locale, needs_stats)))
        });
        self.detail_task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.detail_loading = false;
                this.loading_session_diff = None;
                match result {
                    Ok(Some((detail, documents, totals, locale, needs_stats))) => {
                        this.detail_error = None;
                        let viewport = viewport.or_else(|| {
                            keep.then(|| this.diff.read(cx).viewport_anchor()).flatten()
                        });
                        let mut previous = this.review.take();
                        let active_path = previous.as_ref().and_then(|review| {
                            let active = review.active?;
                            Some(review.detail.files[active].path.as_str())
                        });
                        let by_path = detail
                            .files
                            .iter()
                            .enumerate()
                            .map(|(ix, file)| (file.path.clone(), ix))
                            .collect::<HashMap<_, _>>();
                        let active = active_path
                            .and_then(|path| by_path.get(path).copied())
                            .or_else(|| {
                                let anchor = viewport.as_ref().filter(|_| this.single_file)?;
                                by_path.get(anchor.path()).copied()
                            })
                            .or_else(|| (!keep && !detail.files.is_empty()).then_some(0));
                        let patches = detail
                            .files
                            .iter()
                            .map(|file| {
                                if file.submodule() || file.conflict() {
                                    PatchState::Ready
                                } else {
                                    PatchState::Pending
                                }
                            })
                            .collect();
                        let uncommitted =
                            matches!(detail.comparison, Comparison::Worktree { base: None, .. });
                        let directories = if uncommitted {
                            this.worktree_directories.clone()
                        } else {
                            previous
                                .as_ref()
                                .map(|review| review.directories.clone())
                                .unwrap_or_default()
                        };
                        let mut collapsed = previous.as_ref().map_or_else(
                            || {
                                if uncommitted {
                                    this.worktree_collapsed_files.clone()
                                } else {
                                    Arc::default()
                                }
                            },
                            |review| review.collapsed.clone(),
                        );
                        if uncommitted && let Some(status) = &detail.status {
                            Arc::make_mut(&mut collapsed).retain(|path| {
                                status.contains_key(path) || by_path.contains_key(path)
                            });
                        }
                        this.review = Some(Review {
                            patch_display: vec![PatchDisplay::default(); detail.files.len()],
                            image_files: detail.files.iter().map(image_diff_candidate).collect(),
                            images: HashMap::new(),
                            image_order: VecDeque::new(),
                            image_redraw_pending: false,
                            openable: vec![false; detail.files.len()],
                            detail: Arc::new(detail),
                            patches,
                            documents,
                            operations: HashMap::new(),
                            pending_assets: HashMap::new(),
                            versions: HashMap::new(),
                            sources: HashMap::new(),
                            live: HashMap::new(),
                            contexts: previous
                                .as_ref()
                                .map(|review| {
                                    review
                                        .contexts
                                        .iter()
                                        .filter_map(|(&ix, &context)| {
                                            let new = by_path.get(&review.detail.files[ix].path)?;
                                            Some((*new, context))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            by_path: Rc::new(by_path),
                            counts: Rc::default(),
                            stats: Rc::default(),
                            totals,
                            untracked_totals: (0, 0),
                            tree_rows: Default::default(),
                            tree_motion: Default::default(),
                            summary_layout: None,
                            active,
                            directories,
                            collapsed,
                        });
                        let anchor_neighbor = viewport.as_ref().and_then(|anchor| {
                            let old = previous.as_ref()?;
                            let ix = *old.by_path.get(anchor.path())?;
                            let review = this.review.as_ref()?;
                            let visible = |file: &git::ChangedFile| {
                                review.by_path.get(&file.path).copied().filter(|&ix| {
                                    !this.only_matching
                                        || super::super::tree::matches(
                                            &review.detail.files[ix],
                                            &this.filter,
                                        )
                                })
                            };
                            old.detail.files[ix..]
                                .iter()
                                .find_map(visible)
                                .or_else(|| old.detail.files[..ix].iter().rev().find_map(visible))
                        });
                        if let Some(changed) = changed.as_ref() {
                            let review = this.review.as_mut().unwrap();
                            if let Some(previous) = previous.as_mut() {
                                review.reconcile_worktree(previous, changed);
                                if review.tree_rows.get_mut().is_none() {
                                    super::super::tree::TreeRows::preserve_scroll(
                                        previous,
                                        review,
                                        &this.filter,
                                        &this.tree_scroll,
                                    );
                                }
                            }
                            if let Some(status) = review.detail.status.as_deref() {
                                this.worktree_counts = super::super::worktree_counts(status);
                                if let Some(history) = this.history.as_mut() {
                                    history.changes.clone_from(status);
                                }
                            }
                        }
                        if let Some(previous) = previous {
                            for (_, images) in previous.images {
                                release_diff_images(images, window);
                            }
                        }
                        if blame_navigation
                            && let Some(path) = viewport.as_ref().map(|anchor| anchor.path())
                            && let Some(review) = this.review.as_mut()
                            && let Some(&ix) = review.by_path.get(path)
                        {
                            if this.only_matching
                                && !super::super::tree::matches(
                                    &review.detail.files[ix],
                                    &this.filter,
                                )
                            {
                                this.only_matching = false;
                            }
                            review.active = Some(ix);
                            Arc::make_mut(&mut review.collapsed).remove(path);
                        }
                        if locale != *rust_i18n::locale() {
                            this.refresh_placeholders(cx);
                        }
                        let revision = this.diff.read(cx).editor_row_revision();
                        this.sync_review_documents(keep, cx);
                        let projection_changed =
                            this.diff.read(cx).editor_row_revision() != revision;
                        if !keep {
                            this.reset_diff_vim(cx);
                            this.editor.restore_viewport();
                        }
                        if active.is_some() {
                            this.focus_loaded_vim_diff(window, cx);
                        }
                        this.load_review_metadata(needs_stats, window, cx);
                        this.load_untracked_stats(window, cx);
                        if let Some(anchor) = viewport {
                            let path = anchor.path();
                            let ix = this.review.as_ref().and_then(|review| {
                                review.by_path.get(path).copied().filter(|&ix| {
                                    !this.only_matching
                                        || super::super::tree::matches(
                                            &review.detail.files[ix],
                                            &this.filter,
                                        )
                                })
                            });
                            if let Some(ix) = ix {
                                let review = this.review.as_ref().unwrap();
                                if changed.is_none()
                                    || projection_changed
                                    || !is_all_worktree_changes(&review.detail.comparison)
                                {
                                    this.diff.read(cx).restore_viewport_anchor(&anchor);
                                    this.editor.restore_viewport();
                                }
                                if this.snapshot.is_none()
                                    && this.conflict.file.is_none()
                                    && matches!(review.patches[ix], PatchState::Pending)
                                    && !review.collapsed.contains(&review.detail.files[ix].path)
                                {
                                    if (restoring || changed.is_some() || blame_navigation)
                                        && !review.defer_image_patch(ix, this.loader.stats_loading)
                                    {
                                        this.pending_review_anchor = Some(anchor);
                                    }
                                    this.request_visible_patch(ix, window, cx);
                                }
                            } else if this.snapshot.is_none()
                                && this.conflict.file.is_none()
                                && let Some(active) = anchor_neighbor.or(active).or_else(|| {
                                    this.review.as_ref().and_then(|review| {
                                        review.detail.files.iter().position(|file| {
                                            !this.only_matching
                                                || super::super::tree::matches(file, &this.filter)
                                        })
                                    })
                                })
                            {
                                this.reveal_file(active, false, window, cx);
                            }
                        }
                        this.prefetch_patches(window, cx);
                        if let Some(source) = source
                            && let Some(&ix) = this
                                .review
                                .as_ref()
                                .and_then(|review| review.by_path.get(&source.path))
                        {
                            this.open_layer_snapshot(
                                ix,
                                None,
                                Side::New,
                                source.line.map_or(1, |(_, line)| line),
                                window,
                                cx,
                            );
                        }
                    }
                    Ok(None) => {
                        this.load_review(Selection::Worktree(Mode::All), false, window, cx);
                    }
                    Err(error) => {
                        this.detail_error = Some(error.to_string());
                        if let Some(request) = this.pending_editor_open.take() {
                            this.open_review_file_in_editor(
                                &request.path,
                                request.from,
                                window,
                                cx,
                            );
                        }
                    }
                }
                if let Some(path) = this.hunk_load_path() {
                    if let Some(&ix) = this
                        .review
                        .as_ref()
                        .and_then(|review| review.by_path.get(path))
                    {
                        this.resume_hunk_navigation(ix, window, cx);
                    } else {
                        this.pending_hunk_navigation = None;
                    }
                }
                this.apply_repo_changes(window, cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(super) fn load_review_metadata(
        &mut self,
        needs_stats: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &self.review else { return };
        if review.detail.files.is_empty() {
            self.pending_editor_open = None;
            return;
        }
        let detail = review.detail.clone();
        let backend = self.backend.clone();
        let files = detail.clone();
        let openable = cx.background_spawn(async move { backend.openable(&files.files) });
        self.loader.metadata_tasks[0] = cx.spawn_in(window, async move |this, cx| {
            let openable = openable.await;
            _ = this.update_in(cx, |this, window, cx| {
                if let Ok(openable) = openable
                    && let Some(review) = this
                        .review
                        .as_mut()
                        .filter(|review| review.openable != openable)
                {
                    review.openable = openable;
                    this.editor.invalidate();
                    this.preload_working_buffers(window, cx);
                    App::notify(cx, this.review_pane.entity_id());
                }
                if let Some(request) = this.pending_editor_open.take() {
                    this.open_review_file_in_editor(&request.path, request.from, window, cx);
                }
            });
        });
        if !needs_stats {
            return;
        }
        let backend = self.backend.clone();
        let stats = cx.background_spawn(async move { backend.review_stats(&detail) });
        self.loader.stats_loading = true;
        #[cfg(test)]
        let delay = self.loader.review_read_delay;
        self.loader.metadata_tasks[1] = cx.spawn_in(window, async move |this, cx| {
            let result = stats.await;
            #[cfg(test)]
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            _ = this.update_in(cx, |this, window, cx| {
                this.loader.stats_loading = false;
                if let Ok(stats) = result
                    && let Some(review) = this.review.as_mut()
                {
                    review.apply_stats(stats);
                    App::notify(cx, this.review_pane.entity_id());
                    App::notify(cx, this.tree_pane.entity_id());
                }
                if this.review.as_ref().is_some_and(|review| {
                    review.detail.comparison.commit_target().is_some()
                        && review.image_files.contains(&true)
                }) {
                    // Retry visible text patches and recover if numstat failed.
                    this.prefetch_patches(window, cx);
                }
                this.apply_repo_changes(window, cx);
            });
        });
    }

    pub(super) fn load_untracked_stats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &self.review else { return };
        if !matches!(
            review.detail.comparison.worktree_mode(),
            Some(Mode::All | Mode::Unstaged)
        ) || !review.detail.files.iter().any(git::ChangedFile::untracked)
        {
            return;
        }
        let detail = review.detail.clone();
        let backend = self.backend.clone();
        self.loader.untracked_stats_task = cx.spawn_in(window, async move |this, cx| {
            let mut pending = None;
            loop {
                // Let the tree and explicit patch requests run between bounded metadata reads.
                cx.background_executor()
                    .timer(UNTRACKED_STATS_INTERVAL)
                    .await;
                let Ok(Some(files)) = this.update_in(cx, |this, window, _| {
                    let review = this
                        .review
                        .as_ref()
                        .filter(|review| Arc::ptr_eq(&review.detail, &detail))?;
                    let pending = pending.get_or_insert_with(|| {
                        detail
                            .files
                            .iter()
                            .enumerate()
                            .filter_map(|(ix, file)| {
                                (file.untracked()
                                    && !file.conflict()
                                    && !file.submodule()
                                    && !review.stats.contains_key(&file.path)
                                    && !review.counts.contains_key(&ix))
                                .then_some(ix)
                            })
                            .collect::<BTreeSet<_>>()
                    });
                    let mut batch = this
                        .visible_tree_files(review, window)
                        .into_iter()
                        .filter(|ix| pending.remove(ix))
                        .take(git::UNTRACKED_STATS_BATCH)
                        .collect::<Vec<_>>();
                    batch.extend(
                        std::iter::from_fn(|| pending.pop_first())
                            .take(git::UNTRACKED_STATS_BATCH - batch.len()),
                    );
                    Some(
                        batch
                            .into_iter()
                            .filter(|ix| !review.counts.contains_key(ix))
                            .map(|ix| detail.files[ix].clone())
                            .collect::<Vec<_>>(),
                    )
                }) else {
                    return;
                };
                if files.is_empty() {
                    if pending.as_ref().is_some_and(|pending| !pending.is_empty()) {
                        continue;
                    }
                    return;
                }
                let worker = backend.clone();
                let request = detail.clone();
                let Ok(Some(stats)) = cx
                    .background_executor()
                    .spawn_with_priority(Priority::Low, async move {
                        worker.untracked_review_stats(&request, &files)
                    })
                    .await
                else {
                    return;
                };
                if this
                    .update_in(cx, |this, _, cx| {
                        if let Some(review) = this
                            .review
                            .as_mut()
                            .filter(|review| Arc::ptr_eq(&review.detail, &detail))
                            && review.merge_untracked_stats(stats)
                        {
                            App::notify(cx, this.tree_pane.entity_id());
                            App::notify(cx, this.review_pane.entity_id());
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
    }

    pub(in crate::workspace::git_panel) fn sync_documents(&mut self, cx: &mut Context<Self>) {
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.sync_review_documents(false, cx);
    }

    pub(super) fn sync_review_documents(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(review) = &mut self.review else {
            return;
        };
        let matches_filter = |file: &git::ChangedFile| {
            !self.only_matching || super::super::tree::matches(file, &self.filter)
        };
        if self.single_file {
            review.active = review
                .active
                .filter(|&ix| matches_filter(&review.detail.files[ix]))
                .or_else(|| review.detail.files.iter().position(matches_filter));
        }
        let visible = review
            .documents
            .iter()
            .enumerate()
            .filter(|(ix, _)| {
                if self.single_file {
                    review.active == Some(*ix)
                } else {
                    matches_filter(&review.detail.files[*ix])
                }
            })
            .map(|(_, document)| document.clone())
            .map(|document| scope_diff_document(document, &self.workspace, cx))
            .collect::<Vec<_>>();
        let collapsed = review.collapsed.clone();
        self.diff.update(cx, |diff, cx| {
            if keep {
                diff.reconcile_files(visible, cx);
            } else {
                diff.set_files(visible, cx);
            }
            diff.restore_collapsed_files(collapsed.iter().cloned(), cx);
        });
    }

    pub(in crate::workspace) fn refresh_changed_paths(
        &mut self,
        paths: impl IntoIterator<Item = String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_commit_state(window, cx);
        if self
            .selection
            .as_ref()
            .is_some_and(Selection::includes_worktree)
        {
            self.refresh_review_paths(paths.into_iter().collect(), window, cx);
        } else {
            self.refresh(window, cx);
        }
    }

    pub(in crate::workspace::git_panel) fn refresh_review_paths(
        &mut self,
        paths: HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut selection) = self.selection.clone().filter(Selection::includes_worktree) {
            if matches!(selection, Selection::Worktree(_)) && self.foreign_branch() {
                selection = Selection::Worktree(Mode::All);
            }
            self.load_review_with_changes(
                selection,
                true,
                None,
                false,
                Some(paths),
                false,
                window,
                cx,
            );
        }
    }

    pub(in crate::workspace::git_panel) fn prefetch_patches(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preload_working_buffers(window, cx);
        self.loader.viewport_queue.clear();
        self.loader.image_queue.clear();
        let Some(review) = &mut self.review else {
            return;
        };
        if self.detail_loading || self.snapshot.is_some() || self.conflict.file.is_some() {
            return;
        }
        let visible = {
            let mut visible = self
                .diff
                .read(cx)
                .visible_paths()
                .filter_map(|path| review.by_path.get(path.as_str()).copied());
            visible
                .next()
                .map(|first| (first, visible.last().unwrap_or(first)))
        };
        if let Some((first, last)) = visible {
            if self.loader.prefetch_first == Some(first) {
                self.loader.prefetch_forward = !self.editor.is_scrolling_up();
            } else {
                let forward = first >= self.loader.prefetch_first.unwrap_or(first);
                self.loader.prefetch_forward = forward;
                self.loader.prefetch_first = Some(first);
            }
            let below = last + 1..(last + 5).min(review.patches.len());
            let above_count = if self.loader.prefetch_forward { 4 } else { 8 };
            let above = (first.saturating_sub(above_count)..first).rev();
            let (visible_order, leading, trailing): (Vec<_>, Vec<_>, Vec<_>) =
                if self.loader.prefetch_forward {
                    ((first..=last).collect(), below.collect(), above.collect())
                } else {
                    let visible_order = if self.editor.is_scrolling_up() {
                        (first..=last).rev().collect()
                    } else {
                        (first..=last).collect()
                    };
                    (visible_order, above.collect(), below.collect())
                };
            for ix in visible_order.into_iter().chain(leading).chain(trailing) {
                let file = &review.detail.files[ix];
                if review.collapsed.contains(&file.path)
                    || (self.only_matching && !super::super::tree::matches(file, &self.filter))
                {
                    continue;
                }
                if matches!(review.patches[ix], PatchState::Pending)
                    && !review.defer_image_patch(ix, self.loader.stats_loading)
                {
                    self.loader.viewport_queue.push_back(ix);
                }
                if review.image_files[ix] {
                    if review.images.contains_key(&ix) {
                        if ix <= last && ix >= first {
                            review.image_order.retain(|&cached| cached != ix);
                            review.image_order.push_back(ix);
                        }
                    } else if !self
                        .loader
                        .image_task
                        .as_ref()
                        .is_some_and(|(loading, _)| *loading == ix)
                    {
                        self.loader.image_queue.push_back(ix);
                    }
                }
            }
        }
        self.start_next_patch(window, cx);
        self.start_next_image(window, cx);
        self.start_patch_assets(window, cx);
    }

    pub(super) fn start_next_image(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.loader.image_task.is_some() || self.snapshot.is_some() {
            return;
        }
        let (Some(review), Some(ix)) = (&self.review, self.loader.image_queue.pop_front()) else {
            return;
        };
        let detail = review.detail.clone();
        let source = detail.clone();
        let backend = self.backend.clone();
        let repository = self.repository.clone();
        let renderer = cx.svg_renderer();
        let scale = window.scale_factor();
        // Thumbnail I/O and decoding must not hold up publication of text patches.
        let load = cx
            .background_executor()
            .spawn_with_priority(Priority::Low, async move {
                diff_images(&backend, &repository, &source, ix, renderer, scale)
            });
        let task = cx.spawn_in(window, async move |this, cx| {
            let images = load.await;
            _ = this.update_in(cx, |this, window, cx| {
                let Some(review) = this
                    .review
                    .as_mut()
                    .filter(|review| Arc::ptr_eq(&review.detail, &detail))
                else {
                    return;
                };
                this.loader.image_task = None;
                if review.image_order.len() >= IMAGE_DIFF_CACHE_SIZE
                    && let Some(old) = review.image_order.pop_front()
                    && let Some(images) = review.images.remove(&old)
                {
                    release_diff_images(images, window);
                }
                review.images.insert(ix, images);
                review.image_order.push_back(ix);
                if !review.image_redraw_pending
                    && this
                        .diff
                        .read(cx)
                        .visible_paths()
                        .any(|path| path.as_str() == detail.files[ix].path)
                {
                    review.image_redraw_pending = true;
                    let this = cx.weak_entity();
                    window.on_next_frame(move |_, cx| {
                        _ = this.update(cx, |this, cx| {
                            if let Some(review) = this
                                .review
                                .as_mut()
                                .filter(|review| Arc::ptr_eq(&review.detail, &detail))
                            {
                                review.image_redraw_pending = false;
                                App::notify(cx, this.review_pane.entity_id());
                            }
                        });
                    });
                }
                this.start_next_image(window, cx);
            });
        });
        self.loader.image_task = Some((ix, task));
    }

    pub(in crate::workspace::git_panel) fn request_visible_patch(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .review
            .as_ref()
            .is_some_and(|review| !review.defer_image_patch(ix, self.loader.stats_loading))
        {
            self.request_patch(ix, window, cx);
        }
    }

    pub(in crate::workspace::git_panel) fn request_patch(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &self.review else { return };
        let editor_request = self
            .pending_editor_open
            .as_ref()
            .and_then(|request| review.by_path.get(&request.path))
            .copied();
        let hunk_request = self
            .hunk_load_path()
            .and_then(|path| review.by_path.get(path))
            .copied();
        if self.detail_loading
            || (editor_request != Some(ix)
                && hunk_request != Some(ix)
                && review.collapsed.contains(&review.detail.files[ix].path))
            || !matches!(review.patches[ix], PatchState::Pending)
        {
            return;
        }
        self.loader.patch_requests.retain(|&request| {
            request != ix && (editor_request == Some(request) || hunk_request == Some(request))
        });
        self.loader.patch_requests.push_front(ix);
        self.start_next_patch(window, cx);
    }

    pub(super) fn start_next_patch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for explicit in [true, false] {
            self.start_patch_job(explicit, window, cx);
        }
    }

    pub(super) fn start_patch_job(
        &mut self,
        explicit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lane = usize::from(explicit);
        if self.loader.patch_loading[lane] || self.detail_loading {
            return;
        }
        let hunk_request = self.hunk_load_path().map(str::to_owned);
        let Some(review) = &mut self.review else {
            return;
        };
        let queue = if explicit {
            &mut self.loader.patch_requests
        } else {
            &mut self.loader.viewport_queue
        };
        let mut requests = Vec::new();
        while requests.len() < if explicit { 1 } else { 2 } {
            let Some(ix) = queue.pop_front() else { break };
            let path = &review.detail.files[ix].path;
            if matches!(review.patches[ix], PatchState::Pending)
                && (self
                    .pending_editor_open
                    .as_ref()
                    .is_some_and(|request| &request.path == path)
                    || hunk_request.as_ref() == Some(path)
                    || !review.collapsed.contains(path))
            {
                review.patches[ix] = PatchState::Loading;
                requests.push((ix, review.contexts.get(&ix).copied().unwrap_or(3)));
            }
        }
        if requests.is_empty() {
            return;
        }
        self.loader.patch_loading[lane] = true;
        if !explicit {
            self.loader
                .viewport_reads
                .extend(requests.iter().map(|&(ix, _)| ix));
        }
        let detail = review.detail.clone();
        let pending_detail = detail.clone();
        let backend = self.backend.clone();
        let whitespace = self.layout.whitespace;
        #[cfg(test)]
        let (delay, executor) = (
            self.loader.review_read_delay,
            cx.background_executor().clone(),
        );
        let (send, receive) = async_channel::bounded(requests.len());
        let worker = cx.background_spawn(async move {
            let mut prefetched = prefetch(&backend, &detail, &requests, whitespace);
            for (ix, context) in requests {
                if send.is_closed() {
                    break;
                }
                let result = review_patch(
                    &backend,
                    &detail,
                    &detail.files[ix],
                    context,
                    whitespace,
                    prefetched.remove(&ix),
                );
                #[cfg(test)]
                if !delay.is_zero() {
                    executor.timer(delay).await;
                }
                if send.try_send((ix, result)).is_err() {
                    break;
                }
            }
        });
        self.loader.patch_tasks[lane] = cx.spawn_in(window, async move |this, cx| {
            while let Ok((ix, result)) = receive.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        if this
                            .review
                            .as_ref()
                            .is_some_and(|review| Arc::ptr_eq(&review.detail, &pending_detail))
                        {
                            this.publish_patch(ix, result, window, cx);
                            if !explicit {
                                this.loader.viewport_reads.retain(|&pending| pending != ix);
                                this.apply_repo_changes(window, cx);
                            }
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            worker.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.loader.patch_loading[lane] = false;
                if !explicit {
                    this.loader.viewport_reads.clear();
                }
                if this.repo_changes.is_empty() {
                    this.start_next_patch(window, cx);
                } else {
                    this.start_patch_job(true, window, cx);
                    this.apply_repo_changes(window, cx);
                }
            });
        });
    }

    pub(super) fn publish_patch(
        &mut self,
        ix: usize,
        result: Result<(git::Patch, PatchAssets)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &mut self.review else {
            return;
        };
        let mut document = None;
        let mut position = None;
        let was_placeholder = review.patch_display[ix].truncated.is_none();
        let file_path = review.detail.files[ix].path.clone();
        let pending_anchor = self
            .pending_review_anchor
            .take_if(|anchor| review.by_path.get(anchor.path()) == Some(&ix));
        match result {
            Ok((patch, assets)) => {
                let same_content = assets.content.is_some()
                    && assets.content == review.patch_display[ix].content
                    && review.patch_display[ix].truncated == Some(patch.truncated);
                let is_untracked = review.counts_as_untracked(&review.detail.files[ix]);
                let file = &review.detail.files[ix];
                let counts = |review: &Review| {
                    review
                        .counts
                        .get(&ix)
                        .copied()
                        .or(change_stat(&review.stats, file).counts)
                        .unwrap_or_default()
                };
                let before = counts(review);
                if file.untracked() {
                    if patch.document.is_binary() {
                        Rc::make_mut(&mut review.counts).remove(&ix);
                        Rc::make_mut(&mut review.stats).insert(
                            file.path.clone(),
                            git::ChangeStat {
                                binary: true,
                                counts: None,
                            },
                        );
                    } else if patch.counts.is_some() && change_stat(&review.stats, file).binary {
                        Rc::make_mut(&mut review.stats).remove(&file.path);
                    }
                }
                if let Some(counts) = patch.counts {
                    Rc::make_mut(&mut review.counts).insert(ix, counts);
                }
                let after = counts(review);
                let target = if is_untracked {
                    &mut review.untracked_totals
                } else {
                    &mut review.totals
                };
                target.0 = target.0 - before.0 + after.0;
                target.1 = target.1 - before.1 + after.1;
                // Index-only changes keep the rendered projection, including expanded context.
                if !same_content {
                    let patch = scope_diff_document(patch.document, &self.workspace, cx);
                    review.documents[ix] = patch.clone();
                    document = Some(patch);
                    review.sources.remove(&ix);
                    review.live.remove(&ix);
                }
                review.patches[ix] = PatchState::Ready;
                review.patch_display[ix] = PatchDisplay {
                    truncated: Some(patch.truncated),
                    content: assets.content,
                    error: None,
                };
                if !same_content || assets.operations.is_none() {
                    review.operations.remove(&ix);
                    self.editor.invalidate_actions();
                }
                review.versions.remove(&ix);
                if self
                    .confirm_restore
                    .as_ref()
                    .is_some_and(|(path, _)| review.by_path.get(path) == Some(&ix))
                {
                    self.confirm_restore = None;
                }
                if let Some(version) = assets.version.clone() {
                    review.versions.insert(ix, version);
                }
                review.pending_assets.insert(ix, assets);
                position = self
                    .pending_position
                    .take_if(|p| review.by_path.get(p.path().as_str()) == Some(&ix));
            }
            Err(error) => {
                review.patches[ix] = PatchState::Failed;
                let error = error.to_string();
                if review.patch_display[ix].error.as_deref() != Some(&error) {
                    review.patch_display[ix].error = Some(error);
                    self.editor.invalidate();
                }
            }
        }
        let mut synced_live_scroll = false;
        let scrolling_up = self.editor.is_scrolling_up();
        if position.is_none()
            && document.is_some()
            && pending_anchor.is_none()
            && Some(self.diff.read(cx).editor_row_revision()) == self.editor.row_revision()
            && !self.editor.has_live_edit_mapping()
        {
            let is_loaded = |path: &str| {
                self.review
                    .as_ref()
                    .and_then(|review| review.by_path.get(path).copied())
                    .is_some_and(|file_ix| {
                        file_ix != ix
                            && self.review.as_ref().unwrap().patch_display[file_ix]
                                .truncated
                                .is_some()
                    })
            };
            if let Some((row, offset)) = self.editor.live_viewport_anchor(
                Some(&file_path),
                was_placeholder,
                scrolling_up,
                is_loaded,
                cx,
            ) {
                self.diff.read(cx).sync_editor_scroll_anchor(row, offset);
                synced_live_scroll = true;
            }
        }
        if !synced_live_scroll
            && position.is_none()
            && document.is_some()
            && pending_anchor.is_none()
            && was_placeholder
            && scrolling_up
        {
            self.diff.read(cx).anchor_below_placeholder_if_at(
                &file_path,
                super::super::editor::FILE_HEADER_HEIGHT,
                self.editor.placeholder_notice_height(),
            );
        }
        let replacing_anchor = (position.is_none()
            && document.is_some()
            && pending_anchor.is_none()
            && !was_placeholder
            && self
                .diff
                .read(cx)
                .top_file()
                .is_some_and(|path| path.as_str() == file_path))
        .then(|| self.diff.read(cx).viewport_anchor())
        .flatten();
        let restore = position.is_none() && document.is_some();
        self.diff.update(cx, |diff, cx| {
            if let Some(document) = document {
                diff.replace_file(document, cx);
            }
            if let Some(position) = position {
                diff.scroll_to_line(position, cx);
            } else if let Some(mut anchor) = pending_anchor.or(replacing_anchor) {
                diff.reconcile_viewport_anchor(&mut anchor, "");
                diff.restore_viewport_anchor(&anchor);
            }
        });
        if restore {
            if synced_live_scroll {
                self.editor.restore_live_viewport(cx);
            } else {
                self.editor.restore_viewport();
            }
        }
        let draft = self.review.as_ref().and_then(|review| {
            if !has_live_target(&review.detail.comparison)
                || review.live.contains_key(&ix)
                || !matches!(review.patches[ix], PatchState::Ready)
            {
                return None;
            }
            let path = PathBuf::from(&review.detail.files[ix].path);
            let owner = self.workspace.upgrade()?;
            let file = owner.read(cx).files.get(&path)?;
            (file.committed != file.saved).then(|| (path, file.committed.clone()))
        });
        if let Some((path, draft)) = draft {
            self.buffer_changed(&path, draft, false, window, cx);
        }
        self.preload_working_buffers(window, cx);
        self.start_patch_assets(window, cx);
        App::notify(cx, self.review_pane.entity_id());
        App::notify(cx, self.tree_pane.entity_id());
        let file = &self.review.as_ref().unwrap().detail.files[ix];
        if let Some(request) = self
            .pending_editor_open
            .take_if(|request| request.path == file.path)
        {
            self.open_first_hunk_in_editor(ix, request.from, window, cx);
        }
        self.resume_hunk_navigation(ix, window, cx);
    }

    pub(super) fn start_patch_assets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loader.assets_loading || self.detail_loading || self.snapshot.is_some() {
            return;
        }
        let Some(review) = &mut self.review else {
            return;
        };
        let visible = self
            .diff
            .read(cx)
            .visible_paths()
            .filter_map(|path| review.by_path.get(path.as_str()).copied());
        let Some((ix, assets)) = review.active.into_iter().chain(visible).find_map(|ix| {
            matches!(review.patches.get(ix), Some(PatchState::Ready))
                .then(|| review.pending_assets.get(&ix).cloned())
                .flatten()
                .map(|assets| (ix, assets))
        }) else {
            return;
        };
        let detail = review.detail.clone();
        let pending_detail = detail.clone();
        let pending_version = assets.version.clone();
        let context = review.contexts.get(&ix).copied();
        let backend = self.backend.clone();
        let (send, receive) = async_channel::bounded(1);
        let worker = cx.background_spawn(async move {
            let file = &detail.files[ix];
            let operations = assets.operations(&backend, file);
            if send.try_send(operations).is_err() {
                return Vec::new();
            }
            assets.sources(&backend, &detail, file)
        });
        self.loader.assets_loading = true;
        self.loader.assets_task = cx.spawn_in(window, async move |this, cx| {
            let current = |review: &Review| {
                Arc::ptr_eq(&review.detail, &pending_detail)
                    && matches!(review.patches.get(ix), Some(PatchState::Ready))
                    && review.contexts.get(&ix).copied() == context
                    && review
                        .pending_assets
                        .get(&ix)
                        .is_some_and(|assets| assets.version == pending_version)
            };
            if let Ok(operations) = receive.recv().await {
                _ = this.update_in(cx, |this, _, cx| {
                    if let Some(review) = this.review.as_mut().filter(|review| current(review)) {
                        if let Some(operations) = operations {
                            review.operations.insert(ix, operations);
                        } else {
                            review.operations.remove(&ix);
                        }
                        this.editor.invalidate_actions();
                        App::notify(cx, this.review_pane.entity_id());
                    }
                });
            }
            let sources = worker.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.loader.assets_loading = false;
                let workspace = this.workspace.upgrade();
                let mut replacements = Vec::new();
                if let Some(review) = this.review.as_mut().filter(|review| current(review)) {
                    review.pending_assets.remove(&ix);
                    if !sources.is_empty() {
                        let editors = review.sources.entry(ix).or_default();
                        for (key, text, language) in sources {
                            let file = &review.detail.files[ix];
                            let worktree_path =
                                snapshot_worktree_path(&review.detail.comparison, file, key.1).map(
                                    |path| match &this.active_subrepo {
                                        Some(prefix) => prefix.join(path),
                                        None => path,
                                    },
                                );
                            let snap_path = snapshot_path(file, key.1);
                            let selected = workspace.as_ref().and_then(|workspace| {
                                snapshot_highlight_override(workspace.read(cx), snap_path, &text)
                            });
                            let document = &mut review.documents[ix];
                            if (language != "text" || selected.is_some())
                                && (snap_path.extension().is_none()
                                    || crate::workspace::language_for(snap_path) == "text")
                                && !editors.contains_key(&key)
                            {
                                let side_lang = selected.clone().unwrap_or_else(|| language.into());
                                let mut updated = document
                                    .clone()
                                    .with_side_language(key.1, side_lang.clone());
                                if let Some(workspace) = workspace.as_ref()
                                    && workspace
                                        .read(cx)
                                        .source_resources(snap_path)
                                        .is_textmate_syntax(&side_lang)
                                {
                                    updated = updated.with_syntax_line_limit(64 * 1024);
                                }
                                *document = scope_diff_document(updated, &this.workspace, cx);
                                replacements.push(document.clone());
                            }
                            editors.entry(key).or_insert_with(|| {
                                let tab_path = worktree_path.as_deref().unwrap_or(snap_path);
                                let tab_size = super::super::editor::resolve_tab_size(
                                    workspace.as_ref(),
                                    tab_path,
                                    &text,
                                    cx,
                                );
                                let editor = super::super::editor::snapshot_editor(
                                    text, language, selected, tab_size, window, cx,
                                );
                                super::super::editor::SnapshotEditor::new(editor, worktree_path)
                            });
                        }
                        this.editor.sync_snapshots(review, cx);
                        if aligns_historical_snapshots(&review.detail.comparison) {
                            this.preload_working_buffers(window, cx);
                        }
                        App::notify(cx, this.review_pane.entity_id());
                    }
                }
                if !replacements.is_empty() {
                    this.diff
                        .update(cx, |diff, cx| diff.replace_files(replacements, cx));
                }
                this.start_patch_assets(window, cx);
            });
        });
    }

    pub(super) fn reload_patch(
        &mut self,
        ix: usize,
        more_context: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &mut self.review else {
            return;
        };
        if matches!(review.patches[ix], PatchState::Loading) {
            return;
        }
        if more_context {
            let context = review.contexts.entry(ix).or_insert(3);
            *context = (*context + 10).min(200);
        }
        self.confirm_restore = None;
        review.patches[ix] = PatchState::Pending;
        review.pending_assets.remove(&ix);
        let path = review.detail.files[ix].path.clone();
        Arc::make_mut(&mut review.collapsed).remove(&path);
        self.diff
            .update(cx, |diff, cx| diff.set_file_collapsed(&path, false, cx));
        self.request_patch(ix, window, cx);
    }

    pub(super) fn open_layer_snapshot(
        &mut self,
        ix: usize,
        layer: Option<git::Layer>,
        side: Side,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &self.review else { return };
        self.confirm_restore = None;
        self.loader.viewport_queue.clear();
        self.loader.image_queue.clear();
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.pending_editor_open = None;
        self.snapshot = Some(Snapshot {
            detail: review.detail.clone(),
            file: ix,
            layer,
            side,
            editor: None,
            notice: None,
            loading: true,
            vim_subscriptions: None,
        });
        self.read_snapshot(side, line, window, cx);
    }

    pub(super) fn read_snapshot(
        &mut self,
        side: Side,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        snapshot.side = side;
        snapshot.loading = true;
        snapshot.editor = None;
        snapshot.vim_subscriptions = None;
        snapshot.notice = None;
        let detail = snapshot.detail.clone();
        let ix = snapshot.file;
        let layer = snapshot.layer;
        let backend = self.backend.clone();
        let task = cx.background_spawn(async move {
            let file = &detail.files[ix];
            if let Some(layer) = layer {
                backend.layer_snapshot(&file.path, layer, side)
            } else {
                backend.snapshot(&detail, file, side)
            }
        });
        self.snapshot_task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                let workspace = this.workspace.upgrade();
                let Some(snapshot) = &mut this.snapshot else {
                    return;
                };
                snapshot.loading = false;
                match result {
                    Ok(git::Snapshot::Text { text, truncated }) if !text.is_empty() => {
                        let file = &snapshot.detail.files[ix];
                        let path = snapshot_path(
                            file,
                            if side == Side::Old {
                                DiffSide::Original
                            } else {
                                DiffSide::Modified
                            },
                        );
                        let source = text
                            .strip_prefix('\u{feff}')
                            .unwrap_or(&text)
                            .replace("\r\n", "\n");
                        let line = line
                            .saturating_sub(1)
                            .min(source.bytes().filter(|&byte| byte == b'\n').count());
                        let source = Rope::from(source.as_str());
                        let language = workspace
                            .as_ref()
                            .map(|workspace| {
                                let workspace = workspace.read(cx);
                                workspace
                                    .path_highlight_override(path)
                                    .unwrap_or_else(|| workspace.source_language(path, &source))
                            })
                            .unwrap_or_else(|| {
                                crate::workspace::language_for_source(path, &source).into()
                            });
                        let tab_size = super::super::editor::resolve_tab_size(
                            workspace.as_ref(),
                            path,
                            &source,
                            cx,
                        );
                        let editor = cx.new(|cx| {
                            EditorState::new(window, cx)
                                .progressive_wrap()
                                .line_number(true)
                                .language(language)
                                .soft_wrap(this.layout.wrap)
                                .tab_size(tab_size)
                                .default_file_text(source)
                        });
                        if truncated {
                            snapshot.notice = Some(t!("git.snapshot_truncated").into());
                        }
                        editor.update(cx, |editor, cx| {
                            editor.set_cursor_position(Position::new(line as u32, 0), window, cx)
                        });
                        snapshot.editor = Some(editor.clone());
                        let subscriptions = this.install_snapshot_vim(&editor, window, cx);
                        this.snapshot.as_mut().unwrap().vim_subscriptions = Some(subscriptions);
                    }
                    Ok(git::Snapshot::Text { .. }) => {
                        snapshot.notice = Some(t!("git.empty_snapshot").into())
                    }
                    Ok(git::Snapshot::Binary) => {
                        snapshot.notice = Some(t!("git.binary_snapshot").into())
                    }
                    Ok(git::Snapshot::Missing) => {
                        snapshot.notice = Some(t!("git.missing_snapshot").into())
                    }
                    Ok(git::Snapshot::Submodule) => {
                        snapshot.notice = Some(t!("git.submodule_snapshot").into())
                    }
                    Err(error) => snapshot.notice = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(in crate::workspace) fn buffer_changed(
        &mut self,
        path: &std::path::Path,
        text: gpui_component::input::Rope,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.review.as_ref() else {
            return;
        };
        let Some(name) = path.to_str() else { return };
        let Some(&ix) = review.by_path.get(name) else {
            return;
        };
        if self.detail_loading || !has_live_target(&review.detail.comparison) {
            return;
        }
        if saved {
            self.loader.live_tasks.remove(path);
            self.repository_changed(
                git::watch::RepoChanges {
                    paths: [name.to_owned()].into(),
                    ..Default::default()
                },
                window,
                cx,
            );
            return;
        }
        let Some(version) = review.versions.get(&ix).cloned() else {
            return;
        };
        let base = review
            .live
            .get(&ix)
            .filter(|live| live.version == version)
            .map(|live| live.base.clone());
        let detail = review.detail.clone();
        let patch_detail = detail.clone();
        let patch_version = version.clone();
        let backend = self.backend.clone();
        let path = path.to_owned();
        let edit_path = path.clone();
        let name = name.to_owned();
        let context = review.contexts.get(&ix).copied().unwrap_or(3);
        let task = cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(90)).await;
            let result = executor
                .spawn(async move {
                    let base = match base {
                        Some(base) => base,
                        None if is_all_worktree_changes(&patch_detail.comparison)
                            || is_custom_worktree(&patch_detail.comparison) =>
                        {
                            let file = &patch_detail.files[ix];
                            let base = match backend.snapshot(&patch_detail, file, Side::Old)? {
                                git::Snapshot::Text {
                                    text,
                                    truncated: false,
                                } => Some(Arc::<str>::from(
                                    text.trim_start_matches('\u{feff}').replace("\r\n", "\n"),
                                )),
                                git::Snapshot::Missing => None,
                                _ => anyhow::bail!(t!("git.cannot_edit")),
                            };
                            anyhow::ensure!(
                                backend.file_version(&name)? == version,
                                t!("git.worktree_changed")
                            );
                            base
                        }
                        None => backend.index_text(&name, &version)?.map(Arc::<str>::from),
                    };
                    let doc = git::worktree_buffer_diff(
                        &name,
                        base.as_deref(),
                        &text.to_string(),
                        context,
                    )?;
                    Ok::<_, anyhow::Error>((doc, LivePatch { base, version }))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.loader.live_tasks.remove(&edit_path);
                cx.notify();
                let workspace = this.workspace.upgrade();
                let Some(review) = this.review.as_mut().filter(|review| {
                    Arc::ptr_eq(&review.detail, &detail)
                        && review.versions.get(&ix) == Some(&patch_version)
                        && review.contexts.get(&ix).copied().unwrap_or(3) == context
                }) else {
                    return;
                };
                let (mut doc, live) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        crate::workspace::toast::error(window, cx, error.to_string());
                        this.stage_error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                };
                doc = scope_diff_document(doc, &this.workspace, cx);
                this.editor.invalidate_live_source(edit_path.clone());
                if let Some(base) = &live.base {
                    let sources = review.sources.entry(ix).or_default();
                    let key = (doc.path().clone(), DiffSide::Original);
                    if !sources.contains_key(&key) {
                        sources.insert(key, {
                            let source = Rope::from(base.as_ref());
                            let worktree_path = snapshot_worktree_path(
                                &detail.comparison,
                                &detail.files[ix],
                                DiffSide::Original,
                            )
                            .map(|path| match &this.active_subrepo {
                                Some(prefix) => prefix.join(path),
                                None => path,
                            });
                            let language = crate::workspace::language_for_source(
                                worktree_path.as_deref().unwrap_or(&edit_path),
                                &source,
                            );
                            let snap_path = snapshot_path(&detail.files[ix], DiffSide::Original);
                            let selected = this.workspace.upgrade().and_then(|workspace| {
                                snapshot_highlight_override(workspace.read(cx), snap_path, &source)
                            });
                            let tab_path = worktree_path.as_deref().unwrap_or(snap_path);
                            let tab_size = super::super::editor::resolve_tab_size(
                                workspace.as_ref(),
                                tab_path,
                                &source,
                                cx,
                            );
                            super::super::editor::SnapshotEditor::new(
                                super::super::editor::snapshot_editor(
                                    source, language, selected, tab_size, window, cx,
                                ),
                                worktree_path,
                            )
                        });
                    }
                }
                review.live.insert(ix, live);
                this.editor.invalidate_actions();
                review.documents[ix] = doc.clone();
                review.patch_display[ix].content = None;
                this.diff.update(cx, |diff, cx| diff.replace_file(doc, cx));
                App::notify(cx, this.review_pane.entity_id());
            });
        });
        self.loader.live_tasks.insert(path, task);
    }
}

fn snapshot_highlight_override(
    workspace: &crate::workspace::Workspace,
    path: &Path,
    source: &Rope,
) -> Option<SharedString> {
    workspace.path_highlight_override(path).or_else(|| {
        let resources = workspace.source_resources(path);
        if resources.for_path(path).is_some() {
            return None;
        }
        if path.extension().is_none()
            && let Some((_, syntax)) =
                resources.for_first_line(&crate::workspace::first_line_of(source))
        {
            return Some(syntax);
        }
        (crate::workspace::language_for(path) == "text")
            .then(|| {
                resources
                    .for_modeline_source(source)
                    .filter(|(id, _)| *id != "text")
                    .map(|(_, syntax)| syntax)
            })
            .flatten()
    })
}
