use std::path::Path;

use anyhow::Context as _;
use gpui_component::diff::DiffSide;
use gpui_component::input::Rope;
use rust_i18n::t;

use crate::session::SourceLocation;
use crate::workspace::editor_git::{HunkDirection, HunkNavigationAnchor};
use crate::workspace::git_panel::*;
use crate::workspace::image_preview::{ImageHoverSource, decode_preview};

#[derive(PartialEq)]
pub(in crate::workspace::git_panel) struct CommitSummaryLayout {
    pub(super) width: Pixels,
    pub(super) rem: Pixels,
    pub(super) scale: f32,
    pub(super) font: Font,
    pub(super) locale: String,
    pub(super) only_matching: bool,
    pub(super) has_visible_files: bool,
    pub(super) whitespace: bool,
    pub(super) show_details: bool,
    pub(super) message: Option<(Rope, usize)>,
}

pub(in crate::workspace::git_panel) struct PendingEditorOpen {
    pub(in crate::workspace::git_panel) path: String,
    pub(super) from: Option<SourceLocation>,
}

pub(in crate::workspace::git_panel) struct LivePatch {
    pub(super) base: Option<Arc<str>>,
    pub(super) version: git::FileVersion,
}

pub(in crate::workspace::git_panel) const IMAGE_DIFF_HEIGHT: Pixels = px(128.);
pub(super) const THUMBNAIL_SIZE: Size<Pixels> = size(px(160.), px(112.));
pub(super) const IMAGE_DIFF_CACHE_SIZE: usize = 64;
pub(super) const UNTRACKED_STATS_INTERVAL: Duration = Duration::from_millis(16);

pub(in crate::workspace::git_panel) enum DiffImage {
    Ready(DiffThumbnail),
    Missing,
    Unsupported,
    UnsupportedHelper,
    Failed,
}

pub(in crate::workspace::git_panel) struct DiffThumbnail {
    pub(in crate::workspace::git_panel) image: Arc<RenderImage>,
    pub(super) hover: ImageHoverSource,
}

pub(super) fn image_diff_format(file: &git::ChangedFile, side: Side) -> bool {
    let (path, mode) = match side {
        Side::Old => (
            file.old_path.as_deref().unwrap_or(&file.path),
            file.old_mode.as_str(),
        ),
        Side::New => (file.path.as_str(), file.new_mode.as_str()),
    };
    mode != "120000" && crate::image_viewer::is_image(Path::new(path))
}

pub(super) fn image_diff_candidate(file: &git::ChangedFile) -> bool {
    !file.conflict()
        && !file.submodule()
        && [Side::Old, Side::New]
            .into_iter()
            .any(|side| image_diff_format(file, side))
}

pub(super) fn diff_images(
    backend: &git::Backend,
    repository: &Arc<Repository>,
    detail: &Arc<Changes>,
    ix: usize,
    renderer: SvgRenderer,
    scale: f32,
) -> [DiffImage; 2] {
    if !backend.supports_image_diff() {
        return [DiffImage::UnsupportedHelper, DiffImage::UnsupportedHelper];
    }
    let cache = crate::resource_cache::ResourceCache::for_desktop();
    let file = &detail.files[ix];
    [Side::Old, Side::New].map(|side| {
        let mode = match side {
            Side::Old => &file.old_mode,
            Side::New => &file.new_mode,
        };
        if mode == "000000" && detail.comparison.commit_target().is_some() {
            return DiffImage::Missing;
        }
        // Refuse symlinks on either side, including type changes.
        if !image_diff_format(file, side) {
            return DiffImage::Unsupported;
        }
        let path = snapshot_path(
            file,
            if side == Side::Old {
                DiffSide::Original
            } else {
                DiffSide::Modified
            },
        );
        match backend.image_diff_side(repository, detail, file, side, cache.as_ref()) {
            Ok(Some(bytes)) => match decode_preview(
                path,
                &bytes.0,
                renderer.clone(),
                (THUMBNAIL_SIZE.width * scale).as_f32().ceil() as u32,
                (THUMBNAIL_SIZE.height * scale).as_f32().ceil() as u32,
            ) {
                Ok(preview) => {
                    let backend = backend.clone();
                    let repository = repository.clone();
                    let detail = detail.clone();
                    let cache = cache.clone();
                    let hover = ImageHoverSource::new(path.to_owned(), move || {
                        backend
                            .image_diff_side(
                                &repository,
                                &detail,
                                &detail.files[ix],
                                side,
                                cache.as_ref(),
                            )?
                            .map(|bytes| bytes.0)
                            .context(t!("git.missing_snapshot"))
                    });
                    DiffImage::Ready(DiffThumbnail {
                        image: preview.image,
                        hover,
                    })
                }
                Err(_) => DiffImage::Failed,
            },
            Ok(None) => DiffImage::Missing,
            Err(_) => DiffImage::Failed,
        }
    })
}

pub(super) fn release_diff_images(images: [DiffImage; 2], window: &mut Window) {
    for image in images {
        if let DiffImage::Ready(thumbnail) = image {
            _ = window.drop_image(thumbnail.image);
        }
    }
}

pub(super) fn translated_placeholder(file: &git::ChangedFile) -> Result<DiffFile> {
    let message = if file.conflict() {
        t!("git.file_conflict")
    } else if file.submodule() {
        t!("git.submodule_changed")
    } else {
        Cow::Borrowed("")
    };
    git::placeholder(file, &message)
}

pub(in crate::workspace::git_panel) struct FileOperations {
    pub(super) version: git::FileVersion,
    staged: Option<HunkActions>,
    unstaged: Option<HunkActions>,
    pub(super) staged_worktree: Vec<std::ops::Range<usize>>,
}

pub(super) struct HunkActions {
    pub(super) whole_file: bool,
    pub(super) blocks: Vec<git::Block>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace::git_panel) struct ActionBlocks {
    pub(in crate::workspace::git_panel) staged: Option<usize>,
    pub(in crate::workspace::git_panel) unstaged: Option<usize>,
}

pub(in crate::workspace::git_panel) enum HunkTarget {
    Index(usize),
    FileEdge(HunkDirection),
    Load(HunkDirection),
}

pub(in crate::workspace::git_panel) struct HunkNavigation {
    pub(in crate::workspace::git_panel) path: SharedString,
    pub(in crate::workspace::git_panel) target: HunkTarget,
    pub(in crate::workspace::git_panel) anchor: HunkNavigationAnchor,
}

impl FileOperations {
    pub(super) fn patch(&self, layer: git::Layer) -> Option<&HunkActions> {
        match layer {
            git::Layer::Staged => self.staged.as_ref(),
            git::Layer::Unstaged => self.unstaged.as_ref(),
        }
    }
}

pub(super) fn block_at(blocks: &[git::Block], line: usize, original: bool) -> Option<usize> {
    let range = |block: &git::Block| {
        if original {
            block.old_start..block.old_start + block.old_count
        } else {
            block.new_start..block.new_start + block.new_count
        }
    };
    let index = blocks.partition_point(|block| range(block).end <= line);
    range(blocks.get(index)?).contains(&line).then_some(index)
}

/// Project a HEAD line that survived staging into index coordinates.
pub(super) fn index_line(staged: &[git::Block], line: usize) -> Option<usize> {
    let old_end = |block: &git::Block| block.old_start + block.old_count.saturating_sub(1);
    let previous = staged.partition_point(|block| old_end(block) < line);
    if staged
        .get(previous)
        .is_some_and(|block| block.old_count > 0 && block.old_start <= line)
    {
        return None;
    }
    let Some(block) = previous.checked_sub(1).and_then(|ix| staged.get(ix)) else {
        return Some(line);
    };
    let new_end = block.new_start + block.new_count.saturating_sub(1);
    Some(new_end + (line - old_end(block)))
}

impl From<git::LayerPatch> for HunkActions {
    fn from(patch: git::LayerPatch) -> Self {
        Self {
            whole_file: patch.whole_file(),
            blocks: patch.blocks,
        }
    }
}

pub(in crate::workspace::git_panel) fn change_stat(
    stats: &git::ChangeStats,
    file: &git::ChangedFile,
) -> git::ChangeStat {
    stats.get(&file.path).copied().unwrap_or(git::ChangeStat {
        binary: file.binary,
        counts: file.counts,
    })
}

impl Review {
    pub(in crate::workspace::git_panel) fn is_uncommitted(&self) -> bool {
        matches!(
            self.detail.comparison,
            Comparison::Worktree { base: None, .. }
        )
    }

    pub(super) fn counts_as_untracked(&self, file: &git::ChangedFile) -> bool {
        matches!(
            self.detail.comparison.worktree_mode(),
            Some(Mode::All | Mode::Unstaged)
        ) && file.untracked()
    }

    pub(super) fn defer_image_patch(&self, ix: usize, stats_loading: bool) -> bool {
        let file = &self.detail.files[ix];
        let regular = |mode: &str| matches!(mode, "100644" | "100755");
        let simple = match file.code {
            'A' => file.old_mode == "000000" && regular(&file.new_mode),
            'D' => file.new_mode == "000000" && regular(&file.old_mode),
            'M' => regular(&file.new_mode) && file.old_mode == file.new_mode,
            _ => false,
        };
        if !simple || !self.image_files[ix] || self.detail.comparison.commit_target().is_none() {
            return false;
        }
        let stat = change_stat(&self.stats, file);
        // Keep text-capable formats on the patch path until Git confirms the file is binary.
        stat.binary
            || (stats_loading
                && stat.counts.is_none()
                && matches!(
                    crate::image_viewer::format(Path::new(&file.path)),
                    Some(
                        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp
                    )
                ))
    }

    pub(super) fn apply_stats(&mut self, mut stats: git::ChangeStats) {
        for file in &self.detail.files {
            if file.conflict() {
                stats.remove(&file.path);
            } else if self.counts_as_untracked(file) {
                // A path recreated after staging its deletion can appear in numstat as deleted.
                match self.stats.get(&file.path) {
                    Some(&stat) => {
                        stats.insert(file.path.clone(), stat);
                    }
                    None => {
                        stats.remove(&file.path);
                    }
                }
            }
        }
        self.stats = Rc::new(stats);
        self.update_totals();
        self.summary_layout = None;
    }

    pub(super) fn merge_untracked_stats(&mut self, stats: git::ChangeStats) -> bool {
        let mut updated = false;
        for (path, stat) in stats {
            let Some(&ix) = self.by_path.get(&path) else {
                continue;
            };
            if self.counts.contains_key(&ix)
                || (matches!(self.patches[ix], PatchState::Ready) && self.documents[ix].is_binary())
            {
                continue;
            }
            let file = &self.detail.files[ix];
            let previous = change_stat(&self.stats, file);
            let untracked = self.counts_as_untracked(file);
            Rc::make_mut(&mut self.stats).insert(path, stat);
            if stat != previous {
                let (old_add, old_del) = previous.counts.unwrap_or_default();
                let (add, del) = stat.counts.unwrap_or_default();
                let target = if untracked {
                    &mut self.untracked_totals
                } else {
                    &mut self.totals
                };
                target.0 = target.0 - old_add + add;
                target.1 = target.1 - old_del + del;
                updated = true;
            }
        }
        if updated {
            self.summary_layout = None;
        }
        updated
    }

    pub(super) fn update_totals(&mut self) {
        let mut tracked = (0, 0);
        let mut untracked = (0, 0);
        for (ix, file) in self.detail.files.iter().enumerate() {
            let Some((add, del)) = self
                .counts
                .get(&ix)
                .copied()
                .or(change_stat(&self.stats, file).counts)
            else {
                continue;
            };
            let target = if self.counts_as_untracked(file) {
                &mut untracked
            } else {
                &mut tracked
            };
            target.0 += add;
            target.1 += del;
        }
        self.totals = tracked;
        self.untracked_totals = untracked;
    }

    pub(super) fn reconcile_worktree(&mut self, previous: &mut Self, changed: &HashSet<String>) {
        let base_changed = self.detail.comparison != previous.detail.comparison
            || self.detail.base != previous.detail.base;
        let same_tree = self.detail.files.len() == previous.detail.files.len()
            && self
                .detail
                .files
                .iter()
                .zip(&previous.detail.files)
                .all(|(new, old)| new.path == old.path && new.old_path == old.old_path);
        if same_tree {
            *self.tree_rows.get_mut() = previous.tree_rows.get_mut().take();
        }
        for (ix, file) in self.detail.files.iter().enumerate() {
            let Some(&old) = previous.by_path.get(&file.path) else {
                continue;
            };
            let before = &previous.detail.files[old];
            self.openable[ix] = previous.openable[old];
            if file.conflict() || before.conflict() || file.submodule() || before.submodule() {
                continue;
            }
            if !file.untracked() && file.counts.is_none() && !file.binary {
                let mut stat = change_stat(&previous.stats, before);
                stat.counts = previous.counts.get(&old).copied().or(stat.counts);
                if stat.binary || stat.counts.is_some() {
                    Rc::make_mut(&mut self.stats).insert(file.path.clone(), stat);
                }
            }
            self.patch_display[ix] = std::mem::take(&mut previous.patch_display[old]);
            // Keep the last displayed content while a changed file's replacement loads.
            if self.patch_display[ix].truncated.is_some() {
                self.documents[ix] = previous.documents[old].clone();
                // These actions refer to the patch still on screen. Git verifies its version.
                if let Some(version) = previous.versions.remove(&old) {
                    self.versions.insert(ix, version);
                }
                if let Some(operations) = previous.operations.remove(&old) {
                    self.operations.insert(ix, operations);
                }
                if let Some(sources) = previous.sources.remove(&old) {
                    self.sources.insert(ix, sources);
                }
                if let Some(live) = previous.live.remove(&old) {
                    self.live.insert(ix, live);
                }
            }
            let affected = |path: &str| {
                std::path::Path::new(path)
                    .ancestors()
                    .filter_map(std::path::Path::to_str)
                    .any(|path| changed.contains(path))
            };
            let affected = affected(&file.path) || file.old_path.as_deref().is_some_and(affected);
            if base_changed
                || affected
                || file.code != before.code
                || file.worktree != before.worktree
                || file.old_path != before.old_path
                || file.old_mode != before.old_mode
                || file.new_mode != before.new_mode
            {
                continue;
            }
            if file.untracked()
                && let Some(&stat) = previous.stats.get(&file.path)
            {
                Rc::make_mut(&mut self.stats).insert(file.path.clone(), stat);
            }
            if let Some(images) = previous.images.remove(&old) {
                self.images.insert(ix, images);
            }
            if matches!(previous.patches[old], PatchState::Failed) {
                self.patches[ix] = PatchState::Failed;
            }
            if !matches!(previous.patches[old], PatchState::Ready) {
                continue;
            }
            if let Some(assets) = previous.pending_assets.remove(&old) {
                self.pending_assets.insert(ix, assets);
            }
            self.patches[ix] = previous.patches[old].clone();
            if let Some(&counts) = previous.counts.get(&old) {
                Rc::make_mut(&mut self.counts).insert(ix, counts);
            }
        }
        self.update_totals();
        self.image_order
            .extend(previous.image_order.iter().filter_map(|&old| {
                let &ix = self.by_path.get(&previous.detail.files[old].path)?;
                self.images.contains_key(&ix).then_some(ix)
            }));
    }
}

// Display requests share a diff process when their options and layers match.
pub(super) fn prefetch(
    backend: &git::Backend,
    detail: &Changes,
    requests: &[(usize, usize)],
    whitespace: bool,
) -> HashMap<usize, git::FileChanges> {
    let mut indices = Vec::new();
    let mut batch = Vec::new();
    for &(ix, context) in requests {
        if let Some(mode) = batchable(backend, detail, &detail.files[ix]) {
            indices.push(ix);
            batch.push((
                detail.files[ix].path.clone(),
                git::FileDiffOptions {
                    mode,
                    context: if mode == Mode::All { 0 } else { context },
                    whitespace,
                },
            ));
        }
    }
    if batch.len() < 2 {
        return HashMap::new();
    }
    backend
        .file_changes_batch(&batch)
        .map(|results| indices.into_iter().zip(results).collect())
        .unwrap_or_default()
}

pub(super) fn batchable(
    backend: &git::Backend,
    detail: &Changes,
    file: &git::ChangedFile,
) -> Option<Mode> {
    if !backend.supports_git_edit() {
        return None;
    }
    let Comparison::Worktree { mode, base: None } = detail.comparison else {
        return None;
    };
    (!file.submodule() && !file.conflict()).then_some(mode)
}

pub(in crate::workspace::git_panel) fn has_live_target(comparison: &Comparison) -> bool {
    matches!(comparison.worktree_mode(), Some(Mode::All | Mode::Unstaged))
}

pub(in crate::workspace::git_panel) fn is_custom_worktree(comparison: &Comparison) -> bool {
    has_live_target(comparison)
        && matches!(
            comparison,
            Comparison::Versions { .. } | Comparison::Worktree { base: Some(_), .. }
        )
}

pub(in crate::workspace::git_panel) fn aligns_historical_snapshots(
    comparison: &Comparison,
) -> bool {
    matches!(
        comparison,
        Comparison::Commit { .. }
            | Comparison::Stash { .. }
            | Comparison::Versions { .. }
            | Comparison::Worktree { base: Some(_), .. }
    )
}

pub(super) fn snapshot_worktree_path(
    comparison: &Comparison,
    file: &git::ChangedFile,
    side: DiffSide,
) -> Option<PathBuf> {
    (aligns_historical_snapshots(comparison)
        && (side == DiffSide::Original || comparison.commit_target().is_some()))
    .then(|| {
        PathBuf::from(if side == DiffSide::Original {
            file.old_path.as_deref().unwrap_or(&file.path)
        } else {
            &file.path
        })
    })
}

#[derive(Clone)]
pub(in crate::workspace::git_panel) struct PatchAssets {
    pub(super) version: Option<git::FileVersion>,
    pub(super) operations: Option<git::FileDiffOptions>,
    pub(super) source: Option<(SharedString, Option<git::Layer>)>,
    pub(super) content: Option<[u8; 32]>,
}

impl PatchAssets {
    pub(super) fn operations(
        &self,
        backend: &git::Backend,
        file: &git::ChangedFile,
    ) -> Option<FileOperations> {
        let version = self.version.as_ref()?;
        let actions = backend.file_changes(&file.path, self.operations?).ok()?;
        if &actions.version != version {
            return None;
        }
        let mut operations = FileOperations {
            version: actions.version,
            staged: None,
            unstaged: None,
            staged_worktree: Vec::new(),
        };
        for patch in actions.layers {
            let destination = match patch.layer {
                git::Layer::Staged => &mut operations.staged,
                git::Layer::Unstaged => &mut operations.unstaged,
            };
            *destination = Some(patch.into());
        }
        if let Some(staged) = operations.patch(git::Layer::Staged) {
            let unstaged = operations
                .patch(git::Layer::Unstaged)
                .map_or(&[][..], |patch| patch.blocks.as_slice());
            let project = crate::workspace::editor_git::worktree_line;
            operations.staged_worktree = staged
                .blocks
                .iter()
                .map(|block| {
                    let start = block
                        .new_start
                        .saturating_sub(usize::from(block.new_count > 0));
                    let end = start + block.new_count;
                    project(start, unstaged, true)..project(end, unstaged, block.new_count == 0)
                })
                .collect();
        }
        Some(operations)
    }

    pub(super) fn sources(
        &self,
        backend: &git::Backend,
        detail: &Changes,
        file: &git::ChangedFile,
    ) -> Vec<((SharedString, DiffSide), Rope, &'static str)> {
        let mut sources = Vec::new();
        if file.submodule() || file.conflict() || file.binary {
            return sources;
        }
        if let Some((path, layer)) = &self.source {
            for (side, diff_side, source_path) in [
                (
                    Side::Old,
                    DiffSide::Original,
                    file.old_path.as_deref().unwrap_or(&file.path),
                ),
                (Side::New, DiffSide::Modified, file.path.as_str()),
            ] {
                let snapshot = if let Some(layer) = layer {
                    backend.layer_snapshot(&file.path, *layer, side)
                } else {
                    backend.snapshot(detail, file, side)
                };
                if let Ok(git::Snapshot::Text {
                    text,
                    truncated: false,
                }) = snapshot
                {
                    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
                    let rope = Rope::from(text.as_str());
                    let language =
                        crate::workspace::language_for_source(Path::new(source_path), &rope);
                    sources.push(((path.clone(), diff_side), rope, language));
                }
            }
        }
        if !sources.is_empty()
            && self.version.as_ref().is_some_and(|version| {
                backend.file_version(&file.path).ok().as_ref() != Some(version)
            })
        {
            sources.clear();
        }
        sources
    }
}

pub(in crate::workspace::git_panel) fn is_all_worktree_changes(comparison: &Comparison) -> bool {
    matches!(
        comparison,
        Comparison::Worktree {
            mode: Mode::All,
            base: None
        }
    )
}

pub(super) fn review_patch(
    backend: &git::Backend,
    detail: &Changes,
    file: &git::ChangedFile,
    context: usize,
    whitespace: bool,
    prefetched: Option<git::FileChanges>,
) -> Result<(git::Patch, PatchAssets)> {
    let mode = batchable(backend, detail, file);
    let mixed = is_all_worktree_changes(&detail.comparison);
    let verified = mode.and_then(|mode| {
        prefetched
            .or_else(|| {
                backend
                    .file_changes(
                        &file.path,
                        git::FileDiffOptions {
                            mode,
                            context: if mixed { 0 } else { context },
                            whitespace,
                        },
                    )
                    .ok()
            })
            .filter(|changes| changes.version.status.as_ref() == file.worktree.as_ref())
    });
    // A draft can only use the baseline from the same source version as the displayed patch.
    let custom_version = (is_custom_worktree(&detail.comparison) && !file.binary)
        .then(|| backend.file_version(&file.path).ok())
        .flatten()
        .filter(|version| version.status.as_ref() == file.worktree.as_ref());
    let layer = (!mixed)
        .then(|| verified.as_ref()?.layers.first())
        .flatten();
    let (patch, content) = if let Some(layer) = layer {
        (git::render_patch(file, layer.patch.clone())?, None)
    } else if mixed {
        let raw = backend.review_patch_text(detail, file, context, whitespace)?;
        let content = raw.content_fingerprint();
        (git::render_patch(file, raw)?, Some(content))
    } else {
        (backend.patch(detail, file, context, whitespace)?, None)
    };
    let source = (verified.is_some() || mixed || mode.is_none())
        .then(|| (patch.document.path().clone(), layer.map(|p| p.layer)));
    let operations = mode
        .filter(|_| verified.is_some())
        .map(|mode| git::FileDiffOptions {
            mode,
            context: 0,
            whitespace,
        });
    let version = verified.map(|changes| changes.version).or_else(|| {
        custom_version.filter(|version| {
            !patch.truncated
                && !patch.document.is_binary()
                && backend.file_version(&file.path).ok().as_ref() == Some(version)
        })
    });
    Ok((
        patch,
        PatchAssets {
            version,
            operations,
            source,
            content,
        },
    ))
}

pub(super) fn snapshot_path(file: &git::ChangedFile, side: DiffSide) -> &Path {
    let path = if side == DiffSide::Original {
        file.old_path.as_deref().unwrap_or(&file.path)
    } else {
        &file.path
    };
    Path::new(path)
}

pub(super) fn scope_diff_document(
    mut document: DiffFile,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> DiffFile {
    if let Some(workspace) = workspace.upgrade() {
        let workspace = workspace.read(cx);
        for (side, path) in [
            (DiffSide::Original, document.original_path()),
            (DiffSide::Modified, document.modified_path()),
        ]
        .map(|(side, path)| (side, path.cloned()))
        {
            if let Some(path) = path {
                let path_ref = Path::new(path.as_ref());
                let resources = workspace.source_resources(path_ref);
                if let Some(language) = workspace.path_highlight_override(path_ref) {
                    if language == "markdown"
                        || resources.scoped_syntax("markdown").as_ref() == Some(&language)
                        || resources.is_textmate_syntax(&language)
                    {
                        document = document.with_syntax_line_limit(64 * 1024);
                    }
                    document = document.with_side_language(side, language);
                } else if resources.for_path(path_ref).is_none() {
                    let mut matched = None;
                    if path_ref.extension().is_none() {
                        let first_line = document
                            .patch_source_lines()
                            .find(|(s, line, _)| *line == 1 && *s == side)
                            .or_else(|| {
                                (side == DiffSide::Original)
                                    .then(|| {
                                        document.patch_source_lines().find(|(s, line, _)| {
                                            *line == 1 && *s == DiffSide::Modified
                                        })
                                    })
                                    .flatten()
                            })
                            .map(|(_, _, line)| line);
                        if let Some(first_line) = first_line
                            && let Some((_, syntax)) = resources.for_first_line(first_line)
                        {
                            matched = Some(syntax);
                        }
                    }
                    if matched.is_none() && crate::workspace::language_for(path_ref) == "text" {
                        matched = document
                            .patch_source_lines()
                            .filter(|(s, line, _)| *s == side && *line <= 5)
                            .find_map(|(_, _, text)| {
                                resources
                                    .for_modeline_line(text)
                                    .filter(|(id, _)| *id != "text")
                                    .map(|(_, syntax)| syntax)
                            });
                    }
                    if let Some(syntax) = matched {
                        document = document
                            .with_syntax_line_limit(64 * 1024)
                            .with_side_language(side, syntax);
                    }
                }
            }
        }
    }
    document
}
