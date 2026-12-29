use gpui_component::diff::DiffSide;
use gpui_component::input::Editor;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use rust_i18n::t;

use super::model::*;
use crate::workspace::conflict_editor::{
    ConflictToolbarCallbacks, ConflictToolbarHost, MarkConflictResolved, NextConflict,
    PreviousConflict, render_conflict_toolbar, render_special_conflict_view,
};
use crate::workspace::git_panel::{inline_arrow::ArrowLabel, *};
use crate::workspace::image_preview::hover_image_source;
use crate::workspace::{
    CopyPathAndLine, FindInDocument, SaveFile, baseline_shift, code_font_features, code_theme,
    editor_row_at_point, editor_scroll_viewport, file_name, file_name_font_size,
};

impl GitPanel {
    pub(in crate::workspace::git_panel) fn review_panel(
        &self,
        layout: PaneLayout,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let panel = cx.weak_entity();
        canvas(
            move |bounds, window, cx| {
                // Measure the preamble at the width assigned by the window and pane layout.
                let mut content = panel
                    .update(cx, |panel, cx| {
                        panel
                            .render_review(layout, bounds.size.width, colors, window, cx)
                            .into_any_element()
                    })
                    .ok()?;
                content.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                Some(content)
            },
            |_, content, window, cx| {
                if let Some(mut content) = content {
                    content.paint(window, cx);
                }
            },
        )
        .size_full()
    }

    pub(super) fn render_review(
        &mut self,
        layout: PaneLayout,
        width: Pixels,
        colors: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let summary_height = if let Some(review) = &self.review
            && self.snapshot.is_none()
            && self.conflict.file.is_none()
        {
            let layout = CommitSummaryLayout {
                width,
                rem: window.rem_size(),
                scale: window.scale_factor(),
                font: window.text_style().font(),
                locale: rust_i18n::locale().to_string(),
                only_matching: self.only_matching,
                has_visible_files: !self.diff.read(cx).files().is_empty(),
                whitespace: self.layout.whitespace,
                show_details: self.layout.show_details,
                message: self.current_worktree().then(|| {
                    let input = self.commit.message.read(cx);
                    // The textarea updates its auto-grow height once layout wraps the draft.
                    (input.text().clone(), input.display_map().wrap_row_count())
                }),
            };
            if let Some((cached, height)) = &review.summary_layout
                && *cached == layout
            {
                *height
            } else {
                // Keep the projected preamble aligned with the wrapped summary and the first file.
                let height = self
                    .summary(review, cx, colors)
                    .into_any_element()
                    .layout_as_root(size(width.into(), AvailableSpace::MinContent), window, cx)
                    .height;
                self.review.as_mut().unwrap().summary_layout = Some((layout, height));
                height
            }
        } else {
            px(0.)
        };
        self.diff
            .update(cx, |diff, cx| diff.show_editor_preamble(cx));
        super::super::editor::ReviewEditor::prepare(self, summary_height, width, window, cx);
        let review = self.review.as_ref();
        v_flex()
            .id("git-review")
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(self.review_toolbar(layout, cx, colors))
            .children(self.operation_banner(colors, cx))
            .when_some(self.detail_error.clone(), |panel, error| {
                panel.child(
                    h_flex()
                        .border_b_1()
                        .border_color(colors.border)
                        .px_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(message(error, colors.warning)),
                        )
                        .child(
                            action_button("git-retry-detail")
                                .secondary()
                                .small()
                                .label(t!("common.retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(selection) = this.selection.clone() {
                                        this.load_review(selection, true, window, cx);
                                    }
                                })),
                        ),
                )
            })
            .when_some(self.snapshot.as_ref(), |panel, snapshot| {
                panel
                    .when_some(
                        review.filter(|review| {
                            !matches!(review.detail.comparison, Comparison::Commit { .. })
                        }),
                        |panel, review| panel.child(self.summary(review, cx, colors)),
                    )
                    .child(self.snapshot_view(snapshot, cx, colors))
            })
            .when(self.snapshot.is_none(), |panel| {
                if let Some(conflict_path) = self.conflict.file.clone() {
                    panel.child(self.conflict_view(&conflict_path, colors, window, cx))
                } else if let Some(review) = review {
                    if matches!(review.detail.comparison, Comparison::Commit { .. }) {
                        panel.child(self.diff_view(review, colors, window, cx))
                    } else if self.diff.read(cx).files().is_empty() {
                        let (label, icon) = if review.detail.files.is_empty() {
                            (t!("git.no_changes"), IconName::FileDiff)
                        } else {
                            (t!("git.no_filtered_files"), IconName::ListTree)
                        };
                        panel.child(
                            v_flex()
                                .id("git-empty-review")
                                .debug_selector(|| "git-empty-review".into())
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.empty_review_scroll)
                                .child(self.summary(review, cx, colors))
                                .child(center_empty(label, icon, colors)),
                        )
                    } else {
                        panel.child(self.diff_view(review, colors, window, cx))
                    }
                } else {
                    panel.child(center_empty(
                        if self.detail_loading || self.history_loading {
                            t!("git.loading_changes")
                        } else {
                            t!("git.select_changes")
                        },
                        IconName::GitCommitHorizontal,
                        colors,
                    ))
                }
            })
    }

    pub(super) fn review_toolbar(
        &self,
        layout: PaneLayout,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let compact = layout.center < px(650.);
        let PaneLayout {
            show_history,
            show_tree,
            ..
        } = layout;
        let review = self.review.as_ref();
        let has_changes = review.is_some_and(|review| !review.detail.files.is_empty());
        let can_scroll_to_top = self.snapshot.is_none()
            && self.conflict.file.is_none()
            && review.is_some_and(|review| {
                matches!(review.detail.comparison, Comparison::Commit { .. })
                    || !self.diff.read(cx).files().is_empty()
            })
            && self.editor.is_scrolled_from_top();

        h_flex()
            .id("git-toolbar")
            .w_full()
            .debug_selector(|| "git-toolbar".into())
            .flex_shrink_0()
            .bg(colors.elevated)
            .rounded_tl(layout.history_corner)
            .h(super::super::GIT_TOOLBAR_HEIGHT)
            .px_2()
            .gap_1()
            .child(
                icon_control(
                    "git-toggle-history",
                    if show_history {
                        IconName::PanelLeftClose
                    } else {
                        IconName::PanelLeft
                    },
                    if show_history {
                        t!("git.close_history")
                    } else {
                        t!("git.open_history")
                    },
                    show_history,
                )
                .debug_selector(|| "git-toggle-history".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_history_visible(!show_history, cx);
                })),
            )
            .when(!show_history, |row| {
                row.when(!self.subrepos.is_empty(), |row| {
                    let is_subrepo = self.active_subrepo.is_some();
                    let label: SharedString = self.active_repo_label().into();
                    let main_label: SharedString = crate::repository::project_name(
                        &self.repository.root,
                        &self.repository.common_dir,
                    )
                    .into();
                    let active_subrepo = self.active_subrepo.clone();
                    let subrepos = self.subrepos.clone();
                    let panel = cx.weak_entity();
                    row.child(
                        action_button("git-toolbar-repo-chip")
                            .debug_selector(|| "git-toolbar-repo-chip".into())
                            .small()
                            .h(px(24.))
                            .px_2()
                            .max_w(px(180.))
                            .map(|btn| {
                                if is_subrepo {
                                    btn.secondary()
                                } else {
                                    btn.ghost()
                                }
                            })
                            .icon(icon(
                                IconName::FolderGit2,
                                if is_subrepo {
                                    colors.accent
                                } else {
                                    colors.muted
                                },
                                12.,
                            ))
                            .label(label)
                            .dropdown_menu(move |mut menu, _, _| {
                                let main_panel = panel.clone();
                                menu = menu
                                    .check_side(gpui_component::Side::Right)
                                    .item_with_check(
                                        PopupMenuItem::new(main_label.clone())
                                            .icon(IconName::FolderGit2)
                                            .on_click(move |_, window, cx| {
                                                _ = main_panel.update(cx, |this, cx| {
                                                    this.select_subrepo(None, window, cx);
                                                });
                                            }),
                                        active_subrepo.is_none(),
                                    );
                                if !subrepos.is_empty() {
                                    menu = menu.separator();
                                    for sub in subrepos.iter() {
                                        let sub_panel = panel.clone();
                                        let rel = sub.rel_path.clone();
                                        let checked = active_subrepo.as_ref() == Some(&rel);
                                        let icon_name = match sub.kind {
                                            crate::repository::SubRepoKind::Submodule => {
                                                IconName::FolderGit2
                                            }
                                            crate::repository::SubRepoKind::Nested => {
                                                IconName::Folder
                                            }
                                        };
                                        menu = menu.item_with_check(
                                            PopupMenuItem::new(sub.display_path())
                                                .icon(icon_name)
                                                .on_click(move |_, window, cx| {
                                                    _ = sub_panel.update(cx, |this, cx| {
                                                        this.select_subrepo(
                                                            Some(rel.clone()),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            checked,
                                        );
                                    }
                                }
                                menu
                            }),
                    )
                })
                .child(
                    icon_control(
                        "git-refresh-center",
                        IconName::RefreshCw,
                        t!("git.refresh"),
                        false,
                    )
                    .disabled(self.staging)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                )
                .child(self.remote_control("git-remote-menu-center", cx))
            })
            .when_some(self.comparison_control(cx), |row, control| {
                row.child(div().min_w_0().child(control))
            })
            .child(self.management_control(cx))
            .child(div().flex_1().min_w_0())
            .when(has_changes, |row| {
                row.when(!compact, |row| {
                    row.child(
                        icon_control(
                            "git-diff-split",
                            IconName::Columns2,
                            t!("git.split_diff"),
                            self.layout.split,
                        )
                        .debug_selector(|| "git-diff-split".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.layout.split = !this.layout.split;
                            cx.notify();
                        })),
                    )
                })
                .child(
                    icon_button(
                        "git-diff-back-to-top",
                        IconName::ArrowUp,
                        t!("git.back_to_top"),
                    )
                    .debug_selector(|| "git-diff-back-to-top".into())
                    .disabled(!can_scroll_to_top)
                    .on_click(cx.listener(|this, _, _, cx| {
                        super::super::editor::ReviewEditor::scroll_to_top(this, cx);
                    })),
                )
                .child(
                    icon_control(
                        "git-diff-single-file",
                        Icon::default()
                            .data(include_bytes!("../../icons/git-diff-single-file.svg"))
                            .when(self.single_file, |icon| icon.text_color(colors.accent)),
                        t!("git.single_file_diff"),
                        self.single_file,
                    )
                    .debug_selector(|| "git-diff-single-file".into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_single_file(cx))),
                )
                .child(self.reading_menu(cx))
            })
            .when(review.is_some() && !show_tree, |row| {
                row.child(self.file_tree_toggle(false, cx))
            })
    }

    pub(super) fn reading_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let whitespace = self.layout.whitespace;
        let split = self.layout.split;
        let wrap = self.layout.wrap;
        let has_closed_folders = self
            .review
            .as_ref()
            .is_some_and(|review| !review.directories.is_empty());
        let patch_source = self
            .backend
            .supports_reflog_and_history_tools()
            .then(|| {
                self.review
                    .as_ref()
                    .and_then(|review| match &review.detail.comparison {
                        Comparison::Commit { commit, .. } => Some((
                            git::PatchSource::Commit(commit.oid.clone()),
                            format!("{}.patch", commit.short),
                        )),
                        Comparison::Versions {
                            base,
                            target: Some(target),
                        } => Some((
                            git::PatchSource::CommitRange {
                                base: base.clone(),
                                newest: target.clone(),
                            },
                            format!("{}.patch", git::short(target)),
                        )),
                        Comparison::Worktree { mode, .. } => Some((
                            git::PatchSource::Worktree { mode: *mode },
                            "worktree.patch".to_owned(),
                        )),
                        _ => None,
                    })
            })
            .flatten();
        let apply_supported = self.backend.supports_reflog_and_history_tools();
        let apply_disabled = !apply_supported || self.writes_busy(cx);
        icon_button(
            "git-reading-options",
            IconName::Ellipsis,
            t!("git.review_options"),
        )
        .debug_selector(|| "git-reading-options".into())
        .dropdown_menu(move |menu, window, cx| {
            let whitespace_view = view.clone();
            let split_view = view.clone();
            let wrap_view = view.clone();
            let search_view = view.clone();
            let previous = view.clone();
            let next = view.clone();
            let fold_view = view.clone();
            let apply_view = view.clone();
            let menu = menu
                .check_side(gpui_component::Side::Right)
                .item(
                    PopupMenuItem::new(t!("git.ignore_whitespace"))
                        .icon(IconName::Pilcrow)
                        .checked(whitespace)
                        .on_click(move |_, window, cx| {
                            _ = whitespace_view
                                .update(cx, |this, cx| this.toggle_whitespace(window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.split_diff"))
                        .icon(IconName::Columns2)
                        .checked(split)
                        .on_click(move |_, _, cx| {
                            _ = split_view.update(cx, |this, cx| {
                                this.layout.split = !this.layout.split;
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.wrap_diff"))
                        .icon(IconName::TextWrap)
                        .checked(wrap)
                        .on_click(move |_, window, cx| {
                            _ = wrap_view.update(cx, |this, cx| this.toggle_wrap(window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t!("git.search_diff"))
                        .icon(IconName::Search)
                        .action(Box::new(FindInDocument))
                        .on_click(move |_, window, _| {
                            // Let the menu restore focus so find can pick the active diff column.
                            let search_view = search_view.clone();
                            window.on_next_frame(move |window, cx| {
                                _ = search_view.update(cx, |this, cx| this.find(window, cx));
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.previous_hunk"))
                        .icon(IconName::ArrowUp)
                        .on_click(move |_, _, cx| {
                            _ = previous.update(cx, |this, cx| {
                                this.pending_file_reveal = None;
                                this.pending_hunk_navigation = None;
                                this.diff.update(cx, |diff, cx| diff.previous_change(cx))
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.next_hunk"))
                        .icon(IconName::ArrowDown)
                        .on_click(move |_, _, cx| {
                            _ = next.update(cx, |this, cx| {
                                this.pending_file_reveal = None;
                                this.pending_hunk_navigation = None;
                                this.diff.update(cx, |diff, cx| diff.next_change(cx))
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t!("git.collapse_closed_folder_diffs"))
                        .icon(IconName::ChevronsDownUp)
                        .disabled(!has_closed_folders)
                        .on_click(move |_, _, cx| {
                            _ = fold_view
                                .update(cx, |this, cx| this.collapse_closed_folder_diffs(cx));
                        }),
                );
            if patch_source.is_none() && !apply_supported {
                return menu;
            }
            let mut patch_items = Vec::new();
            if let Some((source, suggested_name)) = &patch_source {
                let copy_view = view.clone();
                let copy_source = source.clone();
                let export_view = view.clone();
                let export_source = source.clone();
                let export_name = suggested_name.clone();
                patch_items.push(
                    PopupMenuItem::new(t!("git.copy_patch"))
                        .icon(IconName::Copy)
                        .on_click(move |_, window, cx| {
                            _ = copy_view.update(cx, |this, cx| {
                                this.copy_patch(copy_source.clone(), window, cx);
                            });
                        }),
                );
                patch_items.push(
                    PopupMenuItem::new(t!("git.export_patch_file"))
                        .icon(IconName::Download)
                        .on_click(move |_, window, cx| {
                            _ = export_view.update(cx, |this, cx| {
                                this.export_patch_file(
                                    export_source.clone(),
                                    export_name.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
                patch_items.push(PopupMenuItem::separator());
            }
            patch_items.push(
                PopupMenuItem::new(t!("git.apply_patch_menu"))
                    .icon(IconName::FileDiff)
                    .disabled(apply_disabled)
                    .on_click(move |_, window, cx| {
                        _ = apply_view.update(cx, |this, cx| {
                            this.open_apply_patch_dialog(window, cx);
                        });
                    }),
            );
            append_submenu(
                menu.separator(),
                IconName::FileDiff,
                t!("git.patch_menu"),
                patch_items,
                window,
                cx,
            )
        })
    }

    pub(super) fn summary(
        &self,
        review: &Review,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let tracked_counts = review.totals;
        let untracked_counts = review.untracked_totals;
        let total_files = review.detail.files.len();
        let untracked_files = review
            .detail
            .files
            .iter()
            .filter(|file| review.counts_as_untracked(file))
            .count();
        let tracked_files = total_files - untracked_files;
        let (title, subtitle) = match &review.detail.comparison {
            Comparison::Versions { .. } => {
                let title = match self.selection.as_ref() {
                    Some(Selection::CommitRange { count, .. }) => {
                        t!("git.commit_range_changes", count = count)
                    }
                    _ => t!("git.compare_versions"),
                };
                (title.into(), ArrowLabel::default())
            }
            Comparison::Commit { commit, .. } => (
                subject(commit),
                format!(
                    "{}  ·  {}",
                    commit.author,
                    display_date(&commit.committed_at)
                )
                .into(),
            ),
            Comparison::Stash { entry, commit } => {
                let branch = entry
                    .branch
                    .as_deref()
                    .map(|branch| format!("  ·  {branch}"))
                    .unwrap_or_default();
                (
                    entry.message.clone().into(),
                    format!(
                        "{}{}  ·  {}",
                        entry.selector,
                        branch,
                        display_date(&commit.committed_at)
                    )
                    .into(),
                )
            }
            Comparison::Worktree { mode, base } => {
                let checkout = self
                    .history
                    .as_ref()
                    .and_then(|history| history.checkout.as_deref())
                    .map(branch_name)
                    .map_or_else(|| t!("git.detached_head"), Cow::Borrowed);
                let title = if base.is_some() {
                    t!("git.worktree_diff", branch = branch_name(&self.branch)).into_owned()
                } else {
                    t!("git.uncommitted").into()
                };
                let head = if self
                    .history
                    .as_ref()
                    .is_some_and(|history| history.head.is_some())
                {
                    Cow::Borrowed("HEAD")
                } else {
                    t!("git.empty_tree")
                };
                let baseline = match (mode, base) {
                    (_, Some(base)) => t!("git.to_worktree", base = git::short(base)).into_owned(),
                    (Mode::All, None) => t!("git.to_worktree", base = head).into_owned(),
                    (Mode::Staged, None) => t!("git.to_index", base = head).into_owned(),
                    (Mode::Unstaged, None) => t!("git.index_to_worktree").into(),
                };
                let prefix = format!("{checkout}  ·  ");
                let arrow = baseline.find('→').map(|start| prefix.len() + start);
                let text = format!("{prefix}{baseline}").into();
                (title.into(), ArrowLabel { text, arrow })
            }
        };
        let commit = match &review.detail.comparison {
            Comparison::Commit { commit, .. } => Some(commit),
            _ => None,
        };
        let stash = match &review.detail.comparison {
            Comparison::Stash { entry, .. } => Some(entry.as_ref().clone()),
            _ => None,
        };
        let busy = self.writes_busy(cx);
        v_flex()
            .id("git-review-summary")
            .debug_selector(|| "git-review-summary".into())
            .block_mouse_except_scroll()
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .gap_2()
            .bg(colors.elevated)
            .when(
                self.snapshot.is_some()
                    || self.conflict.file.is_some()
                    || self.diff.read(cx).files().is_empty(),
                |summary| summary.border_b_1().border_color(colors.border),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "git-review-subject".into())
                            .flex_1()
                            .min_w_0()
                            .font_semibold()
                            .text_size(px(16.))
                            .when(commit.is_none(), |el| el.truncate().child(title.clone()))
                            .when_some(commit, |el, commit| {
                                let oid = SharedString::from(commit.oid.clone());
                                let short = SharedString::from(commit.short.clone());
                                let subject = SharedString::from(commit.subject.clone());
                                let body = SharedString::from(commit.body.clone());
                                el.child(gpui_base::SelectableText::new(
                                    (ElementId::from("git-review-subject-text"), oid.clone()),
                                    title.clone(),
                                ))
                                .on_mouse_up(
                                    MouseButton::Right,
                                    move |event, window, cx| {
                                        cx.stop_propagation();
                                        show_commit_text_context_menu(
                                            subject.clone(),
                                            body.clone(),
                                            oid.clone(),
                                            short.clone(),
                                            event.position,
                                            window,
                                            cx,
                                        );
                                    },
                                )
                            }),
                    )
                    .when_some(stash, |row, entry| {
                        let apply_selector = entry.selector.clone();
                        let apply_oid = entry.oid.clone();
                        let pop_selector = entry.selector.clone();
                        let pop_oid = entry.oid.clone();
                        let drop_selector = entry.selector;
                        let drop_oid = entry.oid;
                        let drop_message = entry.message;
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    action_button("git-stash-review-apply")
                                        .debug_selector(|| "git-stash-review-apply".into())
                                        .small()
                                        .secondary()
                                        .icon(IconName::Play)
                                        .label(t!("git.stash_apply"))
                                        .disabled(busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.apply_stash(
                                                apply_selector.clone(),
                                                apply_oid.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    action_button("git-stash-review-pop")
                                        .debug_selector(|| "git-stash-review-pop".into())
                                        .small()
                                        .secondary()
                                        .icon(IconName::ArrowUpRight)
                                        .label(t!("git.stash_pop"))
                                        .disabled(busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.apply_stash(
                                                pop_selector.clone(),
                                                pop_oid.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    action_button("git-stash-review-drop")
                                        .debug_selector(|| "git-stash-review-drop".into())
                                        .small()
                                        .danger()
                                        .icon(IconName::Trash)
                                        .label(t!("git.stash_drop"))
                                        .disabled(busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.confirm_drop_stash(
                                                drop_selector.clone(),
                                                drop_oid.clone(),
                                                drop_message.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                    })
                    .when(commit.is_some(), |row| {
                        row.child(
                            icon_control(
                                "git-commit-details",
                                IconName::Info,
                                t!("git.commit_details"),
                                self.layout.show_details,
                            )
                            .debug_selector(|| "git-commit-details".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.layout.show_details = !this.layout.show_details;
                                App::notify(cx, this.review_pane.entity_id());
                            })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .debug_selector(|| "git-review-metadata".into())
                    .w_full()
                    .gap_2()
                    .min_w_0()
                    .text_size(GIT_TEXT_SIZE)
                    .text_color(colors.muted)
                    .when(!subtitle.text.is_empty(), |row| {
                        row.child(
                            subtitle.render(
                                div()
                                    .debug_selector(|| "git-review-author-date".into())
                                    .min_w_0()
                                    .truncate(),
                            ),
                        )
                    })
                    .when_some(commit, |row, commit| {
                        let short = commit.short.clone();
                        row.child(
                            quiet_button("git-copy-sha")
                                .debug_selector(|| "git-copy-sha".into())
                                .xsmall()
                                .label(commit.short.clone())
                                .tooltip(t!("git.copy_short_commit_id"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(short.clone()));
                                }),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(|| "git-review-file-count".into())
                            .flex_shrink_0()
                            .child(file_count(total_files)),
                    )
                    .child(if untracked_files == 0 {
                        diff_counts(tracked_counts, GIT_TEXT_SIZE, cx).into_any_element()
                    } else {
                        h_flex()
                            .id("git-review-diff-counts")
                            .debug_selector(|| "git-review-diff-counts".into())
                            .flex_shrink_0()
                            .gap_2()
                            .child(diff_counts(tracked_counts, GIT_TEXT_SIZE, cx))
                            .when(untracked_counts != (0, 0), |row| {
                                row.child(
                                    h_flex()
                                        .debug_selector(|| "git-review-untracked-counts".into())
                                        .flex_shrink_0()
                                        .text_size(GIT_TEXT_SIZE)
                                        .text_color(colors.muted)
                                        .child("(")
                                        .child(div().text_color(colors.accent).child("?"))
                                        .child(
                                            div()
                                                .pl(px(3.))
                                                .text_color(cx.theme().success)
                                                .child(format!("+{}", untracked_counts.0)),
                                        )
                                        .when(untracked_counts.1 > 0, |row| {
                                            row.child(
                                                div()
                                                    .pl_1()
                                                    .text_color(cx.theme().danger)
                                                    .child(format!("−{}", untracked_counts.1)),
                                            )
                                        })
                                        .child(")"),
                                )
                            })
                            .managed_tooltip(move |window, cx| {
                                let total_counts = (
                                    tracked_counts.0 + untracked_counts.0,
                                    tracked_counts.1 + untracked_counts.1,
                                );
                                Tooltip::element(move |_, cx| {
                                    v_flex()
                                        .gap_0p5()
                                        .text_size(GIT_TEXT_SIZE)
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .gap_3()
                                                .child(t!("git.summary_tracked"))
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(file_count(tracked_files))
                                                        .child(diff_counts(
                                                            tracked_counts,
                                                            GIT_TEXT_SIZE,
                                                            cx,
                                                        )),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .gap_3()
                                                .child(t!("git.summary_untracked"))
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(file_count(untracked_files))
                                                        .when(untracked_counts != (0, 0), |row| {
                                                            row.child(
                                                                h_flex()
                                                                    .flex_shrink_0()
                                                                    .gap_1()
                                                                    .text_size(GIT_TEXT_SIZE)
                                                                    .child(
                                                                        div()
                                                                            .text_color(
                                                                                cx.theme().success,
                                                                            )
                                                                            .child(format!(
                                                                                "+{}",
                                                                                untracked_counts.0
                                                                            )),
                                                                    )
                                                                    .when(
                                                                        untracked_counts.1 > 0,
                                                                        |row| {
                                                                            row.child(
                                                                                div()
                                                                                    .text_color(
                                                                                        cx.theme()
                                                                                            .danger,
                                                                                    )
                                                                                    .child(format!(
                                                                                        "−{}",
                                                                                        untracked_counts.1
                                                                                    )),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                        }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .gap_3()
                                                .child(t!("git.summary_total"))
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(file_count(total_files))
                                                        .child(diff_counts(
                                                            total_counts,
                                                            GIT_TEXT_SIZE,
                                                            cx,
                                                        )),
                                                ),
                                        )
                                })
                                .build(window, cx)
                            })
                            .into_any_element()
                    }),
            )
            .when(
                self.snapshot.is_none()
                    && self.conflict.file.is_none()
                    && matches!(
                        review.detail.comparison,
                        Comparison::Worktree { base: None, .. }
                    ),
                |panel| panel.child(self.commit_controls(cx)),
            )
            .when_some(commit, |panel, commit| {
                panel
                    .when(!commit.body.is_empty(), |panel| {
                        let oid = SharedString::from(commit.oid.clone());
                        let short = SharedString::from(commit.short.clone());
                        let subject = SharedString::from(commit.subject.clone());
                        let body = SharedString::from(commit.body.clone());
                        panel.child(
                            commit_message(
                                &commit.oid,
                                body.clone(),
                                colors,
                                !self.layout.show_details,
                                cx,
                            )
                            .on_mouse_up(
                                MouseButton::Right,
                                move |event, window, cx| {
                                    cx.stop_propagation();
                                    show_commit_text_context_menu(
                                        subject.clone(),
                                        body.clone(),
                                        oid.clone(),
                                        short.clone(),
                                        event.position,
                                        window,
                                        cx,
                                    );
                                },
                            ),
                        )
                    })
                    .when(self.layout.show_details, |panel| {
                        panel.child(self.commit_details(commit, cx, colors))
                    })
                    .when(review.detail.files.is_empty(), |panel| {
                        panel.child(
                            div()
                                .text_size(GIT_TEXT_SIZE)
                                .text_color(colors.muted)
                                .child(t!("git.no_changes")),
                        )
                    })
            })
            .when(self.only_matching, |panel| {
                panel.child(
                    div()
                        .text_size(GIT_TEXT_SIZE)
                        .text_color(colors.accent)
                        .child(
                            t!(
                                "git.shown_files",
                                shown = self.diff.read(cx).files().len(),
                                total = review.detail.files.len()
                            )
                            .into_owned(),
                        ),
                )
            })
            .when(self.layout.whitespace, |panel| {
                panel.child(
                    div()
                        .text_size(GIT_TEXT_SIZE)
                        .text_color(colors.accent)
                        .child(t!("git.whitespace_ignored")),
                )
            })
    }

    pub(super) fn commit_details(
        &self,
        commit: &Commit,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        v_flex()
            .id("git-commit-details-body")
            .debug_selector(|| "git-commit-details-body".into())
            .w_full()
            .min_h_0()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(colors.border)
            .text_size(GIT_TEXT_SIZE)
            .child({
                let oid = commit.oid.clone();
                quiet_button("git-copy-details-sha")
                    .xsmall()
                    .label(oid.clone())
                    .tooltip(t!("git.copy_commit_id"))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(oid.clone()))
                    })
            })
            .child(
                div().text_color(colors.muted).child(
                    t!(
                        "git.author",
                        name = commit.author,
                        email = commit.author_email,
                        date = display_date(&commit.authored_at)
                    )
                    .into_owned(),
                ),
            )
            .child(
                div().text_color(colors.muted).child(
                    t!(
                        "git.committer",
                        name = commit.committer,
                        email = commit.committer_email,
                        date = display_date(&commit.committed_at)
                    )
                    .into_owned(),
                ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .text_color(colors.muted)
                    .child(if commit.parents.is_empty() {
                        t!("git.root_commit")
                    } else {
                        t!("git.parent")
                    })
                    .children(
                        commit
                            .parents
                            .iter()
                            .cloned()
                            .enumerate()
                            .map(|(ix, parent)| {
                                quiet_button(("git-open-parent", ix))
                                    .xsmall()
                                    .label(git::short(&parent).to_owned())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.load_review(
                                            Selection::Commit(parent.clone(), None),
                                            false,
                                            window,
                                            cx,
                                        );
                                    }))
                            }),
                    ),
            )
    }

    pub(in crate::workspace::git_panel) fn has_image_diff(&self, path: &str) -> bool {
        let Some(review) = &self.review else {
            return false;
        };
        !review.collapsed.contains(path)
            && review
                .by_path
                .get(path)
                .is_some_and(|&ix| review.image_files[ix])
    }

    pub(in crate::workspace::git_panel) fn image_diff_row(
        &self,
        path: &SharedString,
        width: Pixels,
        rem: Pixels,
        colors: Palette,
    ) -> Option<AnyElement> {
        let review = self.review.as_ref()?;
        let &ix = review.by_path.get(path.as_str())?;
        if !review.image_files[ix] || review.collapsed.contains(path.as_str()) {
            return None;
        }
        let images = review.images.get(&ix);
        let padding = rem;
        let gap = rem * 0.75;
        let arrow_size = px(16.);
        let width =
            ((width - 2. * (padding + gap) - arrow_size) / 2.).clamp(px(0.), THUMBNAIL_SIZE.width);
        let top = (IMAGE_DIFF_HEIGHT - THUMBNAIL_SIZE.height) / 2.;
        let arrow_x = padding + width + gap;
        let slots = [padding, arrow_x + arrow_size + gap]
            .map(|x| Bounds::new(point(x, top), size(width, THUMBNAIL_SIZE.height)));
        let mut thumbnails = [None, None];
        let [before, after] = [
            (0usize, "before", t!("git.before")),
            (1, "after", t!("git.after")),
        ]
        .map(|(index, name, label)| {
            let slot = slots[index];
            let preview = div()
                .id(("git-image-thumbnail", index))
                .debug_selector(|| format!("git-image-thumbnail:{name}:{path}"))
                .aria_label(label)
                .absolute()
                .top(slot.top())
                .left(slot.left())
                .w(slot.size.width)
                .h(slot.size.height);
            let status = match images.map(|sides| &sides[index]) {
                Some(DiffImage::Ready(thumbnail)) => {
                    let fitted = ObjectFit::ScaleDown.get_bounds(slot, thumbnail.image.size(0));
                    thumbnails[index] = Some((thumbnail.image.clone(), fitted));
                    return hover_image_source(
                        preview,
                        Some(self.editor.image_hover.clone()),
                        thumbnail.hover.clone(),
                    );
                }
                Some(DiffImage::Missing) => t!("git.missing_snapshot"),
                Some(DiffImage::Unsupported) => t!("image.unsupported"),
                Some(DiffImage::Failed) => t!("image.open_failed"),
                Some(DiffImage::UnsupportedHelper) => t!("git.binary_diff"),
                None => t!("image.loading"),
            };
            preview
                .flex()
                .items_center()
                .justify_center()
                .child(div().px_2().text_xs().child(status))
        });
        Some(
            div()
                .id((ElementId::from("git-image-diff"), path.clone()))
                .debug_selector(|| format!("git-image-diff:{path}"))
                .relative()
                .h(IMAGE_DIFF_HEIGHT)
                .w_full()
                .text_color(colors.muted)
                .child(before)
                .child(after)
                .child(
                    div()
                        .absolute()
                        .left(arrow_x)
                        .top((IMAGE_DIFF_HEIGHT - arrow_size) / 2.)
                        .debug_selector(|| format!("git-image-arrow:{path}"))
                        .child(icon(
                            IconName::ArrowRight,
                            colors.muted,
                            arrow_size.as_f32(),
                        )),
                )
                .when(thumbnails.iter().any(Option::is_some), |row| {
                    row.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                for (slot, thumbnail) in slots.into_iter().zip(thumbnails) {
                                    if let Some((image, fitted)) = thumbnail {
                                        let _ = window.paint_image(
                                            Bounds::new(bounds.origin + slot.origin, slot.size),
                                            Bounds::new(bounds.origin + fitted.origin, fitted.size),
                                            Corners::default(),
                                            image,
                                            0,
                                            false,
                                        );
                                    }
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                })
                .into_any_element(),
        )
    }

    pub(in crate::workspace::git_panel) fn review_notice(
        &self,
        path: &str,
        cx: &App,
    ) -> Option<ArrowLabel> {
        let review = self.review.as_ref()?;
        let &ix = review.by_path.get(path)?;
        let file = &review.detail.files[ix];
        let document = &review.documents[ix];
        let display = &review.patch_display[ix];
        let label = if file.conflict() {
            t!("git.file_conflict")
        } else if file.submodule() {
            t!("git.submodule_changed")
        } else if change_stat(&review.stats, file).binary || document.is_binary() {
            if review.image_files[ix] {
                return None;
            }
            t!("git.binary_diff")
        } else {
            match display.truncated {
                None if display.error.is_some() => return display.error.clone().map(Into::into),
                None if !review.image_files[ix] && self.active_file(cx) == Some(ix) => {
                    t!("git.loading_changes")
                }
                None => return None,
                Some(true) => return None,
                Some(false)
                    if !file.old_mode.is_empty()
                        && !file.new_mode.is_empty()
                        && file.old_mode != file.new_mode =>
                {
                    return Some(ArrowLabel::localized(t!(
                        "git.mode_changed",
                        old = file.old_mode,
                        new = file.new_mode
                    )));
                }
                Some(false) => t!("git.no_text_diff"),
            }
        };
        Some(label.into())
    }

    pub(super) fn diff_view(
        &self,
        review: &Review,
        colors: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        let detail = review.detail.clone();
        let stage_allowed = detail.status.is_some() && self.current_worktree();
        let stage_busy = self.writes_busy(cx);
        let by_path = review.by_path.clone();
        let selected = self.diff.read(cx).selected_lines();
        let (font_size, line_height, editor_font) = self
            .workspace
            .read_with(cx, |workspace, _| {
                let editor = &workspace.config.current().editor;
                (
                    px(editor.font_size as f32),
                    editor.line_height as f32,
                    workspace.editor_font.clone(),
                )
            })
            .unwrap_or_else(|_| {
                (
                    cx.theme().mono_font_size,
                    crate::config::Editor::default().line_height as f32,
                    None,
                )
            });
        let header = move |path: &str, text_progress: f32, cx: &mut App| {
            let Some(&ix) = by_path.get(path) else {
                return div().into_any_element();
            };
            let file = &detail.files[ix];
            let Some((display, counts, can_open, subrepo_target)) = view
                .read_with(cx, |this, _| {
                    let review = this.review.as_ref()?;
                    if !Arc::ptr_eq(&review.detail, &detail) {
                        return None;
                    }
                    let subrepo_target = file
                        .submodule()
                        .then(|| {
                            let ws_path = this.workspace_path(&file.path);
                            this.has_subrepo(&ws_path).then_some(ws_path)
                        })
                        .flatten();
                    Some((
                        review.patch_display[ix].clone(),
                        review
                            .counts
                            .get(&ix)
                            .copied()
                            .or(change_stat(&review.stats, file).counts),
                        review.openable[ix],
                        subrepo_target,
                    ))
                })
                .ok()
                .flatten()
            else {
                return div().into_any_element();
            };
            let view_for_menu = view.clone();
            let failed = display.error.is_some();
            let path = file.path.clone();
            let title =
                ArrowLabel::path(&path, file.old_path.as_deref().filter(|old| *old != path));
            let state = file.worktree.clone();
            let show_stage = stage_allowed && state.as_ref().is_some_and(|state| !state.conflict);
            let editor_view = view.clone();
            let editor_path = path.clone();
            let editor_selector = format!("git-open-file-in-editor:{path}");
            let menu_selector = format!("git-file-menu:{path}");
            let menu_detail = detail.clone();
            let line = selected
                .as_ref()
                .filter(|range| range.path().as_str() == path)
                .map(|range| (range.side(), range.start()));
            let notice = match display.truncated {
                Some(_) if failed => Some(t!("git.patch_read_failed")),
                Some(true) => Some(t!("git.truncated")),
                _ => None,
            };
            let file_name_size = file_name_font_size(cx);
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .text_size(px(file_name_size))
                .child(status_badge(file, colors, file_name_size, cx))
                .child(super::super::editor::file_header_name(
                    title,
                    colors,
                    text_progress,
                    cx.theme().mode.is_dark(),
                ))
                .when_some(notice, |row, label| {
                    row.child(div().text_color(colors.warning).child(label))
                })
                .when_some(counts, |row, counts| {
                    row.child(diff_counts(counts, GIT_TEXT_SIZE, cx))
                })
                .when_some(subrepo_target, |row, target| {
                    let sub_view = view.clone();
                    let selector = format!("git-open-submodule:{path}");
                    row.child(
                        action_button(("git-open-submodule", ix))
                            .small()
                            .h(px(24.))
                            .secondary()
                            .icon(IconName::FolderGit2)
                            .icon_size(px(12.))
                            .label(t!("git.open_subrepo"))
                            .debug_selector(move || selector)
                            .on_click(move |_, window, cx| {
                                _ = sub_view.update(cx, |panel, cx| {
                                    panel.select_subrepo(Some(target.clone()), window, cx);
                                });
                            }),
                    )
                })
                .when(file.conflict(), |row| {
                    let resolve_view = view.clone();
                    let resolve_path = path.clone();
                    let selector = format!("git-resolve-conflict:{path}");
                    row.child(
                        action_button(("git-resolve-conflict", ix))
                            .small()
                            .h(px(24.))
                            .secondary()
                            .icon(IconName::GitMerge)
                            .icon_size(px(12.))
                            .label(t!("conflict.resolve_in_panel"))
                            .debug_selector(move || selector)
                            .on_click(move |_, window, cx| {
                                _ = resolve_view.update(cx, |panel, cx| {
                                    panel.open_conflict_file(&resolve_path, window, cx);
                                });
                            }),
                    )
                })
                .child(
                    compact_icon_button(
                        ("git-open-file-in-editor", ix),
                        IconName::Pencil,
                        t!("git.open_in_editor"),
                    )
                    .debug_selector(move || editor_selector)
                    .tooltip(if can_open {
                        t!("git.open_in_editor")
                    } else {
                        t!("git.missing_worktree_file")
                    })
                    .disabled(!can_open)
                    .on_click(move |_, window, cx| {
                        _ = editor_view.update(cx, |panel, cx| {
                            panel.open_diff_file_in_editor(&editor_path, window, cx);
                        });
                    }),
                )
                .child(
                    compact_icon_button(
                        ("git-file-menu", ix),
                        IconName::Ellipsis,
                        t!("git.file_actions"),
                    )
                    .debug_selector(move || menu_selector)
                    .tooltip(
                        display
                            .error
                            .filter(|_| display.truncated.is_some())
                            .unwrap_or_else(|| t!("git.file_actions").into()),
                    )
                    .dropdown_menu(move |mut menu, window, cx| {
                        let path_copy = path.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t!("git.copy_path"))
                                .icon(IconName::Link2)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        path_copy.clone(),
                                    ));
                                }),
                        );
                        for (side, label) in [
                            (Side::Old, t!("git.view_before")),
                            (Side::New, t!("git.view_after")),
                        ] {
                            let view = view_for_menu.clone();
                            let line = line
                                .filter(|(diff_side, _)| {
                                    (*diff_side == DiffSide::Original) == (side == Side::Old)
                                })
                                .map_or(1, |(_, line)| line);
                            menu =
                                menu.item(PopupMenuItem::new(label).icon(IconName::Eye).on_click(
                                    move |_, window, cx| {
                                        _ = view.update(cx, |this, cx| {
                                            this.open_layer_snapshot(
                                                ix,
                                                this.document_layer(),
                                                side,
                                                line,
                                                window,
                                                cx,
                                            )
                                        });
                                    },
                                ));
                        }
                        let view = view_for_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t!("git.more_context"))
                                .icon(IconName::UnfoldVertical)
                                .on_click(move |_, window, cx| {
                                    _ = view.update(cx, |this, cx| {
                                        this.reload_patch(ix, true, window, cx)
                                    });
                                }),
                        );
                        if failed {
                            let view = view_for_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("git.retry_patch"))
                                    .icon(IconName::RefreshCw)
                                    .on_click(move |_, window, cx| {
                                        _ = view.update(cx, |this, cx| {
                                            this.reload_patch(ix, false, window, cx)
                                        });
                                    }),
                            );
                        }
                        if show_stage && let Some(state) = &state {
                            menu = menu.separator();
                            for (staged, label, allowed) in [
                                (
                                    true,
                                    t!("git.stage_file"),
                                    state.untracked || state.unstaged,
                                ),
                                (false, t!("git.unstage"), state.staged),
                            ] {
                                let view = view_for_menu.clone();
                                let path = path.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .icon(if staged {
                                            IconName::Plus
                                        } else {
                                            IconName::Minus
                                        })
                                        .disabled(!allowed || stage_busy)
                                        .on_click(move |_, window, cx| {
                                            _ = view.update(cx, |this, cx| {
                                                this.stage_files(
                                                    vec![path.clone()],
                                                    staged,
                                                    window,
                                                    cx,
                                                )
                                            });
                                        }),
                                );
                            }
                            for item in super::super::tree::worktree_restore_items(
                                &view_for_menu,
                                &menu_detail,
                                &[ix],
                                &path,
                                false,
                                cx,
                            ) {
                                menu = menu.item(item);
                            }
                        }
                        let revision_items = super::super::tree::revision_restore_items(
                            &view_for_menu,
                            &menu_detail,
                            ix,
                            cx,
                        );
                        super::super::tree::append_revision_restore_submenu(
                            menu,
                            revision_items,
                            true,
                            window,
                            cx,
                        )
                    }),
                )
                .into_any_element()
        };
        self.editor.render(
            self,
            font_size,
            line_height,
            editor_font,
            colors,
            stage_allowed && self.backend.supports_git_edit(),
            header,
            move |panel, cx| {
                panel
                    .review
                    .as_ref()
                    .map(|review| panel.summary(review, cx, colors).into_any_element())
            },
            window,
            cx,
        )
    }

    pub(super) fn snapshot_view(
        &self,
        snapshot: &Snapshot,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let file = &snapshot.detail.files[snapshot.file];
        let path = if snapshot.side == Side::Old {
            file.old_path.as_ref().unwrap_or(&file.path)
        } else {
            &file.path
        };
        v_flex()
            .id("git-snapshot")
            .debug_selector(|| "git-snapshot".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .h(px(42.))
                    .flex_shrink_0()
                    .gap_2()
                    .px_2()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        quiet_button("git-back-to-diff")
                            .small()
                            .icon(IconName::ArrowLeft)
                            .label(t!("git.back_to_changes"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.snapshot = None;
                                this.snapshot_task = Task::ready(());
                                this.prefetch_patches(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_semibold()
                            .child(path.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(7.))
                            .bg(colors.soft)
                            .children(
                                [(Side::Old, t!("git.before")), (Side::New, t!("git.after"))].map(
                                    |(side, label)| {
                                        quiet_button(match side {
                                            Side::Old => "snapshot-before",
                                            Side::New => "snapshot-after",
                                        })
                                        .small()
                                        .label(label)
                                        .selected(snapshot.side == side)
                                        .toggled(snapshot.side == side)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                if this
                                                    .snapshot
                                                    .as_ref()
                                                    .is_some_and(|current| current.side != side)
                                                {
                                                    this.read_snapshot(side, 1, window, cx);
                                                }
                                            }),
                                        )
                                    },
                                ),
                            ),
                    )
                    .when_some(snapshot.editor.clone(), |row, editor| {
                        row.child(
                            icon_control(
                                "git-copy-snapshot",
                                IconName::Copy,
                                t!("git.copy_snapshot"),
                                false,
                            )
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    editor.read(cx).text().to_string(),
                                ))
                            }),
                        )
                    }),
            )
            .when(snapshot.loading, |panel| {
                panel.child(message(t!("git.loading_snapshot"), colors.muted))
            })
            .when_some(snapshot.notice.clone(), |panel, notice| {
                panel.child(message(notice, colors.muted))
            })
            .when_some(snapshot.editor.as_ref(), |panel, editor| {
                panel.child(
                    div().flex_1().min_h_0().w_full().child(
                        Editor::new(editor)
                            .readonly(true)
                            .bordered(false)
                            .size_full(),
                    ),
                )
            })
    }

    pub(super) fn conflict_view(
        &self,
        path: &str,
        colors: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel_back = cx.weak_entity();
        let panel_next = cx.weak_entity();
        let panel_open = cx.weak_entity();
        let ws_open = self.workspace.clone();
        let path_buf = PathBuf::from(path);
        let path_open = path_buf.clone();
        let callbacks = ConflictToolbarCallbacks {
            on_back: Some(Rc::new(move |window, cx| {
                _ = panel_back.update(cx, |panel, cx| {
                    panel.clear_conflict_file();
                    panel.prefetch_patches(window, cx);
                    cx.notify();
                });
            })),
            on_open_in_editor: Some(Rc::new(move |window, cx| {
                _ = panel_open.update(cx, |panel, cx| {
                    panel.reset_diff_vim(cx);
                });
                _ = ws_open.update(cx, |workspace, cx| {
                    workspace.open_conflict_in_workspace(&path_open, window, cx);
                });
            })),
            on_next_file: Some(Rc::new(move |_, next_path, window, cx| {
                _ = panel_next.update(cx, |panel, cx| {
                    if let Some(next) = next_path {
                        panel.open_conflict_file(&next, window, cx);
                    } else {
                        panel.clear_conflict_file();
                        panel.refresh_after_edit(window, cx);
                    }
                });
            })),
        };

        let Some(workspace) = self.workspace.upgrade() else {
            return div().into_any_element();
        };

        let loading = self.conflict.loading;
        let error = self.conflict.error.clone();
        let rel = path.to_owned();
        let callbacks_fallback = callbacks.clone();

        workspace.update(cx, |ws, ws_cx| {
            if ws.is_special_conflict(&path_buf) {
                return render_special_conflict_view(
                    ws,
                    &path_buf,
                    ConflictToolbarHost::GitPanel,
                    callbacks,
                    colors,
                    ws_cx,
                );
            }
            if let Some(file) = ws.files.get(&path_buf)
                && !file.large_file
            {
                let editor_background = code_theme::surface(
                    ws.config.current().appearance.code_theme,
                    ws_cx.theme().mode,
                );
                let locked = ws.file_editor_locked(file);
                let name = file_name(&path_buf).to_owned();
                let path_next = path_buf.clone();
                let path_prev = path_buf.clone();
                let path_resolve = path_buf.clone();
                let path_save = path_buf.clone();
                let on_next_cb = callbacks.on_next_file.clone();
                let toolbar = render_conflict_toolbar(
                    ws,
                    &path_buf,
                    ConflictToolbarHost::GitPanel,
                    callbacks,
                    colors,
                    ws_cx,
                );
                let editor_pane =
                    editor_scroll_viewport(&file.editor, editor_background, !ws.locator.open)
                        .id("git-conflict-editor")
                        .debug_selector(|| "git-conflict-editor".into())
                        .key_context("ConflictEditor")
                        .on_action(ws_cx.listener(move |this, _: &NextConflict, window, cx| {
                            this.step_conflict(&path_next, true, window, cx);
                        }))
                        .on_action(
                            ws_cx.listener(move |this, _: &PreviousConflict, window, cx| {
                                this.step_conflict(&path_prev, false, window, cx);
                            }),
                        )
                        .on_action(ws_cx.listener(
                            move |this, _: &MarkConflictResolved, window, cx| {
                                let cb = on_next_cb.as_ref().map(|rc| {
                                    let rc = rc.clone();
                                    Box::new(
                                move |ws: &mut Workspace,
                                      next: Option<String>,
                                      window: &mut Window,
                                      cx: &mut Context<Workspace>| {
                                    rc(ws, next, window, cx);
                                },
                            )
                                as Box<
                                    dyn FnOnce(
                                        &mut Workspace,
                                        Option<String>,
                                        &mut Window,
                                        &mut Context<Workspace>,
                                    ),
                                >
                                });
                                this.mark_conflict_resolved(&path_resolve, cb, window, cx);
                            },
                        ))
                        .on_action(ws_cx.listener(move |this, _: &SaveFile, window, cx| {
                            this.start_save(path_save.clone(), false, window, cx);
                        }))
                        .on_action(CopyPathAndLine::copy)
                        .on_action(ws_cx.listener(Workspace::copy_code_screenshot))
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(
                            Editor::new(&file.editor)
                                .text_size(px(ws.config.current().editor.font_size as f32))
                                .line_height(relative(
                                    ws.config.current().editor.line_height as f32,
                                ))
                                .font_family(ws.editor_font_family(ws_cx))
                                .font_features(code_font_features(
                                    ws.config.current().editor.ligatures,
                                ))
                                .appearance(false)
                                .bordered(false)
                                .readonly(locked)
                                .size_full()
                                .aria_label(name)
                                .map(|editor| {
                                    let path = file.path.clone();
                                    let editor_state = file.editor.clone();
                                    editor.extend_context_menu(move |menu, window, app| {
                                        let editor = editor_state.read(app);
                                        let menu = match editor_row_at_point(
                                            editor,
                                            window.mouse_position(),
                                        ) {
                                            Some(row) => {
                                                CopyPathAndLine::new(&path, row + 1).menu(menu)
                                            }
                                            None => menu,
                                        };
                                        crate::workspace::code_screenshot::CopyCodeScreenshot(
                                            editor_state.entity_id(),
                                        )
                                        .menu(menu, editor)
                                    })
                                }),
                        )
                        .children(file.caret_hints.popup(&file.editor, window, ws_cx))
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
                        });

                return v_flex()
                    .id("git-conflict-view")
                    .debug_selector(|| "git-conflict-view".into())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(toolbar)
                    .when_some(file.document.disk_issue, |col, issue| {
                        col.child(
                            v_flex()
                                .px_3()
                                .py_2()
                                .text_sm()
                                .text_color(colors.warning)
                                .child(t!("file_details.disk_changed"))
                                .child(crate::workspace::file_details::reason(issue)),
                        )
                    })
                    .child(editor_pane)
                    .into_any_element();
            }

            let on_back = callbacks_fallback.on_back.clone();
            let on_open = callbacks_fallback.on_open_in_editor.clone();
            v_flex()
                .id("git-conflict-view")
                .debug_selector(|| "git-conflict-view".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    h_flex()
                        .h(super::super::GIT_TOOLBAR_HEIGHT)
                        .w_full()
                        .px_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .bg(colors.soft)
                        .border_b_1()
                        .border_color(colors.border)
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .when_some(on_back, |row, on_back| {
                                    row.child(
                                        compact_icon_button(
                                            "conflict-toolbar-back",
                                            IconName::ArrowLeft,
                                            t!("conflict.back_to_changes"),
                                        )
                                        .on_click(move |_, window, cx| on_back(window, cx)),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_medium()
                                        .text_color(colors.ink)
                                        .child(rel),
                                ),
                        )
                        .when_some(on_open, |row, on_open| {
                            row.child(
                                quiet_button("conflict-open-in-editor")
                                    .small()
                                    .h(px(24.))
                                    .icon(IconName::Pencil)
                                    .icon_size(px(12.))
                                    .label(t!("conflict.open_in_editor"))
                                    .on_click(move |_, window, cx| on_open(window, cx)),
                            )
                        }),
                )
                .child(if loading {
                    message(t!("workspace.opening_file"), colors.muted).into_any_element()
                } else if let Some(error) = error {
                    message(error, colors.warning).into_any_element()
                } else {
                    message(t!("git.file_conflict"), colors.muted).into_any_element()
                })
                .into_any_element()
        })
    }
}

pub(super) const MESSAGE_PREVIEW_LINES: usize = 8;

pub(super) fn commit_message_box(
    oid: &str,
    colors: Palette,
    preview: bool,
    cx: &App,
) -> Stateful<Div> {
    let line_height = px((text_base_size(cx) * MESSAGE_LINE_HEIGHT).round());
    div()
        .id((
            ElementId::from(if preview {
                "git-commit-message"
            } else {
                "git-full-commit-message"
            }),
            SharedString::from(oid.to_owned()),
        ))
        .debug_selector(|| {
            if preview {
                "git-commit-message"
            } else {
                "git-full-commit-message"
            }
            .into()
        })
        .w_full()
        .text_size(px(text_base_size(cx)))
        .line_height(relative(MESSAGE_LINE_HEIGHT))
        .text_color(colors.ink)
        .when(preview, |body| {
            body.line_clamp(MESSAGE_PREVIEW_LINES)
                .text_ellipsis()
                .max_h(line_height * MESSAGE_PREVIEW_LINES)
        })
}

pub(super) fn commit_message(
    oid: &str,
    body: SharedString,
    colors: Palette,
    preview: bool,
    cx: &App,
) -> Stateful<Div> {
    let text_id = ElementId::from(if preview {
        "git-commit-message-text"
    } else {
        "git-full-commit-message-text"
    });
    commit_message_box(oid, colors, preview, cx).child(gpui_base::SelectableText::new(
        (text_id, SharedString::from(oid.to_owned())),
        body,
    ))
}

fn show_commit_text_context_menu(
    subject: SharedString,
    body: SharedString,
    oid: SharedString,
    short: SharedString,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    window.defer(cx, move |window, cx| {
        let menu = gpui_component::menu::PopupMenu::build(window, cx, move |mut menu, _, _| {
            if !selected.trim().is_empty() {
                let text = selected.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(t!("menu.copy"))
                            .icon(IconName::Copy)
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            }),
                    )
                    .separator();
            }
            let full_message = if body.is_empty() {
                subject.to_string()
            } else {
                format!("{subject}\n\n{body}")
            };
            menu = menu
                .item(
                    PopupMenuItem::new(t!("git.copy_commit_message"))
                        .icon(IconName::FileText)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(full_message.clone()));
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.copy_commit_subject"))
                        .icon(IconName::Type)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(subject.to_string()));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t!("git.copy_commit_id"))
                        .icon(IconName::Hash)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(oid.to_string()));
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("git.copy_short_commit_id"))
                        .icon(IconName::Hash)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(short.to_string()));
                        }),
                );
            menu
        });
        if !menu.read(cx).is_empty() {
            gpui_component::menu::PopupMenu::show_at(menu, position, window, cx);
        }
    });
}

pub(in crate::workspace::git_panel) fn display_date(date: &str) -> String {
    match date.get(..19) {
        Some(value) => format!(
            "{}{}",
            value.replace('T', " "),
            date.get(19..)
                .map_or(String::new(), |zone| format!(" {zone}"))
        ),
        None => date.to_owned(),
    }
}

pub(super) fn center_empty(
    label: impl Into<SharedString>,
    glyph: IconName,
    colors: Palette,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .gap_3()
        .text_color(colors.muted)
        .child(icon(glyph, colors.accent, 26.))
        .child(label.into())
}

pub(in crate::workspace::git_panel) fn diff_counts(
    (add, del): (usize, usize),
    font_size: Pixels,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .flex_shrink_0()
        .gap_1()
        .text_size(font_size)
        .child(
            div()
                .text_color(cx.theme().success)
                .child(format!("+{add}")),
        )
        .child(div().text_color(cx.theme().danger).child(format!("−{del}")))
}

pub(in crate::workspace::git_panel) fn status_badge(
    file: &git::ChangedFile,
    colors: Palette,
    reference: f32,
    cx: &App,
) -> Div {
    let color = super::super::status_color(file.code, colors, cx);
    let text: SharedString = if file.conflict() {
        file.worktree
            .as_ref()
            .and_then(|state| state.conflict_kind)
            .map(|kind| SharedString::from(kind.code()))
            .unwrap_or_else(|| SharedString::from("U"))
    } else {
        file.code.to_string().into()
    };
    let multi = text.len() > 1;
    div()
        .when(multi, |badge| badge.min_w(px(22.)).px_1())
        .when(!multi, |badge| badge.w(px(18.)))
        .h(px(18.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .text_size(GIT_BADGE_SIZE)
        .font_medium()
        .text_center()
        .bg(color.opacity(0.13))
        .text_color(color)
        .child(
            div()
                .relative()
                .top(baseline_shift(cx, GIT_BADGE_SIZE.as_f32(), reference))
                .child(text),
        )
}
