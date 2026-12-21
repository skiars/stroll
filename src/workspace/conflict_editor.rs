use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{
        EditorState, GutterDecoration, GutterDecorationCollection, LineBackground, LineOverlay,
        RopeExt as _, TextDecoration, TextDecorationCollection, VirtualLineSection,
    },
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;
use similar::{DiffOp, TextDiff};

use crate::{
    git::{self, ConflictChoice, ConflictKind, ConflictOperationKind},
    image_viewer,
    repository::Repository,
};

use super::{
    FILE_TOOLBAR_HEIGHT, Palette, Workspace, WorkspaceView, action_button,
    code_theme::{self, ConflictPalette},
    compact_icon_button, file_name, file_type_icon, icon,
    image_preview::{decode_preview, display_size, preview_image},
    reveal_editor_range, toast, untitled,
};

actions!(
    workspace,
    [NextConflict, PreviousConflict, MarkConflictResolved]
);

/// Disjoint action-ID range for conflict gutter marks (well below `COMMIT_ACTION_START`).
pub(super) const CONFLICT_ACTION_START: usize = usize::MAX / 4;

const SPECIAL_THUMBNAIL_MAX: u32 = 320;
const SPECIAL_TEXT_PREVIEW_LINES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConflictToolbarHost {
    Workspace,
    GitPanel,
}

#[derive(Clone, Default)]
pub(super) struct ConflictToolbarCallbacks {
    pub on_back: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    pub on_open_in_editor: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    pub on_next_file:
        Option<Rc<dyn Fn(&mut Workspace, Option<String>, &mut Window, &mut Context<Workspace>)>>,
}

#[derive(Clone)]
pub(super) struct SpecialConflictImages {
    pub ours: Option<Result<(Arc<RenderImage>, Size<u32>), SharedString>>,
    pub theirs: Option<Result<(Arc<RenderImage>, Size<u32>), SharedString>>,
}

/// Per-buffer conflict parsing, 3-way analysis, and editor decoration state.
pub(super) struct ConflictBufferState {
    text_decorations: TextDecorationCollection,
    gutter_marks: GutterDecorationCollection,
    pub(super) file_data: Option<git::ConflictFileData>,
    pub(super) parse: Option<git::ConflictParseResult>,
    pub(super) analyses: Vec<git::ConflictAnalysisEntry>,
    pub(super) expanded_base: HashSet<usize>,
    pub(super) all_base_expanded: bool,
    pub(super) base_dirty: bool,
    pub(super) active: bool,
    pub(super) initial_conflict_count: usize,
}

impl ConflictBufferState {
    pub(super) fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let (text_decorations, gutter_marks) = editor.update(cx, |editor, cx| {
            (
                editor.create_decorations_collection(Vec::new(), cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
            )
        });
        Self {
            text_decorations,
            gutter_marks,
            file_data: None,
            parse: None,
            analyses: Vec::new(),
            expanded_base: HashSet::new(),
            all_base_expanded: false,
            base_dirty: false,
            active: false,
            initial_conflict_count: 0,
        }
    }

    pub(super) fn clear(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        let was_active = self.active;
        self.active = false;
        self.parse = None;
        self.analyses.clear();
        self.expanded_base.clear();
        self.all_base_expanded = false;
        self.base_dirty = false;
        self.initial_conflict_count = 0;
        self.text_decorations.clear(cx);
        self.gutter_marks.clear(cx);
        if was_active {
            editor.update(cx, |editor, cx| {
                editor.clear_line_backgrounds(cx);
                editor.clear_line_overlays(cx);
                editor.clear_virtual_lines(cx);
            });
        }
    }

    pub(super) fn conflict_count(&self) -> usize {
        self.parse.as_ref().map_or(0, |parse| parse.conflicts.len())
    }

    pub(super) fn unresolved_marker_count(&self) -> usize {
        self.parse.as_ref().map_or(0, |parse| {
            parse.conflicts.len() + parse.malformed_marker_lines.len()
        })
    }

    pub(super) fn auto_resolvable_count(&self) -> usize {
        self.analyses
            .iter()
            .filter(|entry| entry.auto_resolve.is_some())
            .count()
    }
}

pub(super) fn repo_relative_path(repo: Option<&Repository>, path: &Path) -> Option<String> {
    let _repo = repo?;
    if path.is_absolute() || untitled::is_untitled(path) {
        return None;
    }
    Some(path.to_string_lossy().replace('\\', "/"))
}

pub(super) fn session_entry<'a>(
    session: Option<&'a git::ConflictSession>,
    repo: Option<&Repository>,
    path: &Path,
) -> Option<&'a git::ConflictedFileEntry> {
    let rel = repo_relative_path(repo, path)?;
    session?.unresolved.iter().find(|entry| entry.path == rel)
}

pub(super) fn is_special_conflict_entry(entry: &git::ConflictedFileEntry) -> bool {
    entry.submodule
        || entry.binary
        || matches!(
            entry.kind,
            ConflictKind::DeletedByUs | ConflictKind::DeletedByThem | ConflictKind::BothDeleted
        )
}

pub(super) fn is_special_conflict_data(data: &git::ConflictFileData) -> bool {
    data.disk_binary
        || matches!(
            data.kind,
            ConflictKind::DeletedByUs | ConflictKind::DeletedByThem | ConflictKind::BothDeleted
        )
        || [&data.base, &data.ours, &data.theirs]
            .into_iter()
            .flatten()
            .any(|blob| blob.binary || blob.mode == "160000")
        || (data.disk_text.is_none()
            && !data.disk_binary
            && (data.ours.is_none() || data.theirs.is_none()))
}

pub(super) fn operation_short_title(operation: Option<&ConflictOperationKind>) -> String {
    match operation {
        Some(ConflictOperationKind::Merge {
            incoming: Some(branch),
            ..
        }) => t!("conflict.op_merge", branch = branch).into_owned(),
        Some(ConflictOperationKind::Merge { incoming: None, .. }) => {
            t!("conflict.op_merge_plain").into_owned()
        }
        Some(ConflictOperationKind::Rebase {
            step: Some((cur, total)),
            commit,
            ..
        }) => {
            let base = t!("conflict.op_rebase_step", current = cur, total = total).into_owned();
            if let Some(c) = commit {
                format!("{base} · {}", c.short)
            } else {
                base
            }
        }
        Some(ConflictOperationKind::Rebase { commit, .. }) => {
            let base = t!("conflict.op_rebase").into_owned();
            if let Some(c) = commit {
                format!("{base} · {}", c.short)
            } else {
                base
            }
        }
        Some(ConflictOperationKind::CherryPick {
            step: Some((cur, total)),
            ..
        }) => t!("conflict.op_cherry_pick_step", current = cur, total = total).into_owned(),
        Some(ConflictOperationKind::CherryPick { .. }) => {
            t!("conflict.op_cherry_pick").into_owned()
        }
        Some(ConflictOperationKind::Revert {
            step: Some((cur, total)),
            ..
        }) => t!("conflict.op_revert_step", current = cur, total = total).into_owned(),
        Some(ConflictOperationKind::Revert { .. }) => t!("conflict.op_revert").into_owned(),
        Some(ConflictOperationKind::Unmerged) | None => t!("conflict.op_unmerged").into_owned(),
    }
}

pub(super) fn conflict_kind_label(kind: ConflictKind) -> SharedString {
    match kind {
        ConflictKind::BothModified => t!("conflict.kind_uu"),
        ConflictKind::BothAdded => t!("conflict.kind_aa"),
        ConflictKind::BothDeleted => t!("conflict.kind_dd"),
        ConflictKind::DeletedByUs => t!("conflict.kind_du"),
        ConflictKind::DeletedByThem => t!("conflict.kind_ud"),
        ConflictKind::AddedByUs => t!("conflict.kind_au"),
        ConflictKind::AddedByThem => t!("conflict.kind_ua"),
    }
    .into()
}

pub(super) fn short_side_label(session: Option<&git::ConflictSession>, is_ours: bool) -> String {
    match (session.and_then(|s| s.operation.as_ref()), is_ours) {
        (Some(ConflictOperationKind::Rebase { .. }), true) => "Target".to_owned(),
        (Some(ConflictOperationKind::Rebase { .. }), false) => "Replaying".to_owned(),
        (_, true) => "Current".to_owned(),
        (_, false) => "Incoming".to_owned(),
    }
}

pub(super) fn theirs_side_hint(operation: Option<&ConflictOperationKind>) -> SharedString {
    match operation {
        Some(ConflictOperationKind::Rebase { .. }) => t!("conflict.replaying_hint"),
        Some(ConflictOperationKind::CherryPick { .. }) => t!("conflict.picked_hint"),
        Some(ConflictOperationKind::Revert { .. }) => t!("conflict.reverted_hint"),
        _ => t!("conflict.incoming_hint"),
    }
    .into()
}

fn apply_conflict_edits_preserving_caret(
    editor: &Entity<EditorState>,
    edits: &[(Range<usize>, String)],
    window: &mut Window,
    cx: &mut App,
) {
    if edits.is_empty() {
        return;
    }
    let edits_for_map = edits.to_vec();
    editor.update(cx, |editor, cx| {
        let scroll = editor.scroll_offset();
        editor.edit_ranges_mapping_selections(
            edits,
            None,
            move |text, old| {
                let mut delta = 0isize;
                for (range, replacement) in &edits_for_map {
                    if old <= range.start {
                        break;
                    }
                    if old < range.end {
                        return (range.start as isize + delta)
                            .max(0)
                            .min(text.len() as isize) as usize;
                    }
                    delta += replacement.len() as isize - (range.end - range.start) as isize;
                }
                (old as isize + delta).max(0).min(text.len() as isize) as usize
            },
            window,
            cx,
        );
        editor.set_scroll_offset(scroll, cx);
    });
}

pub(super) fn auto_resolve_reason_label(reason: git::AutoResolveReason) -> SharedString {
    match reason {
        git::AutoResolveReason::IdenticalSides => t!("conflict.reason_identical"),
        git::AutoResolveReason::NonConflictingSubHunks => t!("conflict.reason_subhunks"),
        git::AutoResolveReason::WhitespaceOnly => t!("conflict.reason_whitespace"),
        git::AutoResolveReason::SameLineTokenMerge => t!("conflict.reason_tokens"),
        git::AutoResolveReason::ImportBlockMerge => t!("conflict.reason_imports"),
        git::AutoResolveReason::IndependentAdditions => t!("conflict.reason_additions"),
    }
    .into()
}

fn line_offsets(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(ix, _)| ix + 1))
        .chain(std::iter::once(text.len()))
        .collect()
}

fn line_content_range(text: &str, offsets: &[usize], line: usize) -> Option<Range<usize>> {
    let start = *offsets.get(line)?;
    let raw_end = *offsets.get(line + 1)?;
    let slice = text.get(start..raw_end)?;
    let trimmed = slice.trim_end_matches(['\r', '\n']);
    Some(start..start + trimmed.len())
}

fn split_lines_keep_eol(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n').collect()
}

fn collect_diff_hunks(
    base_lines: &[&str],
    target_lines: &[&str],
) -> Vec<(Range<usize>, Range<usize>)> {
    let diff = TextDiff::from_slices(base_lines, target_lines);
    let mut hunks = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index, old_len, ..
            } => hunks.push((old_index..old_index + old_len, op.new_range())),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => hunks.push((old_index..old_index, new_index..new_index + new_len)),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => hunks.push((
                old_index..old_index + old_len,
                new_index..new_index + new_len,
            )),
        }
    }
    hunks
}

/// Reconstructs standard Git 2-way conflict marker text from Stage 1 (Base), Stage 2 (Ours),
/// and Stage 3 (Theirs) contents without touching disk.
pub(super) fn build_three_way_conflict_text(
    base: Option<&str>,
    ours: Option<&str>,
    theirs: Option<&str>,
    ours_label: &str,
    theirs_label: &str,
) -> String {
    let ours_text = ours.unwrap_or_default();
    let theirs_text = theirs.unwrap_or_default();
    if ours_text == theirs_text {
        return ours_text.to_owned();
    }

    let push_conflict = |out: &mut String, ours_chunk: &str, theirs_chunk: &str| {
        out.push_str("<<<<<<< ");
        out.push_str(ours_label);
        out.push('\n');
        out.push_str(ours_chunk);
        if !ours_chunk.is_empty() && !ours_chunk.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("=======\n");
        out.push_str(theirs_chunk);
        if !theirs_chunk.is_empty() && !theirs_chunk.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(">>>>>>> ");
        out.push_str(theirs_label);
        out.push('\n');
    };

    let Some(base_text) = base else {
        let ours_lines = split_lines_keep_eol(ours_text);
        let theirs_lines = split_lines_keep_eol(theirs_text);
        let diff = TextDiff::from_slices(&ours_lines, &theirs_lines);
        let mut out = String::new();
        for op in diff.ops() {
            match *op {
                DiffOp::Equal { old_index, len, .. } => {
                    for line in &ours_lines[old_index..old_index + len] {
                        out.push_str(line);
                    }
                }
                _ => {
                    let ours_chunk: String = ours_lines[op.old_range()].concat();
                    let theirs_chunk: String = theirs_lines[op.new_range()].concat();
                    push_conflict(&mut out, &ours_chunk, &theirs_chunk);
                }
            }
        }
        return out;
    };

    let base_lines = split_lines_keep_eol(base_text);
    let ours_lines = split_lines_keep_eol(ours_text);
    let theirs_lines = split_lines_keep_eol(theirs_text);
    let ours_hunks = collect_diff_hunks(&base_lines, &ours_lines);
    let theirs_hunks = collect_diff_hunks(&base_lines, &theirs_lines);

    let mut out = String::new();
    let mut base_pos = 0usize;
    let mut oi = 0usize;
    let mut ti = 0usize;

    while oi < ours_hunks.len() || ti < theirs_hunks.len() {
        let next_ours = ours_hunks.get(oi);
        let next_theirs = theirs_hunks.get(ti);
        match (next_ours, next_theirs) {
            (Some(oh), Some(th)) => {
                // Check if hunks do not overlap (strictly ordered; empty insertions at different spots don't collide,
                // empty insertions at the same base line DO conflict).
                let ours_before_theirs = if oh.0.is_empty() && th.0.is_empty() {
                    oh.0.start < th.0.start
                } else {
                    oh.0.end <= th.0.start && !(oh.0.end == th.0.start && oh.0.start == th.0.start)
                };
                let theirs_before_ours = if oh.0.is_empty() && th.0.is_empty() {
                    th.0.start < oh.0.start
                } else {
                    th.0.end <= oh.0.start && !(th.0.end == oh.0.start && th.0.start == oh.0.start)
                };

                if ours_before_theirs {
                    for line in &base_lines[base_pos..oh.0.start] {
                        out.push_str(line);
                    }
                    for line in &ours_lines[oh.1.clone()] {
                        out.push_str(line);
                    }
                    base_pos = oh.0.end;
                    oi += 1;
                } else if theirs_before_ours {
                    for line in &base_lines[base_pos..th.0.start] {
                        out.push_str(line);
                    }
                    for line in &theirs_lines[th.1.clone()] {
                        out.push_str(line);
                    }
                    base_pos = th.0.end;
                    ti += 1;
                } else {
                    // Overlapping or simultaneous edit: expand region to cover all chained overlaps.
                    let region_base_start = oh.0.start.min(th.0.start);
                    let mut region_base_end = oh.0.end.max(th.0.end);
                    let mut ours_range = oh.1.clone();
                    let mut theirs_range = th.1.clone();
                    oi += 1;
                    ti += 1;
                    loop {
                        let mut extended = false;
                        while let Some(next_o) = ours_hunks.get(oi) {
                            let overlaps = next_o.0.start < region_base_end
                                || (next_o.0.start == region_base_end && next_o.0.is_empty());
                            if !overlaps {
                                break;
                            }
                            region_base_end = region_base_end.max(next_o.0.end);
                            ours_range.end = next_o.1.end;
                            oi += 1;
                            extended = true;
                        }
                        while let Some(next_t) = theirs_hunks.get(ti) {
                            let overlaps = next_t.0.start < region_base_end
                                || (next_t.0.start == region_base_end && next_t.0.is_empty());
                            if !overlaps {
                                break;
                            }
                            region_base_end = region_base_end.max(next_t.0.end);
                            theirs_range.end = next_t.1.end;
                            ti += 1;
                            extended = true;
                        }
                        if !extended {
                            break;
                        }
                    }

                    for line in &base_lines[base_pos..region_base_start] {
                        out.push_str(line);
                    }
                    let ours_chunk = reconstruct_region_side(
                        &base_lines,
                        &ours_lines,
                        &ours_hunks,
                        region_base_start..region_base_end,
                        &ours_range,
                    );
                    let theirs_chunk = reconstruct_region_side(
                        &base_lines,
                        &theirs_lines,
                        &theirs_hunks,
                        region_base_start..region_base_end,
                        &theirs_range,
                    );
                    if ours_chunk == theirs_chunk {
                        out.push_str(&ours_chunk);
                    } else {
                        push_conflict(&mut out, &ours_chunk, &theirs_chunk);
                    }
                    base_pos = region_base_end;
                }
            }
            (Some(oh), None) => {
                for line in &base_lines[base_pos..oh.0.start] {
                    out.push_str(line);
                }
                for line in &ours_lines[oh.1.clone()] {
                    out.push_str(line);
                }
                base_pos = oh.0.end;
                oi += 1;
            }
            (None, Some(th)) => {
                for line in &base_lines[base_pos..th.0.start] {
                    out.push_str(line);
                }
                for line in &theirs_lines[th.1.clone()] {
                    out.push_str(line);
                }
                base_pos = th.0.end;
                ti += 1;
            }
            (None, None) => break,
        }
    }

    for line in &base_lines[base_pos..] {
        out.push_str(line);
    }
    out
}

fn reconstruct_region_side(
    base_lines: &[&str],
    side_lines: &[&str],
    side_hunks: &[(Range<usize>, Range<usize>)],
    region_base: Range<usize>,
    _approx_side: &Range<usize>,
) -> String {
    let mut out = String::new();
    let mut cur_base = region_base.start;
    for (b_range, s_range) in side_hunks {
        if b_range.end < region_base.start {
            continue;
        }
        if b_range.start > region_base.end {
            break;
        }
        if b_range.start == region_base.end && !b_range.is_empty() {
            break;
        }
        if b_range.start > cur_base {
            for line in &base_lines[cur_base..b_range.start] {
                out.push_str(line);
            }
        }
        for line in &side_lines[s_range.clone()] {
            out.push_str(line);
        }
        cur_base = cur_base.max(b_range.end);
    }
    if cur_base < region_base.end {
        for line in &base_lines[cur_base..region_base.end] {
            out.push_str(line);
        }
    }
    out
}

fn decode_stage_image(
    path: &Path,
    blob: Option<&git::StageBlob>,
    repo: &Repository,
    renderer: SvgRenderer,
) -> Option<Result<(Arc<RenderImage>, Size<u32>), SharedString>> {
    let blob = blob?;
    if let Some(text) = &blob.text {
        return Some(
            decode_preview(
                path,
                text.as_bytes(),
                renderer,
                SPECIAL_THUMBNAIL_MAX,
                SPECIAL_THUMBNAIL_MAX,
            )
            .map(|preview| (preview.image, Size::default()))
            .map_err(|_| t!("conflict.preview_unavailable").into()),
        );
    }
    if repo.ssh.is_some() {
        return Some(Err(t!("conflict.preview_unavailable").into()));
    }
    match crate::repository::git(
        &repo.root,
        &["--no-replace-objects", "cat-file", "blob", &blob.oid],
    ) {
        Ok(bytes) => Some(
            decode_preview(
                path,
                &bytes,
                renderer,
                SPECIAL_THUMBNAIL_MAX,
                SPECIAL_THUMBNAIL_MAX,
            )
            .map(|preview| (preview.image, Size::default()))
            .map_err(|_| t!("conflict.preview_unavailable").into()),
        ),
        Err(_) => Some(Err(t!("conflict.preview_unavailable").into())),
    }
}

impl Workspace {
    pub(super) fn is_file_conflicted(&self, path: &Path) -> bool {
        session_entry(
            self.conflict_session.as_ref(),
            self.repository.as_deref(),
            path,
        )
        .is_some()
            || self
                .files
                .get(path)
                .is_some_and(|file| file.conflict.active)
    }

    pub(super) fn is_special_conflict(&self, path: &Path) -> bool {
        if let Some(entry) = session_entry(
            self.conflict_session.as_ref(),
            self.repository.as_deref(),
            path,
        ) {
            if is_special_conflict_entry(entry) {
                return true;
            }
        }
        self.conflict_data
            .get(path)
            .is_some_and(is_special_conflict_data)
    }

    pub(super) fn active_special_conflict(&self) -> Option<&Path> {
        let path = self.tabs.active()?;
        self.is_special_conflict(path).then_some(path)
    }

    /// Fetches the current repository conflict session in the background and syncs open buffers.
    pub(super) fn refresh_conflict_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repository.clone() else {
            self.conflict_session = None;
            self.conflict_data.clear();
            self.conflict_ui.conflict_data_loading.clear();
            self.conflict_ui.special_conflict_previews.clear();
            self.conflict_ui.conflict_status_open = false;
            return;
        };
        let backend = repo.git_backend();
        if !backend.supports_conflict_editor() {
            self.conflict_session = None;
            return;
        }
        self.conflict_ui.conflict_session_gen =
            self.conflict_ui.conflict_session_gen.wrapping_add(1);
        let generation = self.conflict_ui.conflict_session_gen;
        let task = cx.background_spawn(async move { backend.conflict_session() });
        self.conflict_ui.conflict_session_task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                if this.conflict_ui.conflict_session_gen != generation
                    || !this
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                match result {
                    Ok(session) => {
                        this.apply_conflict_session(session, window, cx);
                    }
                    Err(error) => {
                        eprintln!("Failed to inspect conflict session: {error:#}");
                    }
                }
            });
        });
    }

    fn apply_conflict_session(
        &mut self,
        session: Option<git::ConflictSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conflict_session = session;
        self.conflict_ui.conflict_status.sync_merge_message(
            self.conflict_session.as_ref(),
            window,
            cx,
        );
        if let Some(session) = &self.conflict_session {
            let unresolved: HashSet<&str> = session
                .unresolved
                .iter()
                .map(|entry| entry.path.as_str())
                .collect();
            self.conflict_data.retain(|path, _| {
                repo_relative_path(self.repository.as_deref(), path)
                    .is_some_and(|rel| unresolved.contains(rel.as_str()))
            });
            self.conflict_ui
                .special_conflict_previews
                .retain(|path, _| self.conflict_data.contains_key(path));

            if let Some(active_path) = self.tabs.active().map(Path::to_owned)
                && session_entry(
                    self.conflict_session.as_ref(),
                    self.repository.as_deref(),
                    &active_path,
                )
                .is_some()
            {
                self.ensure_conflict_file_data(&active_path, window, cx);
            }
            let open_paths: Vec<PathBuf> = self.files.keys().cloned().collect();
            for path in open_paths {
                if session_entry(
                    self.conflict_session.as_ref(),
                    self.repository.as_deref(),
                    &path,
                )
                .is_some()
                {
                    self.ensure_conflict_file_data(&path, window, cx);
                }
                self.sync_conflict_decorations(&path, cx);
            }
        } else {
            self.conflict_ui.conflict_status_open = false;
            self.conflict_data.clear();
            self.conflict_ui.conflict_data_loading.clear();
            self.conflict_ui.special_conflict_previews.clear();
            let open_paths: Vec<PathBuf> = self.files.keys().cloned().collect();
            for path in open_paths {
                self.sync_conflict_decorations(&path, cx);
            }
        }
        cx.notify();
    }

    /// Ensures Stage 1/2/3 `ConflictFileData` is loaded for `path` and updates decorations/previews.
    pub(super) fn ensure_conflict_file_data(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conflict_data.contains_key(path)
            || self.conflict_ui.conflict_data_loading.contains(path)
        {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let Some(rel) = repo_relative_path(Some(&repo), path) else {
            return;
        };
        let backend = repo.git_backend();
        if !backend.supports_conflict_editor() {
            return;
        }
        self.conflict_ui
            .conflict_data_loading
            .insert(path.to_owned());
        let path_owned = path.to_owned();
        let is_image = image_viewer::is_image(path);
        let renderer = cx.svg_renderer();
        let task = cx.background_spawn(async move {
            let data = backend.conflict_file_data(&rel)?;
            let images = if is_image && is_special_conflict_data(&data) {
                Some(SpecialConflictImages {
                    ours: decode_stage_image(
                        &path_owned,
                        data.ours.as_ref(),
                        &repo,
                        renderer.clone(),
                    ),
                    theirs: decode_stage_image(&path_owned, data.theirs.as_ref(), &repo, renderer),
                })
            } else {
                None
            };
            Ok::<_, anyhow::Error>((data, images, repo))
        });
        let path_key = path.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.conflict_ui.conflict_data_loading.remove(&path_key);
                match result {
                    Ok((data, images, repo)) => {
                        if !this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        {
                            return;
                        }
                        this.conflict_data.insert(path_key.clone(), data);
                        if let Some(images) = images {
                            this.conflict_ui
                                .special_conflict_previews
                                .insert(path_key.clone(), images);
                        }
                        this.sync_conflict_decorations(&path_key, cx);
                        if this.tabs.active() == Some(path_key.as_path())
                            && this.view == WorkspaceView::Editor
                        {
                            this.refresh_editor_git_marks(&path_key, window, cx);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        eprintln!(
                            "Could not load conflict data for {}: {error:#}",
                            path_key.display()
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Opens a conflicted file in `WorkspaceView::Editor`, loading stage data and jumping to the first conflict.
    pub(super) fn open_conflict_in_workspace(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conflict_ui.conflict_status_open = false;
        self.switch_view(WorkspaceView::Editor, window, cx);
        let path_owned = path.to_owned();
        self.ensure_conflict_file_data(&path_owned, window, cx);

        if self.is_special_conflict(&path_owned) {
            self.select_file_tab(&path_owned, false, None, true, window, cx);
            cx.notify();
            return;
        }

        if let Some(file) = self.files.get(&path_owned) {
            let line = file.conflict.parse.as_ref().and_then(|p| {
                p.conflicts
                    .first()
                    .map(|c| c.opening_line)
                    .or_else(|| p.malformed_marker_lines.first().copied())
            });
            self.select_file_tab(&path_owned, false, None, true, window, cx);
            if let Some(line) = line {
                self.jump_to_conflict_line(&path_owned, line, window, cx);
            }
        } else {
            self.open_file(path_owned, false, window, cx);
        }
    }

    pub(super) fn sync_all_conflict_decorations(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .files
            .iter()
            .filter(|(_, file)| file.conflict.active)
            .map(|(path, _)| path.clone())
            .collect();
        for path in paths {
            self.sync_conflict_decorations(&path, cx);
        }
    }

    /// Synchronizes conflict parsing, 3-way analyses, `LineBackground`s, `TextDecoration`s,
    /// `GutterDecoration`s, `VirtualLineSection`s, and `LineOverlay`s on `path`'s `OpenFile`.
    pub(super) fn sync_conflict_decorations(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        if file.large_file {
            return;
        }
        let text = file.editor.read(cx).text().to_string();
        let entry = session_entry(
            self.conflict_session.as_ref(),
            self.repository.as_deref(),
            path,
        )
        .cloned();
        let parse = git::parse_conflicts_in_text(&text);
        let has_markers = !parse.conflicts.is_empty() || !parse.malformed_marker_lines.is_empty();
        let active = entry.is_some() || has_markers;

        if !active {
            if let Some(file) = self.files.get_mut(path)
                && file.conflict.active
            {
                file.conflict.clear(&file.editor, cx);
            }
            return;
        }

        let file_data = self.conflict_data.get(path).cloned();
        let path_str = repo_relative_path(self.repository.as_deref(), path)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let analyses = if parse.conflicts.is_empty() {
            Vec::new()
        } else {
            let base_blob = file_data
                .as_ref()
                .and_then(|d| d.base.as_ref())
                .and_then(|b| b.text.as_deref());
            let ours_blob = file_data
                .as_ref()
                .and_then(|d| d.ours.as_ref())
                .and_then(|b| b.text.as_deref());
            let theirs_blob = file_data
                .as_ref()
                .and_then(|d| d.theirs.as_ref())
                .and_then(|b| b.text.as_deref());
            git::analyze_parsed_conflicts(
                &text,
                &parse.conflicts,
                base_blob,
                ours_blob,
                theirs_blob,
                &path_str,
            )
        };

        let palette = ConflictPalette::for_mode(cx.theme().mode);
        let editor_bg =
            code_theme::surface(self.config.current().appearance.code_theme, cx.theme().mode);
        let offsets = line_offsets(&text);

        let session = self.conflict_session.as_ref();
        let short_ours = short_side_label(session, true);
        let short_theirs = short_side_label(session, false);
        let session_ours_label = session.map(|s| s.ours_label.clone());
        let session_theirs_label = session.map(|s| s.theirs_label.clone());
        let sep_side_hint = theirs_side_hint(session.and_then(|s| s.operation.as_ref()));

        let (expanded_base, all_base_expanded) = {
            let file = self.files.get_mut(path).unwrap();
            file.conflict.active = true;
            file.conflict.file_data = file_data.clone();
            file.conflict.base_dirty = file_data
                .as_ref()
                .and_then(|d| d.disk_text.as_deref())
                .is_some_and(|disk| disk != text);
            if file.conflict.initial_conflict_count == 0
                || parse.conflicts.len() > file.conflict.initial_conflict_count
            {
                file.conflict.initial_conflict_count = parse.conflicts.len();
            }
            file.conflict
                .expanded_base
                .retain(|&ix| ix < parse.conflicts.len());
            // Suppress normal editor_git hunk overlays/marks while conflicted.
            file.git.clear_hunk(&file.editor, cx);
            file.git.marks.clear(cx);
            (
                file.conflict.expanded_base.clone(),
                file.conflict.all_base_expanded,
            )
        };

        let mut backgrounds = Vec::new();
        let mut text_decorations = Vec::new();
        let mut gutter_marks = Vec::new();
        let mut virtual_lines = Vec::new();
        let mut line_overlays = Vec::new();

        let dim_style = gpui::HighlightStyle {
            color: Some(palette.marker_dim),
            ..Default::default()
        };
        let ours_inline_style = gpui::HighlightStyle {
            background_color: Some(palette.ours_inline),
            ..Default::default()
        };
        let theirs_inline_style = gpui::HighlightStyle {
            background_color: Some(palette.theirs_inline),
            ..Default::default()
        };

        for conflict in &parse.conflicts {
            let analysis = analyses.iter().find(|a| a.conflict_index == conflict.index);
            let has_base_data = analysis.is_some_and(|a| a.resolved_base_text.is_some());
            let base_expanded = (all_base_expanded || expanded_base.contains(&conflict.index))
                && conflict.base_lines.is_none();

            // LineBackgrounds
            backgrounds.push(LineBackground {
                start_row: conflict.opening_line,
                end_row: conflict.opening_line + 1,
                color: palette.marker_row,
            });
            if !conflict.ours_lines.is_empty() {
                backgrounds.push(LineBackground {
                    start_row: conflict.ours_lines.start,
                    end_row: conflict.ours_lines.end,
                    color: palette.ours_row,
                });
            }
            if let Some(base_marker) = conflict.base_marker_line {
                backgrounds.push(LineBackground {
                    start_row: base_marker,
                    end_row: base_marker + 1,
                    color: palette.marker_row,
                });
            }
            if let Some(base_lines) = &conflict.base_lines
                && !base_lines.is_empty()
            {
                backgrounds.push(LineBackground {
                    start_row: base_lines.start,
                    end_row: base_lines.end,
                    color: palette.base_row,
                });
            }
            backgrounds.push(LineBackground {
                start_row: conflict.separator_line,
                end_row: conflict.separator_line + 1,
                color: palette.marker_row,
            });
            if !conflict.theirs_lines.is_empty() {
                backgrounds.push(LineBackground {
                    start_row: conflict.theirs_lines.start,
                    end_row: conflict.theirs_lines.end,
                    color: palette.theirs_row,
                });
            }
            backgrounds.push(LineBackground {
                start_row: conflict.closing_line,
                end_row: conflict.closing_line + 1,
                color: palette.marker_row,
            });

            // Marker dim TextDecorations
            for marker_line in [
                Some(conflict.opening_line),
                conflict.base_marker_line,
                Some(conflict.separator_line),
                Some(conflict.closing_line),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(range) = line_content_range(&text, &offsets, marker_line)
                    && !range.is_empty()
                {
                    text_decorations.push(TextDecoration::new(range, dim_style));
                }
            }

            // Inline token diff TextDecorations
            if let Some(analysis) = analysis {
                for (doc_line, rel_range) in &analysis.ours_inline_diffs {
                    if let Some(line_range) = line_content_range(&text, &offsets, *doc_line) {
                        let start = (line_range.start + rel_range.start).min(line_range.end);
                        let end = (line_range.start + rel_range.end).min(line_range.end);
                        if start < end {
                            text_decorations
                                .push(TextDecoration::new(start..end, ours_inline_style));
                        }
                    }
                }
                for (doc_line, rel_range) in &analysis.theirs_inline_diffs {
                    if let Some(line_range) = line_content_range(&text, &offsets, *doc_line) {
                        let start = (line_range.start + rel_range.start).min(line_range.end);
                        let end = (line_range.start + rel_range.end).min(line_range.end);
                        if start < end {
                            text_decorations
                                .push(TextDecoration::new(start..end, theirs_inline_style));
                        }
                    }
                }
            }

            // Gutter & Overview Ruler decoration
            let start_offset = *offsets.get(conflict.opening_line).unwrap_or(&0);
            let end_offset = line_content_range(&text, &offsets, conflict.closing_line)
                .map_or(text.len(), |r| r.end);
            gutter_marks.push(
                GutterDecoration::new(start_offset..end_offset.max(start_offset))
                    .with_action(CONFLICT_ACTION_START + conflict.index)
                    .with_color(palette.gutter_conflict)
                    .with_tooltip(format!(
                        "{} #{}",
                        t!("conflict.op_unmerged"),
                        conflict.index + 1
                    )),
            );

            // VirtualLineSection for expanded Base
            if base_expanded
                && let Some(base_text) = analysis.and_then(|a| a.resolved_base_text.as_deref())
            {
                let lines = if base_text.is_empty() {
                    vec![SharedString::from(t!("conflict.base_empty").into_owned())]
                } else {
                    let mut v = vec![SharedString::from(t!("conflict.base_header").into_owned())];
                    v.extend(
                        base_text
                            .lines()
                            .map(|line| SharedString::from(format!("  {line}"))),
                    );
                    v
                };
                virtual_lines.push(VirtualLineSection {
                    line: conflict.separator_line,
                    lines,
                    background: palette.base_row,
                });
            }

            // LineOverlay on opening_line (`<<<<<<<`), sticky: true
            let ours_pill_label: SharedString = session_ours_label
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if conflict.ours_label.is_empty() {
                        short_ours.clone()
                    } else {
                        conflict.ours_label.clone()
                    }
                })
                .into();
            let theirs_pill_label: SharedString = session_theirs_label
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if conflict.theirs_label.is_empty() {
                        short_theirs.clone()
                    } else {
                        conflict.theirs_label.clone()
                    }
                })
                .into();
            let auto_reason = analysis
                .and_then(|a| a.auto_resolve.as_ref())
                .map(|auto| auto.reason);
            let can_toggle_base = has_base_data && conflict.base_lines.is_none();

            let weak = cx.weak_entity();
            let path_for_overlay = path.to_owned();
            let c_idx = conflict.index;
            let short_ours_btn = short_ours.clone();
            let short_theirs_btn = short_theirs.clone();
            let ours_badge_bg = editor_bg.blend(palette.ours_badge);
            let header_strip_bg = editor_bg.blend(palette.marker_row);

            line_overlays.push(LineOverlay {
                anchor_row: conflict.opening_line,
                block_end_row: conflict.closing_line + 1,
                sticky: true,
                render: Rc::new(move |_, line_height, _, cx| {
                    let colors = Palette::for_mode(cx.theme().mode);
                    let btn_h = (line_height - px(2.)).max(px(16.));
                    let weak_ours = weak.clone();
                    let weak_theirs = weak.clone();
                    let weak_both = weak.clone();
                    let weak_auto = weak.clone();
                    let weak_base = weak.clone();
                    let path_ours = path_for_overlay.clone();
                    let path_theirs = path_for_overlay.clone();
                    let path_both = path_for_overlay.clone();
                    let path_auto = path_for_overlay.clone();
                    let path_base = path_for_overlay.clone();

                    Some(
                        h_flex()
                            .id(("conflict-overlay-header", c_idx))
                            .w_full()
                            .h(line_height)
                            .pl_2()
                            .pr_4()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .bg(header_strip_bg)
                            .font_family(cx.theme().font_family.clone())
                            .child(
                                h_flex()
                                    .block_mouse_except_scroll()
                                    .h(btn_h)
                                    .px_2()
                                    .rounded(px(4.))
                                    .bg(ours_badge_bg)
                                    .border_1()
                                    .border_color(colors.border.opacity(0.6))
                                    .text_size(px(11.))
                                    .font_medium()
                                    .text_color(colors.ink)
                                    .max_w(px(260.))
                                    .truncate()
                                    .child(ours_pill_label.clone()),
                            )
                            .child(
                                h_flex()
                                    .block_mouse_except_scroll()
                                    .items_center()
                                    .gap_1()
                                    .flex_shrink_0()
                                    .child(
                                        action_button(("conflict-accept-ours", c_idx))
                                            .xsmall()
                                            .h(btn_h)
                                            .secondary()
                                            .bg(colors.elevated)
                                            .border_1()
                                            .border_color(colors.border)
                                            .label_size(px(11.))
                                            .label(t!(
                                                "conflict.accept_ours",
                                                label = &short_ours_btn
                                            ))
                                            .on_click(move |_, window, cx| {
                                                _ = weak_ours.update(cx, |this, cx| {
                                                    this.resolve_conflict_block(
                                                        &path_ours,
                                                        c_idx,
                                                        ConflictChoice::Ours,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .child(
                                        action_button(("conflict-accept-theirs", c_idx))
                                            .xsmall()
                                            .h(btn_h)
                                            .secondary()
                                            .bg(colors.elevated)
                                            .border_1()
                                            .border_color(colors.border)
                                            .label_size(px(11.))
                                            .label(t!(
                                                "conflict.accept_theirs",
                                                label = &short_theirs_btn
                                            ))
                                            .on_click(move |_, window, cx| {
                                                _ = weak_theirs.update(cx, |this, cx| {
                                                    this.resolve_conflict_block(
                                                        &path_theirs,
                                                        c_idx,
                                                        ConflictChoice::Theirs,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .child(
                                        action_button(("conflict-accept-both", c_idx))
                                            .xsmall()
                                            .h(btn_h)
                                            .secondary()
                                            .bg(colors.elevated)
                                            .border_1()
                                            .border_color(colors.border)
                                            .label_size(px(11.))
                                            .label(t!("conflict.accept_both"))
                                            .tooltip(t!(
                                                "conflict.accept_both_hint",
                                                theirs = &short_theirs_btn
                                            ))
                                            .on_click(move |_, window, cx| {
                                                let choice = if window.modifiers().shift {
                                                    ConflictChoice::BothTheirsFirst
                                                } else {
                                                    ConflictChoice::BothOursFirst
                                                };
                                                _ = weak_both.update(cx, |this, cx| {
                                                    this.resolve_conflict_block(
                                                        &path_both, c_idx, choice, window, cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .when_some(auto_reason, |row, reason| {
                                        let reason_text = auto_resolve_reason_label(reason);
                                        row.child(
                                            action_button(("conflict-magic-wand-block", c_idx))
                                                .xsmall()
                                                .size(btn_h)
                                                .p_0()
                                                .secondary()
                                                .bg(colors.elevated)
                                                .border_1()
                                                .border_color(colors.border)
                                                .icon(IconName::WandSparkles)
                                                .icon_size(px(12.))
                                                .tooltip(t!(
                                                    "conflict.magic_wand_block",
                                                    reason = reason_text
                                                ))
                                                .on_click(move |_, window, cx| {
                                                    _ = weak_auto.update(cx, |this, cx| {
                                                        this.resolve_conflict_block(
                                                            &path_auto,
                                                            c_idx,
                                                            ConflictChoice::Auto,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                    })
                                    .when(can_toggle_base, |row| {
                                        row.child(
                                            action_button(("conflict-toggle-base-block", c_idx))
                                                .xsmall()
                                                .h(btn_h)
                                                .secondary()
                                                .bg(colors.elevated)
                                                .border_1()
                                                .border_color(colors.border)
                                                .toggled(base_expanded)
                                                .label_size(px(11.))
                                                .label(t!("conflict.base_toggle"))
                                                .tooltip(t!("conflict.base_toggle_hint"))
                                                .on_click(move |_, _, cx| {
                                                    _ = weak_base.update(cx, |this, cx| {
                                                        this.toggle_conflict_block_base(
                                                            &path_base, c_idx, cx,
                                                        );
                                                    });
                                                }),
                                        )
                                    }),
                            )
                            .into_any_element(),
                    )
                }),
            });

            // LineOverlay on separator_line (`=======`), sticky: false
            let theirs_badge_bg = editor_bg.blend(palette.theirs_badge);
            let sep_strip_bg = editor_bg.blend(palette.marker_row);
            let sep_hint = sep_side_hint.clone();
            line_overlays.push(LineOverlay {
                anchor_row: conflict.separator_line,
                block_end_row: conflict.closing_line + 1,
                sticky: false,
                render: Rc::new(move |_, line_height, _, cx| {
                    let colors = Palette::for_mode(cx.theme().mode);
                    let pill_h = (line_height - px(2.)).max(px(16.));
                    Some(
                        h_flex()
                            .id(("conflict-overlay-separator", c_idx))
                            .w_full()
                            .h(line_height)
                            .pl_2()
                            .pr_4()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .bg(sep_strip_bg)
                            .font_family(cx.theme().font_family.clone())
                            .child(
                                h_flex()
                                    .block_mouse_except_scroll()
                                    .h(pill_h)
                                    .px_2()
                                    .rounded(px(4.))
                                    .bg(theirs_badge_bg)
                                    .border_1()
                                    .border_color(colors.border.opacity(0.6))
                                    .text_size(px(11.))
                                    .font_medium()
                                    .text_color(colors.ink)
                                    .max_w(px(320.))
                                    .truncate()
                                    .child(theirs_pill_label.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .text_color(colors.muted)
                                    .child(sep_hint.clone()),
                            )
                            .into_any_element(),
                    )
                }),
            });
        }

        // Malformed markers
        for &line in &parse.malformed_marker_lines {
            backgrounds.push(LineBackground {
                start_row: line,
                end_row: line + 1,
                color: palette.marker_row,
            });
            if let Some(range) = line_content_range(&text, &offsets, line) {
                if !range.is_empty() {
                    text_decorations.push(TextDecoration::new(range.clone(), dim_style));
                }
                gutter_marks.push(
                    GutterDecoration::new(range)
                        .with_color(cx.theme().danger)
                        .with_tooltip(t!("conflict.malformed_markers")),
                );
            }
        }

        // Ensure text decorations are sorted and non-overlapping as required by TextDecorationCollection.
        text_decorations.sort_by_key(|d| (d.range.start, d.range.end));
        let mut deduped_text = Vec::with_capacity(text_decorations.len());
        let mut last_end = 0usize;
        for mut dec in text_decorations {
            if dec.range.start < last_end {
                dec.range.start = last_end;
            }
            if dec.range.start < dec.range.end {
                last_end = dec.range.end;
                deduped_text.push(dec);
            }
        }

        let file = self.files.get_mut(path).unwrap();
        file.conflict.parse = Some(parse);
        file.conflict.analyses = analyses;
        file.conflict.text_decorations.set(deduped_text, cx);
        file.conflict.gutter_marks.set(gutter_marks, cx);
        file.editor.update(cx, |editor, cx| {
            editor.set_line_backgrounds(backgrounds, cx);
            editor.set_virtual_lines(virtual_lines, cx);
            editor.set_line_overlays(line_overlays, cx);
        });
    }

    pub(super) fn handle_conflict_gutter_click(
        &mut self,
        path: &Path,
        action: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if action < CONFLICT_ACTION_START {
            return false;
        }
        let conflict_index = action - CONFLICT_ACTION_START;
        let Some(file) = self.files.get_mut(path) else {
            return false;
        };
        if !file.conflict.active {
            return false;
        }
        let Some(conflict) = file
            .conflict
            .parse
            .as_ref()
            .and_then(|p| p.conflicts.get(conflict_index))
        else {
            return false;
        };
        let has_base = file
            .conflict
            .analyses
            .iter()
            .find(|a| a.conflict_index == conflict_index)
            .is_some_and(|a| a.resolved_base_text.is_some())
            && conflict.base_lines.is_none();
        if has_base {
            if !file.conflict.expanded_base.remove(&conflict_index) {
                file.conflict.expanded_base.insert(conflict_index);
            }
            self.sync_conflict_decorations(path, cx);
            cx.notify();
        }
        true
    }

    pub(super) fn resolve_conflict_block(
        &mut self,
        path: &Path,
        conflict_index: usize,
        choice: ConflictChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let text = file.editor.read(cx).text().to_string();
        let Some(conflict) = file
            .conflict
            .parse
            .as_ref()
            .and_then(|p| p.conflicts.get(conflict_index))
            .cloned()
        else {
            return;
        };
        let analysis = file
            .conflict
            .analyses
            .iter()
            .find(|a| a.conflict_index == conflict_index)
            .cloned();
        let Some(edit) = git::resolve_conflict_edit(&text, &conflict, analysis.as_ref(), choice)
        else {
            return;
        };
        let will_remove = match choice {
            ConflictChoice::Auto => analysis
                .as_ref()
                .and_then(|a| a.auto_resolve.as_ref())
                .is_some_and(|a| a.fully_resolved),
            _ => true,
        };
        if will_remove {
            let mut next_expanded = HashSet::new();
            for &ix in &file.conflict.expanded_base {
                if ix < conflict_index {
                    next_expanded.insert(ix);
                } else if ix > conflict_index {
                    next_expanded.insert(ix - 1);
                }
            }
            file.conflict.expanded_base = next_expanded;
        }
        let editor = file.editor.clone();
        apply_conflict_edits_preserving_caret(&editor, &[edit], window, cx);
        cx.notify();
    }

    pub(super) fn auto_resolve_all_conflicts(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let Some(parse) = &file.conflict.parse else {
            return;
        };
        let text = file.editor.read(cx).text().to_string();
        let (edits, summary) = git::resolve_all_conflicts_edits(
            &text,
            &parse.conflicts,
            &file.conflict.analyses,
            ConflictChoice::Auto,
        );
        if edits.is_empty() {
            toast::info(window, cx, t!("conflict.magic_wand_none"));
            return;
        }
        let removed: Vec<usize> = parse
            .conflicts
            .iter()
            .filter_map(|c| {
                let resolved = file
                    .conflict
                    .analyses
                    .iter()
                    .find(|a| a.conflict_index == c.index)
                    .and_then(|a| a.auto_resolve.as_ref())
                    .is_some_and(|a| a.fully_resolved);
                resolved.then_some(c.index)
            })
            .collect();
        if !removed.is_empty() {
            let mut next_expanded = HashSet::new();
            for &ix in &file.conflict.expanded_base {
                if !removed.contains(&ix) {
                    let shift = removed.iter().filter(|&&r| r < ix).count();
                    next_expanded.insert(ix - shift);
                }
            }
            file.conflict.expanded_base = next_expanded;
        }
        let editor = file.editor.clone();
        apply_conflict_edits_preserving_caret(&editor, &edits, window, cx);
        let message = match (summary.resolved_count, summary.narrowed_count) {
            (r, n) if r > 0 && n > 0 => t!(
                "conflict.magic_wand_summary_both",
                resolved = r,
                narrowed = n
            ),
            (r, 0) if r > 0 => t!("conflict.magic_wand_summary_resolved", resolved = r),
            (0, n) if n > 0 => t!("conflict.magic_wand_summary_narrowed", narrowed = n),
            _ => t!("conflict.magic_wand_none"),
        };
        toast::info(window, cx, message);
        cx.notify();
    }

    pub(super) fn resolve_all_conflicts_with_choice(
        &mut self,
        path: &Path,
        choice: ConflictChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let Some(parse) = &file.conflict.parse else {
            return;
        };
        let text = file.editor.read(cx).text().to_string();
        let (edits, _) = git::resolve_all_conflicts_edits(
            &text,
            &parse.conflicts,
            &file.conflict.analyses,
            choice,
        );
        if edits.is_empty() {
            return;
        }
        file.conflict.expanded_base.clear();
        let editor = file.editor.clone();
        apply_conflict_edits_preserving_caret(&editor, &edits, window, cx);
        cx.notify();
    }

    pub(super) fn reset_to_git_conflict_state(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(data) = self.conflict_data.get(path).cloned().or_else(|| {
            self.files
                .get(path)
                .and_then(|f| f.conflict.file_data.clone())
        }) else {
            return;
        };
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let ours_label = self
            .conflict_session
            .as_ref()
            .map_or("HEAD", |s| s.ours_label.as_str());
        let theirs_label = self
            .conflict_session
            .as_ref()
            .map_or("Incoming", |s| s.theirs_label.as_str());
        let reconstructed = build_three_way_conflict_text(
            data.base.as_ref().and_then(|b| b.text.as_deref()),
            data.ours.as_ref().and_then(|b| b.text.as_deref()),
            data.theirs.as_ref().and_then(|b| b.text.as_deref()),
            ours_label,
            theirs_label,
        );
        let len = file.editor.read(cx).text().len();
        file.conflict.initial_conflict_count = 0;
        file.conflict.expanded_base.clear();
        file.editor.update(cx, |editor, cx| {
            editor.edit_ranges(&[(0..len, reconstructed)], window, cx);
        });
        cx.notify();
    }

    pub(super) fn toggle_conflict_block_base(
        &mut self,
        path: &Path,
        conflict_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        if file.conflict.all_base_expanded {
            // Switch from global all-expanded to explicit per-block set without this block.
            let count = file.conflict.conflict_count();
            file.conflict.all_base_expanded = false;
            file.conflict.expanded_base = (0..count).filter(|&i| i != conflict_index).collect();
        } else if !file.conflict.expanded_base.remove(&conflict_index) {
            file.conflict.expanded_base.insert(conflict_index);
        }
        self.sync_conflict_decorations(path, cx);
        cx.notify();
    }

    pub(super) fn toggle_all_conflict_base(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let any_expanded =
            file.conflict.all_base_expanded || !file.conflict.expanded_base.is_empty();
        if any_expanded {
            file.conflict.all_base_expanded = false;
            file.conflict.expanded_base.clear();
        } else {
            file.conflict.all_base_expanded = true;
            file.conflict.expanded_base.clear();
        }
        self.sync_conflict_decorations(path, cx);
        cx.notify();
    }

    pub(super) fn step_conflict(
        &mut self,
        path: &Path,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let Some(parse) = &file.conflict.parse else {
            return;
        };
        let mut lines: Vec<usize> = parse
            .conflicts
            .iter()
            .map(|c| c.opening_line)
            .chain(parse.malformed_marker_lines.iter().copied())
            .collect();
        if lines.is_empty() {
            return;
        }
        lines.sort_unstable();
        lines.dedup();
        let current_row = {
            let editor = file.editor.read(cx);
            editor.text().offset_to_point(editor.cursor()).row
        };
        let target_line = if forward {
            lines
                .iter()
                .copied()
                .find(|&line| line > current_row)
                .unwrap_or(lines[0])
        } else {
            lines
                .iter()
                .copied()
                .rev()
                .find(|&line| line < current_row)
                .unwrap_or(*lines.last().unwrap())
        };
        self.jump_to_conflict_line(path, target_line, window, cx);
    }

    pub(super) fn jump_to_conflict_line(
        &mut self,
        path: &Path,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        file.restore_position = None;
        file.editor.update(cx, |editor, cx| {
            let text = editor.text();
            let clamped = line.min(text.lines_len().saturating_sub(1));
            let offset = text.line_start_offset(clamped);
            reveal_editor_range(
                editor,
                offset..offset,
                Some(clamped),
                true,
                Some(window),
                cx,
            );
        });
        cx.notify();
    }

    pub(super) fn next_conflict_action(
        &mut self,
        _: &NextConflict,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.step_conflict(&path, true, window, cx);
        }
    }

    pub(super) fn previous_conflict_action(
        &mut self,
        _: &PreviousConflict,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.step_conflict(&path, false, window, cx);
        }
    }

    pub(super) fn mark_active_conflict_resolved_action(
        &mut self,
        _: &MarkConflictResolved,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned)
            && session_entry(
                self.conflict_session.as_ref(),
                self.repository.as_deref(),
                &path,
            )
            .is_some()
        {
            self.mark_conflict_resolved(&path, None, window, cx);
        }
    }

    /// Saves the resolved buffer (if dirty) and stages it as resolved in Git, then advances to the next conflicted file.
    pub(super) fn mark_conflict_resolved(
        &mut self,
        path: &Path,
        on_next: Option<
            Box<dyn FnOnce(&mut Self, Option<String>, &mut Window, &mut Context<Self>)>,
        >,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conflict_busy || self.saving.contains(path) || self.git_edit.contains(path) {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let Some(git_path) = repo_relative_path(Some(&repo), path) else {
            return;
        };
        let Some(file) = self.files.get(path) else {
            return;
        };
        let text_str = file.editor.read(cx).text().to_string();
        let parse = git::parse_conflicts_in_text(&text_str);
        if let Some(line) = parse
            .conflicts
            .first()
            .map(|c| c.opening_line)
            .or_else(|| parse.malformed_marker_lines.first().copied())
        {
            self.jump_to_conflict_line(path, line, window, cx);
            toast::warning(window, cx, t!("conflict.resolve_markers_before_staging"));
            return;
        }

        let dirty = file.has_unsaved_changes();
        let missing = file.missing;
        let mut document = file.document.clone();
        let committed = file.committed.clone();
        let committed_invalid_utf8 = file.committed_invalid_utf8.clone();
        let path_owned = path.to_owned();
        let editor_id = file.editor.entity_id();
        let backend = repo.git_backend();

        self.conflict_busy = true;
        self.saving.insert(path_owned.clone());
        cx.notify();

        let task = cx.background_spawn(async move {
            if missing {
                document.recreate_rope_target(
                    Some(&repo),
                    &path_owned,
                    &committed,
                    &committed_invalid_utf8,
                )?;
            } else if dirty {
                document.save_rope_target(
                    Some(&repo),
                    &path_owned,
                    &committed,
                    &committed_invalid_utf8,
                )?;
            }
            let version = backend.file_version(&git_path)?;
            backend.resolve_conflict_file(
                &git_path,
                &version,
                git::ConflictFileResolution::WriteAndStage,
            )?;
            let session = backend.conflict_session()?;
            Ok::<_, anyhow::Error>((document, committed, session))
        });

        let path_for_cb = path.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&path_for_cb);
                this.conflict_busy = false;
                match result {
                    Ok((document, saved_text, session)) => {
                        if let Some(file) = this
                            .files
                            .get_mut(&path_for_cb)
                            .filter(|f| f.editor.entity_id() == editor_id)
                        {
                            file.document = document;
                            file.saved = saved_text.clone();
                            file.dirty = false;
                            file.missing = false;
                            file.unconfirmed_save = None;
                            file.external = None;
                            file.pending_draft = true;
                            file.revision += 1;
                            if let Some(server) = &file.language_server {
                                server.document.saved(saved_text);
                            }
                        }
                        this.queue_drafts(window, cx);
                        this.conflict_data.remove(&path_for_cb);
                        this.conflict_ui
                            .special_conflict_previews
                            .remove(&path_for_cb);
                        this.apply_conflict_session(session, window, cx);
                        this.rescan_workspace(window, cx);
                        this.watch_editor_git(window, cx);
                        if let Some(panel) = &this.git {
                            panel.update(cx, |panel, cx| panel.refresh_after_edit(window, cx));
                        }
                        let next_file = this
                            .conflict_session
                            .as_ref()
                            .and_then(|s| s.unresolved.first().map(|e| e.path.clone()));
                        if let Some(on_next) = on_next {
                            on_next(this, next_file, window, cx);
                        } else if let Some(next) = next_file {
                            this.open_conflict_in_workspace(Path::new(&next), window, cx);
                        } else if this.conflict_session.is_some() {
                            toast::info(window, cx, t!("conflict.all_files_resolved_hint"));
                        }
                    }
                    Err(error) => {
                        this.show_error(error, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Resolves a non-text / delete-modify / submodule / binary conflict and stages it in Git.
    pub(super) fn resolve_special_conflict(
        &mut self,
        path: &Path,
        resolution: git::ConflictFileResolution,
        on_next: Option<
            Box<dyn FnOnce(&mut Self, Option<String>, &mut Window, &mut Context<Self>)>,
        >,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conflict_busy {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let Some(git_path) = repo_relative_path(Some(&repo), path) else {
            return;
        };
        let expected = self.conflict_data.get(path).map(|d| d.version.clone());
        let backend = repo.git_backend();
        let path_owned = path.to_owned();

        self.conflict_busy = true;
        cx.notify();

        let task = cx.background_spawn(async move {
            let expected = match expected {
                Some(version) => version,
                None => backend.file_version(&git_path)?,
            };
            backend.resolve_conflict_file(&git_path, &expected, resolution)?;
            let session = backend.conflict_session()?;
            Ok::<_, anyhow::Error>(session)
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.conflict_busy = false;
                match result {
                    Ok(session) => {
                        this.conflict_data.remove(&path_owned);
                        this.conflict_ui
                            .special_conflict_previews
                            .remove(&path_owned);
                        let exists_on_disk = repo.exists(&path_owned);
                        let was_active_tab = this.tabs.active() == Some(path_owned.as_path());
                        if (!exists_on_disk
                            || resolution == git::ConflictFileResolution::DeleteAndStage)
                            && this.tabs.index(&path_owned).is_some()
                        {
                            this.files.remove(&path_owned);
                            this.file_information.remove(&path_owned);
                            this.remove_image_tab(&path_owned, window);
                            this.tabs.close(&path_owned);
                            if was_active_tab {
                                this.restore_active_file(window, cx);
                            }
                        } else {
                            this.sync_document_paths(vec![path_owned.clone()], window, cx);
                        }
                        this.apply_conflict_session(session, window, cx);
                        this.rescan_workspace(window, cx);
                        if let Some(panel) = &this.git {
                            panel.update(cx, |panel, cx| panel.refresh_after_edit(window, cx));
                        }
                        let next_file = this
                            .conflict_session
                            .as_ref()
                            .and_then(|s| s.unresolved.first().map(|e| e.path.clone()));
                        if let Some(on_next) = on_next {
                            on_next(this, next_file, window, cx);
                        } else if let Some(next) = next_file {
                            this.open_conflict_in_workspace(Path::new(&next), window, cx);
                        } else {
                            if exists_on_disk
                                && this.tabs.active() == Some(path_owned.as_path())
                                && !this.files.contains_key(&path_owned)
                                && this.active_image_tab().is_none()
                                && this.active_large_file().is_none()
                                && !this.file_information.contains_key(&path_owned)
                            {
                                this.open_file(path_owned.clone(), false, window, cx);
                            }
                            if this.conflict_session.is_some() {
                                toast::info(window, cx, t!("conflict.all_files_resolved_hint"));
                            }
                        }
                    }
                    Err(error) => {
                        this.show_error(error, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs `Continue`, `Skip`, or `Abort` on the active conflict operation in the background.
    pub(super) fn run_conflict_operation(
        &mut self,
        action: git::ConflictOperationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conflict_busy {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let backend = repo.git_backend();
        let is_continue = matches!(action, git::ConflictOperationAction::Continue { .. });
        let operation = self
            .conflict_session
            .as_ref()
            .and_then(|session| session.operation.clone());
        let ours_label = self
            .conflict_session
            .as_ref()
            .map(|session| session.ours_label.clone());
        self.conflict_busy = true;
        self.conflict_ui.conflict_status_open = false;
        cx.notify();

        let task = cx.background_spawn(async move {
            backend.run_conflict_operation(action)?;
            backend.conflict_session()
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.conflict_busy = false;
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                match result {
                    Ok(session) => {
                        this.conflict_data.clear();
                        this.conflict_ui.special_conflict_previews.clear();
                        let open_paths: Vec<PathBuf> = this.files.keys().cloned().collect();
                        this.sync_document_paths(open_paths, window, cx);
                        this.apply_conflict_session(session, window, cx);
                        this.rescan_workspace(window, cx);
                        if let Some(panel) = &this.git {
                            panel.update(cx, |panel, cx| panel.refresh_after_edit(window, cx));
                        }
                    }
                    Err(error) => {
                        if is_continue {
                            toast::post(
                                super::git_panel::messages::conflict_operation_failure(
                                    operation.as_ref(),
                                    ours_label.as_deref(),
                                    &error,
                                ),
                                window,
                                cx,
                            );
                        } else {
                            this.show_error(error, window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Shared ~34px conflict action toolbar rendered above the editor in both `Workspace` and `GitPanel`.
pub(super) fn render_conflict_toolbar(
    workspace: &Workspace,
    path: &Path,
    host: ConflictToolbarHost,
    callbacks: ConflictToolbarCallbacks,
    colors: Palette,
    cx: &Context<Workspace>,
) -> AnyElement {
    let file = workspace.files.get(path);
    let session = workspace.conflict_session.as_ref();
    let entry = session_entry(session, workspace.repository.as_deref(), path);
    let in_session = entry.is_some();

    let remaining_conflicts = file.map_or(0, |f| f.conflict.conflict_count());
    let unresolved_markers = file.map_or(0, |f| f.conflict.unresolved_marker_count());
    let total_conflicts = file
        .map(|f| f.conflict.initial_conflict_count.max(remaining_conflicts))
        .unwrap_or(0);
    let auto_count = file.map_or(0, |f| f.conflict.auto_resolvable_count());
    let any_base_expanded =
        file.is_some_and(|f| f.conflict.all_base_expanded || !f.conflict.expanded_base.is_empty());
    let has_any_base = file.is_some_and(|f| {
        f.conflict
            .analyses
            .iter()
            .any(|a| a.resolved_base_text.is_some())
            && f.conflict
                .parse
                .as_ref()
                .is_some_and(|p| p.conflicts.iter().any(|c| c.base_lines.is_none()))
    });
    let has_stage_blobs = workspace
        .conflict_data
        .get(path)
        .or_else(|| file.and_then(|f| f.conflict.file_data.as_ref()))
        .is_some_and(|d| d.ours.is_some() || d.theirs.is_some());

    let short_ours = short_side_label(session, true);
    let short_theirs = short_side_label(session, false);
    let has_next_unresolved = session.is_some_and(|s| {
        let rel = repo_relative_path(workspace.repository.as_deref(), path);
        s.unresolved
            .iter()
            .any(|e| rel.as_deref() != Some(e.path.as_str()))
    });

    let left = match host {
        ConflictToolbarHost::Workspace => {
            let op_label = operation_short_title(session.and_then(|s| s.operation.as_ref()));
            h_flex()
                .min_w_0()
                .overflow_hidden()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_shrink_1()
                        .overflow_hidden()
                        .gap_1()
                        .px_2()
                        .h(px(22.))
                        .rounded(px(5.))
                        .bg(colors.hover)
                        .text_size(px(11.5))
                        .font_medium()
                        .text_color(colors.ink)
                        .child(div().flex_shrink_0().child(icon(
                            IconName::GitMergeConflict,
                            colors.warning,
                            12.,
                        )))
                        .child(div().min_w_0().truncate().max_w(px(200.)).child(op_label)),
                )
        }
        ConflictToolbarHost::GitPanel => {
            let rel = repo_relative_path(workspace.repository.as_deref(), path)
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let code = entry.map_or("U", |e| e.kind.code());
            let on_back = callbacks.on_back.clone();
            h_flex()
                .min_w_0()
                .flex_shrink_1()
                .overflow_hidden()
                .gap_1p5()
                .items_center()
                .when_some(on_back, |row, on_back| {
                    row.child(
                        compact_icon_button(
                            "conflict-toolbar-back",
                            IconName::ArrowLeft,
                            t!("conflict.back_to_changes"),
                        )
                        .debug_selector(|| "conflict-toolbar-back".into())
                        .on_click(move |_, window, cx| on_back(window, cx)),
                    )
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .bg(colors.warning.opacity(0.16))
                        .text_size(px(11.))
                        .font_semibold()
                        .text_color(colors.warning)
                        .child(code),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(12.))
                        .font_medium()
                        .text_color(colors.ink)
                        .child(rel),
                )
        }
    };

    let count_badge = if unresolved_markers == 0 {
        h_flex()
            .flex_shrink_0()
            .whitespace_nowrap()
            .gap_1()
            .items_center()
            .text_size(px(11.5))
            .text_color(cx.theme().success)
            .child(icon(IconName::CircleCheck, cx.theme().success, 12.))
            .child(t!("conflict.all_resolved"))
            .into_any_element()
    } else {
        div()
            .flex_shrink_0()
            .whitespace_nowrap()
            .text_size(px(11.5))
            .text_color(colors.muted)
            .child(t!(
                "conflict.unresolved_count",
                remaining = unresolved_markers,
                total = total_conflicts.max(unresolved_markers)
            ))
            .into_any_element()
    };

    let path_prev = path.to_owned();
    let path_next = path.to_owned();
    let path_auto = path.to_owned();
    let path_base = path.to_owned();
    let path_menu = path.to_owned();
    let path_resolve = path.to_owned();
    let weak = cx.weak_entity();
    let on_next_cb = callbacks.on_next_file.clone();

    h_flex()
        .id("conflict-toolbar")
        .debug_selector(|| "conflict-toolbar".into())
        .h(FILE_TOOLBAR_HEIGHT)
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
                .flex_1()
                .overflow_hidden()
                .gap_2()
                .items_center()
                .child(left)
                .child(count_badge)
                .child(
                    h_flex()
                        .gap_0p5()
                        .flex_shrink_0()
                        .child(
                            compact_icon_button(
                                "conflict-prev",
                                IconName::ArrowUp,
                                t!("conflict.previous"),
                            )
                            .debug_selector(|| "conflict-prev".into())
                            .disabled(unresolved_markers == 0)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.step_conflict(&path_prev, false, window, cx);
                                },
                            )),
                        )
                        .child(
                            compact_icon_button(
                                "conflict-next",
                                IconName::ArrowDown,
                                t!("conflict.next"),
                            )
                            .debug_selector(|| "conflict-next".into())
                            .disabled(unresolved_markers == 0)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.step_conflict(&path_next, true, window, cx);
                                },
                            )),
                        ),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .child(
                    compact_icon_button(
                        "conflict-magic-wand-all",
                        IconName::WandSparkles,
                        if auto_count > 0 {
                            t!("conflict.magic_wand")
                        } else {
                            t!("conflict.magic_wand_none")
                        },
                    )
                    .debug_selector(|| "conflict-magic-wand-all".into())
                    .disabled(auto_count == 0 || workspace.conflict_busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.auto_resolve_all_conflicts(&path_auto, window, cx);
                    })),
                )
                .child(
                    action_button("conflict-toggle-base-all")
                        .debug_selector(|| "conflict-toggle-base-all".into())
                        .small()
                        .h(px(24.))
                        .ghost()
                        .toggled(any_base_expanded)
                        .disabled(!has_any_base && !any_base_expanded)
                        .icon(IconName::Layers)
                        .icon_size(px(12.))
                        .label(t!("conflict.base_toggle"))
                        .tooltip(t!("conflict.base_toggle_hint"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_all_conflict_base(&path_base, cx);
                        })),
                )
                .child(
                    compact_icon_button(
                        "conflict-more-actions",
                        IconName::Ellipsis,
                        t!("conflict.more_actions"),
                    )
                    .debug_selector(|| "conflict-more-actions".into())
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        move |menu, _, _| {
                            let weak_ours = weak.clone();
                            let weak_theirs = weak.clone();
                            let weak_reset = weak.clone();
                            let p_ours = path_menu.clone();
                            let p_theirs = path_menu.clone();
                            let p_reset = path_menu.clone();
                            let no_conflicts = remaining_conflicts == 0;
                            menu.item(
                                PopupMenuItem::new(t!(
                                    "conflict.accept_all_ours",
                                    label = &short_ours
                                ))
                                .icon(IconName::CheckCheck)
                                .disabled(no_conflicts)
                                .on_click(move |_, window, cx| {
                                    _ = weak_ours.update(cx, |this, cx| {
                                        this.resolve_all_conflicts_with_choice(
                                            &p_ours,
                                            ConflictChoice::Ours,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .item(
                                PopupMenuItem::new(t!(
                                    "conflict.accept_all_theirs",
                                    label = &short_theirs
                                ))
                                .icon(IconName::CheckCheck)
                                .disabled(no_conflicts)
                                .on_click(move |_, window, cx| {
                                    _ = weak_theirs.update(cx, |this, cx| {
                                        this.resolve_all_conflicts_with_choice(
                                            &p_theirs,
                                            ConflictChoice::Theirs,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(t!("conflict.reset_to_git"))
                                    .icon(IconName::RotateCcw)
                                    .disabled(!has_stage_blobs)
                                    .on_click(move |_, window, cx| {
                                        _ = weak_reset.update(cx, |this, cx| {
                                            this.reset_to_git_conflict_state(&p_reset, window, cx);
                                        });
                                    }),
                            )
                        },
                    ),
                )
                .when(host == ConflictToolbarHost::GitPanel, |row| {
                    row.when_some(callbacks.on_open_in_editor.clone(), |row, on_open| {
                        row.child(
                            compact_icon_button(
                                "conflict-open-in-editor",
                                IconName::Pencil,
                                t!("conflict.open_in_editor"),
                            )
                            .debug_selector(|| "conflict-open-in-editor".into())
                            .on_click(move |_, window, cx| on_open(window, cx)),
                        )
                    })
                })
                .when(in_session, |row| {
                    let label = if has_next_unresolved {
                        t!("conflict.mark_resolved_and_next")
                    } else {
                        t!("conflict.mark_resolved")
                    };
                    let btn = action_button("conflict-mark-resolved")
                        .debug_selector(|| "conflict-mark-resolved".into())
                        .small()
                        .h(px(24.))
                        .icon(IconName::Check)
                        .icon_size(px(12.))
                        .label(label)
                        .when(has_next_unresolved, |btn| {
                            btn.child(Icon::new(IconName::ArrowRight).size(px(12.)))
                        })
                        .disabled(workspace.conflict_busy)
                        .map(|btn| {
                            if unresolved_markers == 0 {
                                btn.primary()
                            } else {
                                btn.secondary()
                                    .bg(colors.bg)
                                    .border_1()
                                    .border_color(colors.border)
                                    .text_color(colors.warning)
                            }
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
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
                        }));
                    row.child(btn)
                }),
        )
        .into_any_element()
}

/// Shared non-text conflict resolution view (`UD`/`DU`/`DD`, binary, image, submodule) for both
/// `Workspace` editor tabs and `GitPanel`.
pub(super) fn render_special_conflict_view(
    workspace: &Workspace,
    path: &Path,
    host: ConflictToolbarHost,
    callbacks: ConflictToolbarCallbacks,
    colors: Palette,
    cx: &Context<Workspace>,
) -> AnyElement {
    let session = workspace.conflict_session.as_ref();
    let entry = session_entry(session, workspace.repository.as_deref(), path);
    let data = workspace.conflict_data.get(path);
    let kind = data
        .map(|d| d.kind)
        .or_else(|| entry.map(|e| e.kind))
        .unwrap_or(ConflictKind::BothModified);
    let is_submodule = entry.is_some_and(|e| e.submodule)
        || data.is_some_and(|d| {
            [&d.base, &d.ours, &d.theirs]
                .into_iter()
                .flatten()
                .any(|b| b.mode == "160000")
        });
    let is_image = !is_submodule && image_viewer::is_image(path);
    let is_binary = !is_submodule
        && (entry.is_some_and(|e| e.binary)
            || data.is_some_and(|d| {
                d.disk_binary
                    || [&d.base, &d.ours, &d.theirs]
                        .into_iter()
                        .flatten()
                        .any(|b| b.binary)
            }));

    let ours_label = session.map_or("Current", |s| s.ours_label.as_str());
    let theirs_label = session.map_or("Incoming", |s| s.theirs_label.as_str());
    let short_ours = short_side_label(session, true);
    let short_theirs = short_side_label(session, false);

    let badge_text: SharedString = if is_submodule {
        t!("conflict.special_submodule").into()
    } else if is_image {
        t!("conflict.special_image").into()
    } else if is_binary {
        t!("conflict.special_binary").into()
    } else {
        conflict_kind_label(kind)
    };

    let description: SharedString = match kind {
        ConflictKind::DeletedByThem => t!(
            "conflict.special_ud_desc",
            ours = ours_label,
            theirs = theirs_label
        )
        .into(),
        ConflictKind::DeletedByUs => t!(
            "conflict.special_du_desc",
            ours = ours_label,
            theirs = theirs_label
        )
        .into(),
        ConflictKind::BothDeleted => t!(
            "conflict.special_dd_desc",
            ours = ours_label,
            theirs = theirs_label
        )
        .into(),
        _ if is_submodule => t!(
            "conflict.special_submodule_desc",
            ours = ours_label,
            theirs = theirs_label
        )
        .into(),
        _ => t!(
            "conflict.special_binary_desc",
            ours = ours_label,
            theirs = theirs_label
        )
        .into(),
    };

    let rel_path = repo_relative_path(workspace.repository.as_deref(), path)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    let header_left = match host {
        ConflictToolbarHost::Workspace => {
            let op_label = operation_short_title(session.and_then(|s| s.operation.as_ref()));
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .px_2()
                        .h(px(22.))
                        .rounded(px(5.))
                        .bg(colors.hover)
                        .text_size(px(11.5))
                        .font_medium()
                        .text_color(colors.ink)
                        .child(icon(IconName::GitMergeConflict, colors.warning, 12.))
                        .child(op_label),
                )
                .child(
                    div()
                        .px_1p5()
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .bg(colors.warning.opacity(0.16))
                        .text_size(px(11.))
                        .font_semibold()
                        .text_color(colors.warning)
                        .child(badge_text.clone()),
                )
                .into_any_element()
        }
        ConflictToolbarHost::GitPanel => {
            let on_back = callbacks.on_back.clone();
            h_flex()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .when_some(on_back, |row, on_back| {
                    row.child(
                        compact_icon_button(
                            "special-conflict-back",
                            IconName::ArrowLeft,
                            t!("conflict.back_to_changes"),
                        )
                        .debug_selector(|| "special-conflict-back".into())
                        .on_click(move |_, window, cx| on_back(window, cx)),
                    )
                })
                .child(
                    div()
                        .px_1p5()
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .bg(colors.warning.opacity(0.16))
                        .text_size(px(11.))
                        .font_semibold()
                        .text_color(colors.warning)
                        .child(badge_text.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .font_medium()
                        .text_color(colors.ink)
                        .child(rel_path.clone()),
                )
                .into_any_element()
        }
    };

    let render_stage_card = |title: String, blob: Option<&git::StageBlob>, accent: Hsla| {
        v_flex()
            .flex_1()
            .min_w_0()
            .p_3()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.soft)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(accent)
                            .child(title),
                    )
                    .when_some(blob, |row, blob| {
                        let short_oid = git::short(&blob.oid).to_owned();
                        row.child(
                            div()
                                .text_size(px(11.))
                                .text_color(colors.muted)
                                .child(format!("{short_oid} · {}", blob.mode)),
                        )
                    }),
            )
            .child(match blob {
                None => div()
                    .text_size(px(12.))
                    .text_color(colors.muted)
                    .child(t!("conflict.preview_missing"))
                    .into_any_element(),
                Some(blob) if blob.mode == "160000" => {
                    let summary = blob.submodule_commit.as_ref().map_or_else(
                        || blob.oid.clone(),
                        |commit| {
                            if commit.subject.is_empty() {
                                commit.oid.clone()
                            } else {
                                format!("{} — {}", commit.short, commit.subject)
                            }
                        },
                    );
                    div()
                        .text_size(px(12.))
                        .text_color(colors.ink)
                        .child(summary)
                        .into_any_element()
                }
                Some(blob) if blob.binary => div()
                    .text_size(px(12.))
                    .text_color(colors.muted)
                    .child(t!("conflict.preview_binary", oid = git::short(&blob.oid)))
                    .into_any_element(),
                Some(blob) => {
                    if let Some(text) = &blob.text {
                        let snippet: String = text
                            .lines()
                            .take(SPECIAL_TEXT_PREVIEW_LINES)
                            .collect::<Vec<_>>()
                            .join("\n");
                        div()
                            .id("special-conflict-text-preview")
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .p_2()
                            .rounded(px(6.))
                            .bg(colors.bg)
                            .border_1()
                            .border_color(colors.border)
                            .font_family(workspace.editor_font_family(cx))
                            .text_size(px(12.))
                            .text_color(colors.ink)
                            .child(snippet)
                            .into_any_element()
                    } else {
                        div()
                            .text_size(px(12.))
                            .text_color(colors.muted)
                            .child(t!(
                                "conflict.preview_truncated",
                                oid = git::short(&blob.oid)
                            ))
                            .into_any_element()
                    }
                }
            })
    };

    let render_image_card =
        |title: String,
         img_result: Option<&Result<(Arc<RenderImage>, Size<u32>), SharedString>>,
         blob: Option<&git::StageBlob>,
         accent: Hsla| {
            v_flex()
                .flex_1()
                .min_w_0()
                .p_3()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.soft)
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(accent)
                        .child(title),
                )
                .child(match (blob, img_result) {
                    (None, _) => div()
                        .py_6()
                        .text_center()
                        .text_size(px(12.))
                        .text_color(colors.muted)
                        .child(t!("conflict.preview_missing"))
                        .into_any_element(),
                    (Some(_), Some(Ok((image, _)))) => {
                        let size = display_size(image, 1.0);
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p_2()
                            .rounded(px(6.))
                            .bg(colors.bg)
                            .border_1()
                            .border_color(colors.border)
                            .child(preview_image(image.clone(), size))
                            .into_any_element()
                    }
                    (Some(b), Some(Err(msg))) => div()
                        .py_4()
                        .text_size(px(12.))
                        .text_color(colors.muted)
                        .child(format!("{msg} ({})", git::short(&b.oid)))
                        .into_any_element(),
                    (Some(_), None) => div()
                        .py_4()
                        .text_size(px(12.))
                        .text_color(colors.muted)
                        .child(t!("common.starting"))
                        .into_any_element(),
                })
        };

    let comparison_area = if is_image {
        let previews = workspace.conflict_ui.special_conflict_previews.get(path);
        h_flex()
            .gap_3()
            .items_stretch()
            .child(render_image_card(
                t!("conflict.stage_ours", label = ours_label).into_owned(),
                previews.and_then(|p| p.ours.as_ref()),
                data.and_then(|d| d.ours.as_ref()),
                cx.theme().success,
            ))
            .child(render_image_card(
                t!("conflict.stage_theirs", label = theirs_label).into_owned(),
                previews.and_then(|p| p.theirs.as_ref()),
                data.and_then(|d| d.theirs.as_ref()),
                colors.accent,
            ))
            .into_any_element()
    } else {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .items_stretch()
                    .when(kind != ConflictKind::DeletedByUs, |row| {
                        row.child(render_stage_card(
                            t!("conflict.stage_ours", label = ours_label).into_owned(),
                            data.and_then(|d| d.ours.as_ref()),
                            cx.theme().success,
                        ))
                    })
                    .when(kind != ConflictKind::DeletedByThem, |row| {
                        row.child(render_stage_card(
                            t!("conflict.stage_theirs", label = theirs_label).into_owned(),
                            data.and_then(|d| d.theirs.as_ref()),
                            colors.accent,
                        ))
                    }),
            )
            .when_some(data.and_then(|d| d.base.as_ref()), |col, base| {
                col.child(render_stage_card(
                    t!("conflict.stage_base").into_owned(),
                    Some(base),
                    colors.muted,
                ))
            })
            .into_any_element()
    };

    let make_resolve_cb = |resolution: git::ConflictFileResolution| {
        let path_owned = path.to_owned();
        let on_next_cb = callbacks.on_next_file.clone();
        cx.listener(move |this, _, window, cx| {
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
            this.resolve_special_conflict(&path_owned, resolution, cb, window, cx);
        })
    };

    let disabled = workspace.conflict_busy || data.is_none();
    let actions_row = match kind {
        ConflictKind::DeletedByThem => h_flex()
            .gap_2()
            .child(
                action_button("special-conflict-keep-ours")
                    .primary()
                    .disabled(disabled)
                    .label(t!("conflict.keep_file", label = &short_ours))
                    .on_click(make_resolve_cb(
                        git::ConflictFileResolution::CheckoutOursAndStage,
                    )),
            )
            .child(
                action_button("special-conflict-delete")
                    .danger()
                    .disabled(disabled)
                    .icon(IconName::Trash)
                    .label(t!("conflict.delete_file"))
                    .on_click(make_resolve_cb(git::ConflictFileResolution::DeleteAndStage)),
            ),
        ConflictKind::DeletedByUs => h_flex()
            .gap_2()
            .child(
                action_button("special-conflict-keep-theirs")
                    .primary()
                    .disabled(disabled)
                    .label(t!("conflict.keep_file", label = &short_theirs))
                    .on_click(make_resolve_cb(
                        git::ConflictFileResolution::CheckoutTheirsAndStage,
                    )),
            )
            .child(
                action_button("special-conflict-delete")
                    .danger()
                    .disabled(disabled)
                    .icon(IconName::Trash)
                    .label(t!("conflict.delete_file"))
                    .on_click(make_resolve_cb(git::ConflictFileResolution::DeleteAndStage)),
            ),
        ConflictKind::BothDeleted => h_flex().gap_2().child(
            action_button("special-conflict-confirm-delete")
                .danger()
                .disabled(disabled)
                .icon(IconName::Trash)
                .label(t!("conflict.confirm_delete"))
                .on_click(make_resolve_cb(git::ConflictFileResolution::DeleteAndStage)),
        ),
        _ => h_flex()
            .gap_2()
            .child(
                action_button("special-conflict-use-ours")
                    .secondary()
                    .disabled(disabled)
                    .label(t!("conflict.use_side", label = &short_ours))
                    .on_click(make_resolve_cb(
                        git::ConflictFileResolution::CheckoutOursAndStage,
                    )),
            )
            .child(
                action_button("special-conflict-use-theirs")
                    .secondary()
                    .disabled(disabled)
                    .label(t!("conflict.use_side", label = &short_theirs))
                    .on_click(make_resolve_cb(
                        git::ConflictFileResolution::CheckoutTheirsAndStage,
                    )),
            ),
    };

    v_flex()
        .id("special-conflict-view")
        .debug_selector(|| "special-conflict-view".into())
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            h_flex()
                .h(FILE_TOOLBAR_HEIGHT)
                .w_full()
                .px_2()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(colors.soft)
                .border_b_1()
                .border_color(colors.border)
                .child(header_left),
        )
        .child(
            div()
                .id("special-conflict-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .max_w(px(760.))
                        .mx_auto()
                        .p_6()
                        .gap_4()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(file_type_icon(
                                    workspace.repository.as_deref(),
                                    &workspace.config.file_associations,
                                    path,
                                    workspace.file_formats.get(path).copied(),
                                    colors,
                                    22.,
                                ))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .font_semibold()
                                                .text_base()
                                                .text_color(colors.ink)
                                                .child(file_name(path).to_owned()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted)
                                                .child(rel_path),
                                        ),
                                ),
                        )
                        .child(div().text_sm().text_color(colors.muted).child(description))
                        .child(comparison_area)
                        .child(actions_row),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn three_way_conflict_text_reconstructs_non_overlapping_and_conflicting_hunks() {
        let base = "line 1\nline 2\nline 3\nline 4\nline 5\n";
        let ours = "line 1 ours\nline 2\nline 3\nline 4\nline 5 ours\n";
        let theirs = "line 1\nline 2\nline 3 theirs\nline 4\nline 5 theirs\n";
        let merged =
            build_three_way_conflict_text(Some(base), Some(ours), Some(theirs), "HEAD", "feat/x");
        let parsed = git::parse_conflicts_in_text(&merged);
        assert_eq!(parsed.conflicts.len(), 1);
        assert!(merged.contains("line 1 ours\nline 2\nline 3 theirs\nline 4\n"));
        assert!(
            merged.contains("<<<<<<< HEAD\nline 5 ours\n=======\nline 5 theirs\n>>>>>>> feat/x\n")
        );
    }

    #[::core::prelude::v1::test]
    fn three_way_conflict_text_handles_missing_base() {
        let ours = "alpha\nbeta\n";
        let theirs = "alpha\ngamma\n";
        let merged = build_three_way_conflict_text(None, Some(ours), Some(theirs), "main", "topic");
        let parsed = git::parse_conflicts_in_text(&merged);
        assert_eq!(parsed.conflicts.len(), 1);
        assert_eq!(
            merged,
            "alpha\n<<<<<<< main\nbeta\n=======\ngamma\n>>>>>>> topic\n"
        );
    }

    #[::core::prelude::v1::test]
    fn operation_short_title_and_side_labels_match_operation_kind() {
        let rebase = git::ConflictSession {
            operation: Some(ConflictOperationKind::Rebase {
                onto: Some("main".to_owned()),
                head_name: Some("feat/x".to_owned()),
                step: Some((2, 5)),
                commit: Some(git::ConflictCommitInfo {
                    oid: "abc123456789".to_owned(),
                    short: "abc1234".to_owned(),
                    subject: "refactor".to_owned(),
                }),
            }),
            owned_by_stroll: false,
            unresolved: Vec::new(),
            resolved: Vec::new(),
            ours_label: "main (Target)".to_owned(),
            theirs_label: "abc1234: refactor".to_owned(),
        };
        assert_eq!(
            operation_short_title(rebase.operation.as_ref()),
            "Rebase 2/5 · abc1234"
        );
        assert_eq!(short_side_label(Some(&rebase), true), "Target");
        assert_eq!(short_side_label(Some(&rebase), false), "Replaying");

        let merge = git::ConflictSession {
            operation: Some(ConflictOperationKind::Merge {
                incoming: Some("feat/y".to_owned()),
                message: "Merge branch 'feat/y'".to_owned(),
            }),
            owned_by_stroll: false,
            unresolved: Vec::new(),
            resolved: Vec::new(),
            ours_label: "main".to_owned(),
            theirs_label: "feat/y".to_owned(),
        };
        assert_eq!(
            operation_short_title(merge.operation.as_ref()),
            "Merge feat/y"
        );
        assert_eq!(short_side_label(Some(&merge), true), "Current");
        assert_eq!(short_side_label(Some(&merge), false), "Incoming");
    }

    #[::core::prelude::v1::test]
    fn special_conflict_detection_covers_delete_modify_binary_and_submodule() {
        let uu_text = git::ConflictedFileEntry {
            path: "src/main.rs".to_owned(),
            kind: ConflictKind::BothModified,
            binary: false,
            submodule: false,
            ours_mode: "100644".to_owned(),
            theirs_mode: "100644".to_owned(),
        };
        assert!(!is_special_conflict_entry(&uu_text));

        for kind in [
            ConflictKind::DeletedByUs,
            ConflictKind::DeletedByThem,
            ConflictKind::BothDeleted,
        ] {
            let entry = git::ConflictedFileEntry {
                kind,
                ..uu_text.clone()
            };
            assert!(is_special_conflict_entry(&entry));
        }

        let bin = git::ConflictedFileEntry {
            binary: true,
            ..uu_text.clone()
        };
        assert!(is_special_conflict_entry(&bin));

        let sub = git::ConflictedFileEntry {
            submodule: true,
            ..uu_text
        };
        assert!(is_special_conflict_entry(&sub));
    }

    #[::core::prelude::v1::test]
    fn theirs_side_hint_matches_operation_kind() {
        assert_eq!(theirs_side_hint(None).as_ref(), "Incoming");
        assert_eq!(
            theirs_side_hint(Some(&ConflictOperationKind::Rebase {
                onto: None,
                head_name: None,
                step: None,
                commit: None,
            }))
            .as_ref(),
            "Replaying"
        );
        assert_eq!(
            theirs_side_hint(Some(&ConflictOperationKind::CherryPick {
                commit: None,
                step: None,
            }))
            .as_ref(),
            "Picked"
        );
        assert_eq!(
            theirs_side_hint(Some(&ConflictOperationKind::Revert {
                commit: None,
                step: None,
            }))
            .as_ref(),
            "Reverted"
        );
    }

    #[::core::prelude::v1::test]
    fn conflict_editor_preserves_caret_shifts_base_and_loads_last_special_file() {
        use crate::config::ConfigFile;
        use gpui::TestDispatcher;
        use gpui_component::Root;
        use std::process::Command;
        use std::time::Duration;

        fn git(root: &Path, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn draw(visual: &mut gpui::VisualTestContext) {
            for _ in 0..8 {
                visual.run_until_parked();
                visual.executor().advance_clock(Duration::from_millis(32));
                visual.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                });
            }
        }

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-qb", "main"]);
        git(&root, &["config", "user.name", "Tester"]);
        git(&root, &["config", "user.email", "tester@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(
            root.join("code.rs"),
            "fn header_line() {}\n\nfn first() { let x = 1; }\n\nfn second() { let y = 2; }\n",
        )
        .unwrap();
        std::fs::write(root.join("removed.txt"), "base\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "base"]);

        git(&root, &["switch", "-qc", "topic"]);
        std::fs::write(
            root.join("code.rs"),
            "fn header_line() {}\n\nfn first() { let x = 1; }   \n\nfn second() { let y = 20; }\n",
        )
        .unwrap();
        git(&root, &["rm", "-q", "removed.txt"]);
        git(&root, &["add", "code.rs"]);
        git(&root, &["commit", "-qm", "topic"]);

        git(&root, &["switch", "-q", "main"]);
        std::fs::write(
            root.join("code.rs"),
            "fn header_line() {}\n\nfn first() { let x = 9; }\n\nfn second() { let y = 200; }\n",
        )
        .unwrap();
        std::fs::write(root.join("removed.txt"), "ours kept\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "main"]);

        let merge = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["merge", "topic"])
            .output()
            .unwrap();
        assert!(!merge.status.success());

        // Make `code.rs` have 2 conflicts where conflict #0 is whitespace-resolvable and #1 is real.
        std::fs::write(
            root.join("code.rs"),
            "fn header_line() {}\n<<<<<<< HEAD\nfn first() { let x = 9; }\n=======\nfn first() { let x = 1; }   \n>>>>>>> topic\n\n<<<<<<< HEAD\nfn second() { let y = 200; }\n=======\nfn second() { let y = 20; }\n>>>>>>> topic\n",
        )
        .unwrap();

        let repo = Repository::open(&root).unwrap();
        let store = Arc::new(crate::repository::Store::new(fixture.path().join("state")).unwrap());
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));

        let mut cx = gpui::TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);

        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(720.), px(640.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
                this.open_conflict_in_workspace(Path::new("code.rs"), window, cx);
            });
        });
        draw(&mut visual);

        // Status bar conflict button is square 22x22 and sits to the left of diagnostics,
        // and conflict toolbar buttons align with compact 24px toolbar controls.
        let status_conflict = visual
            .debug_bounds("conflict-status-trigger")
            .expect("status bar conflict trigger bounds");
        assert_eq!(
            status_conflict.size.width,
            crate::workspace::STATUS_BUTTON_HEIGHT
        );
        assert_eq!(
            status_conflict.size.height,
            crate::workspace::STATUS_BUTTON_HEIGHT
        );
        let status_diag = visual
            .debug_bounds("status-diagnostics-trigger:0:0:0")
            .expect("status bar diagnostics trigger bounds");
        assert!(
            status_conflict.right() < status_diag.left(),
            "conflict trigger ({status_conflict:?}) must be to the left of diagnostics ({status_diag:?})"
        );
        for selector in [
            "conflict-prev",
            "conflict-next",
            "conflict-magic-wand-all",
            "conflict-more-actions",
        ] {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing toolbar button {selector}"));
            assert_eq!(bounds.size.width, px(24.), "{selector} width");
            assert_eq!(bounds.size.height, px(24.), "{selector} height");
        }
        for selector in ["conflict-toggle-base-all", "conflict-mark-resolved"] {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing toolbar button {selector}"));
            assert_eq!(bounds.size.height, px(24.), "{selector} height");
        }
        assert!(
            !t!("conflict.mark_resolved_and_next").contains('→')
                && !t!("conflict.mark_resolved_and_next").contains("->"),
            "mark_resolved_and_next label must use an icon instead of a text arrow"
        );
        let toolbar_bounds = visual
            .debug_bounds("conflict-toolbar")
            .expect("conflict toolbar bounds");
        let more_bounds = visual
            .debug_bounds("conflict-more-actions")
            .expect("more-actions button bounds");
        let resolve_bounds = visual
            .debug_bounds("conflict-mark-resolved")
            .expect("mark-resolved button bounds");
        assert!(
            more_bounds.right() <= resolve_bounds.left()
                && resolve_bounds.right() <= toolbar_bounds.right(),
            "mark-resolved ({resolve_bounds:?}) must fit inside toolbar ({toolbar_bounds:?}) without overlapping more-actions ({more_bounds:?})"
        );

        // Place caret on line 0 (`fn header_line() {}`, byte offset 4), expand Base on conflict #1,
        // then run Magic Wand to resolve conflict #0: caret must stay at offset 4, and expanded_base
        // must shift from {1} to {0}!
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let code_path = PathBuf::from("code.rs");
                this.toggle_conflict_block_base(&code_path, 1, cx);
                let editor = this.files[&code_path].editor.clone();
                editor.update(cx, |editor, cx| {
                    editor.set_selected_range_with_direction(4..4, false, cx);
                });
                this.auto_resolve_all_conflicts(&code_path, window, cx);
            });
        });
        draw(&mut visual);

        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = &ws.files[Path::new("code.rs")];
            assert_eq!(
                file.editor.read(cx).selected_range(),
                4..4,
                "resolving conflict #0 must preserve unrelated caret on line 0"
            );
            assert!(
                file.conflict.expanded_base.contains(&0)
                    && !file.conflict.expanded_base.contains(&1),
                "expanded_base must shift index 1 -> 0 after resolving conflict #0: {:?}",
                file.conflict.expanded_base
            );
            assert_eq!(file.conflict.conflict_count(), 1);
        });

        // Stage code.rs so only the special UD conflict `removed.txt` remains, then resolve it
        // in WorkspaceView::Editor and verify it loads cleanly instead of showing a zombie empty tab.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let code_path = PathBuf::from("code.rs");
                this.resolve_conflict_block(&code_path, 0, ConflictChoice::Ours, window, cx);
            });
        });
        draw(&mut visual);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.mark_conflict_resolved(Path::new("code.rs"), None, window, cx);
            });
        });
        draw(&mut visual);

        // Now `removed.txt` (UD special conflict) should be active; resolve via CheckoutOursAndStage.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert_eq!(this.tabs.active(), Some(Path::new("removed.txt")));
                this.resolve_special_conflict(
                    Path::new("removed.txt"),
                    git::ConflictFileResolution::CheckoutOursAndStage,
                    None,
                    window,
                    cx,
                );
            });
        });
        draw(&mut visual);

        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(
                ws.conflict_session
                    .as_ref()
                    .is_some_and(|s| s.unresolved.is_empty()),
                "all conflicts must be resolved"
            );
            assert!(
                ws.files.contains_key(Path::new("removed.txt")),
                "resolving the last special conflict on disk must load the resolved file into Workspace::files instead of leaving an unloaded zombie tab"
            );
        });
    }
}
