use rust_i18n::t;

use std::{collections::BTreeMap, path::Path};

use gpui_component::{
    checkbox::Checkbox,
    collapsible::Collapsible,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
};

use super::{
    review::{change_stat, diff_counts, status_badge},
    *,
};
use crate::workspace::{
    baseline_aligned, file_name_font_size, scroll_row_with_context,
    tree_motion::{self, ROW_HEIGHT as TREE_ROW_HEIGHT},
};

const MIN_STAGE_SLOT_WIDTH: Pixels = px(24.);
// The slot already leaves space to the left of its indicator.
const STAGE_SLOT_MARGIN_LEFT: Pixels = px(-4.);
const STAGE_SLOT_PADDING_RIGHT: Pixels = px(6.);
const ROW_HOVER_GROUP: &str = "git-tree-row";
const TREE_ROW_RIGHT_PADDING: Pixels = px(16.);
const HUNK_PANEL_MAX_HEIGHT: Pixels = px(190.);

fn hunk_count(count: usize) -> Cow<'static, str> {
    if count == 1 {
        t!("git.hunk_count_one", count = count)
    } else {
        t!("git.hunk_count_other", count = count)
    }
}

#[derive(Default)]
struct Directory {
    children: BTreeMap<String, Directory>,
    files: Vec<usize>,
    matches_filter: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SectionKind {
    Conflicts,
    Changes,
}

impl SectionKind {
    fn key(self) -> &'static str {
        match self {
            Self::Conflicts => "__conflicts__",
            Self::Changes => "__changes__",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RowKind {
    Section,
    Folder,
    File,
}

#[derive(PartialEq, Eq, Hash)]
enum MotionKey {
    Section(SectionKind),
    Folder(String),
    File(usize),
}

#[derive(Clone)]
pub(super) enum Row {
    Section {
        kind: SectionKind,
        count: usize,
    },
    Folder {
        path: String,
        label: String,
        depth: usize,
        closed: bool,
        files: Rc<[usize]>,
    },
    File {
        ix: usize,
        depth: usize,
    },
}

pub(super) fn matches(file: &git::ChangedFile, filter: &str) -> bool {
    filter.is_empty()
        || file.path.to_lowercase().contains(filter)
        || file
            .old_path
            .as_ref()
            .is_some_and(|old| old.to_lowercase().contains(filter))
}

impl Directory {
    fn from_files(files: &[git::ChangedFile], matching: &[usize]) -> Self {
        let mut root = Self::default();
        for (ix, file) in files.iter().enumerate() {
            let matches = matching.binary_search(&ix).is_ok();
            let mut current = &mut root;
            if let Some((parent, _)) = file.path.rsplit_once('/') {
                for part in parent.split('/') {
                    current = current.children.entry(part.to_owned()).or_default();
                    current.matches_filter |= matches;
                }
            }
            current.files.push(ix);
        }
        root
    }

    fn all_files(&self) -> impl Iterator<Item = usize> + '_ {
        fn collect(dir: &Directory, files: &mut Vec<usize>) {
            for child in dir.children.values() {
                collect(child, files);
            }
            files.extend(&dir.files);
        }
        let mut files = Vec::new();
        collect(self, &mut files);
        files.into_iter()
    }

    fn rows(
        &self,
        prefix: &str,
        depth: usize,
        closed: &BTreeSet<String>,
        force_open: bool,
        matching: &[usize],
        rows: &mut Vec<Row>,
    ) {
        for (segment, dir) in &self.children {
            if !dir.matches_filter {
                continue;
            }
            let mut label = segment.clone();
            let mut path = if prefix.is_empty() {
                segment.clone()
            } else {
                format!("{prefix}/{segment}")
            };
            let mut current = dir;
            while current.files.is_empty() && current.children.len() == 1 && !closed.contains(&path)
            {
                let (part, child) = current.children.first_key_value().unwrap();
                label.push('/');
                label.push_str(part);
                path.push('/');
                path.push_str(part);
                current = child;
            }
            let is_closed = !force_open && closed.contains(&path);
            rows.push(Row::Folder {
                path: path.clone(),
                label,
                depth,
                closed: is_closed,
                files: current.all_files().collect(),
            });
            if !is_closed {
                current.rows(&path, depth + 1, closed, force_open, matching, rows);
            }
        }
        rows.extend(
            self.files
                .iter()
                .filter(|ix| matching.binary_search(ix).is_ok())
                .map(|&ix| Row::File { ix, depth }),
        );
    }
}

pub(super) struct TreeScrollAnchor {
    kind: RowKind,
    path: String,
    inset: Pixels,
}

pub(super) struct TreeRows {
    filter: String,
    rows: Rc<Vec<Row>>,
    positions: Vec<Option<usize>>,
    follow_rows: Vec<Option<usize>>,
    matching_count: usize,
}

impl TreeRows {
    pub(super) fn file_row(&self, file: usize) -> Option<usize> {
        let row = self.follow_rows[file]?;
        matches!(self.rows[row], Row::File { .. }).then_some(row)
    }

    fn build(review: &Review, filter: &str) -> Self {
        let mut positions = vec![None; review.detail.files.len()];
        let matching = review
            .detail
            .files
            .iter()
            .enumerate()
            .filter_map(|(ix, file)| {
                if !matches(file, filter) {
                    return None;
                }
                Some(ix)
            })
            .collect::<Vec<_>>();

        let (conflicted, regular): (Vec<usize>, Vec<usize>) = if review.is_uncommitted() {
            matching
                .iter()
                .copied()
                .partition(|&ix| review.detail.files[ix].conflict())
        } else {
            (Vec::new(), matching.clone())
        };

        let mut rows = Vec::new();
        if !conflicted.is_empty() {
            rows.push(Row::Section {
                kind: SectionKind::Conflicts,
                count: conflicted.len(),
            });
            for &ix in &conflicted {
                rows.push(Row::File { ix, depth: 0 });
            }
            if !regular.is_empty() {
                rows.push(Row::Section {
                    kind: SectionKind::Changes,
                    count: regular.len(),
                });
            }
        }
        if !regular.is_empty() {
            Directory::from_files(&review.detail.files, &regular).rows(
                "",
                0,
                &review.directories,
                !filter.is_empty(),
                &regular,
                &mut rows,
            );
        }

        let mut position = 0usize;
        for &ix in conflicted.iter().chain(regular.iter()) {
            position += 1;
            positions[ix] = Some(position);
        }

        let mut follow_rows = vec![None; review.detail.files.len()];
        for (row, entry) in rows.iter().enumerate() {
            match entry {
                Row::File { ix, .. } => follow_rows[*ix] = Some(row),
                Row::Folder {
                    closed: true,
                    files,
                    ..
                } => {
                    // The tree stops at each visible folded ancestor.
                    for &ix in files.iter().filter(|&&ix| positions[ix].is_some()) {
                        follow_rows[ix] = Some(row);
                    }
                }
                Row::Folder { .. } | Row::Section { .. } => {}
            }
        }
        Self {
            filter: filter.to_owned(),
            rows: Rc::new(rows),
            positions,
            follow_rows,
            matching_count: matching.len(),
        }
    }

    fn identity<'a>(row: &'a Row, files: &'a [git::ChangedFile]) -> (RowKind, &'a str) {
        match row {
            Row::Section { kind, .. } => (RowKind::Section, kind.key()),
            Row::Folder { path, .. } => (RowKind::Folder, path),
            Row::File { ix, .. } => (RowKind::File, &files[*ix].path),
        }
    }

    fn follow_identity(&self, file: usize, review: &Review) -> Option<(bool, String)> {
        let row = self.follow_rows[file]?;
        match Self::identity(&self.rows[row], &review.detail.files) {
            (RowKind::Folder, path) => Some((true, path.to_owned())),
            (RowKind::File, path) => Some((false, path.to_owned())),
            (RowKind::Section, _) => None,
        }
    }

    fn top_index(&self, y: Pixels, row_height: Pixels) -> usize {
        ((-y / row_height) as usize).min(self.rows.len().saturating_sub(1))
    }

    fn scroll_anchor(
        &self,
        review: &Review,
        y: Pixels,
        row_height: Pixels,
    ) -> Option<TreeScrollAnchor> {
        let top = self.top_index(y, row_height);
        let (kind, path) = Self::identity(self.rows.get(top)?, &review.detail.files);
        Some(TreeScrollAnchor {
            kind,
            path: path.to_owned(),
            inset: y + row_height * top,
        })
    }

    fn nearest_scroll_y(
        &self,
        previous: &Review,
        next: &Self,
        review: &Review,
        y: Pixels,
        row_height: Pixels,
    ) -> Option<Pixels> {
        let positions = next
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| (Self::identity(row, &review.detail.files), index))
            .collect::<HashMap<_, _>>();
        let top = self.top_index(y, row_height);
        let nearest = self.rows[top..]
            .iter()
            .chain(self.rows[..top].iter().rev())
            .find_map(|row| positions.get(&Self::identity(row, &previous.detail.files)))?;
        Some(y + row_height * (top as f32 - *nearest as f32))
    }

    /// Keep the top surviving row in place as the staged/unstaged filter changes membership.
    pub(super) fn preserve_scroll(
        previous: &Review,
        review: &Review,
        filter: &str,
        scroll: &UniformListScrollHandle,
    ) {
        let old = previous.tree_rows.borrow();
        let Some(old) = old.as_ref().filter(|rows| rows.filter == filter) else {
            return;
        };
        let handle = &scroll.0.borrow().base_handle;
        let offset = handle.offset();
        if offset.y >= px(0.) {
            return;
        }
        let rows = Self::build(review, filter);
        let row_height = previous.tree_motion.borrow().row_height();
        if let Some(y) = old.nearest_scroll_y(previous, &rows, review, offset.y, row_height) {
            handle.set_offset(point(offset.x, y));
        }
        *review.tree_rows.borrow_mut() = Some(rows);
    }
}

impl GitPanel {
    pub(super) fn visible_tree_files(&self, review: &Review, window: &Window) -> Vec<usize> {
        if !self.layout.show_tree {
            return Vec::new();
        }
        let cache = review.tree_rows.borrow();
        let Some(rows) = cache.as_ref() else {
            return Vec::new();
        };
        let scroll = self.tree_scroll.0.borrow();
        let row_height = tree_motion::row_height(window);
        let first = rows.top_index(scroll.base_handle.offset().y, row_height);
        let count = (scroll.base_handle.bounds().size.height / row_height).ceil() as usize + 1;
        rows.rows
            .iter()
            .skip(first)
            .take(count)
            .filter_map(|row| match row {
                Row::File { ix, .. } => Some(*ix),
                Row::Folder { .. } | Row::Section { .. } => None,
            })
            .collect()
    }

    pub(super) fn set_tree_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        if filter == self.filter {
            return;
        }
        if let Some(review) = &self.review {
            review.tree_motion.borrow_mut().clear_row_reveal();
            let mut cached = review.tree_rows.borrow_mut();
            let old = cached
                .take()
                .filter(|rows| rows.filter == self.filter)
                .unwrap_or_else(|| TreeRows::build(review, &self.filter));
            let rows = TreeRows::build(review, &filter);
            let mut scroll = self.tree_scroll.0.borrow_mut();
            let offset = scroll.base_handle.offset();
            let row_height = review.tree_motion.borrow().row_height();
            if self.filter.is_empty() {
                self.tree_before_filter = old.scroll_anchor(review, offset.y, row_height);
            }
            let restored = if filter.is_empty() {
                self.tree_before_filter.take().and_then(|anchor| {
                    let index = rows.rows.iter().position(|row| {
                        TreeRows::identity(row, &review.detail.files)
                            == (anchor.kind, anchor.path.as_str())
                    })?;
                    Some(anchor.inset - row_height * index)
                })
            } else {
                None
            };
            let y = restored
                .or_else(|| old.nearest_scroll_y(review, &rows, review, offset.y, row_height))
                .unwrap_or_default();
            scroll.deferred_scroll_to_item = None;
            scroll
                .base_handle
                .set_offset(point(offset.x, y.min(px(0.))));
            *cached = Some(rows);
        }
        self.filter = filter;
        if self.only_matching {
            self.sync_documents(cx);
        }
        self.tree_followed_row = self.active_file(cx).and_then(|ix| {
            let review = self.review.as_ref()?;
            let cache = review.tree_rows.borrow();
            cache.as_ref()?.follow_identity(ix, review)
        });
        cx.notify();
    }

    pub(super) fn focus_vim_file_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_vim_file_tree_at(None, window, cx);
    }

    pub(super) fn focus_vim_file_tree_at(
        &mut self,
        path: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vim.return_focus = window.focused(cx);
        let active = self.active_file(cx);
        let Some(review) = &mut self.review else {
            return;
        };
        let selected = path
            .and_then(|path| review.by_path.get(path).copied())
            .or(active);
        self.vim.path = selected.map(|ix| review.detail.files[ix].path.clone());
        if let Some(path) = &self.vim.path {
            let directories = Arc::make_mut(&mut review.directories);
            let count = directories.len();
            directories.retain(|directory| !std::path::Path::new(path).starts_with(directory));
            if directories.len() != count {
                self.directories_changed(cx);
            }
        }
        self.tree_followed_row = None;
        if let Some(selected) = selected.filter(|selected| Some(*selected) != active)
            && let Some(review) = &self.review
        {
            let rows = TreeRows::build(review, &self.filter);
            if let Some(row) = rows.file_row(selected) {
                review
                    .tree_motion
                    .borrow_mut()
                    .reveal_row(row, &self.tree_scroll);
                self.tree_followed_row = active.and_then(|ix| rows.follow_identity(ix, review));
            }
        }
        self.set_tree_visible(true, cx);
        self.vim.focus.focus(window, cx);
        App::notify(cx, self.tree_pane.entity_id());
    }

    pub(super) fn vim_move_tree(
        &mut self,
        key: char,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(key, 'h' | 'j' | 'k' | 'l' | '-') {
            return false;
        }
        let Some(review) = &self.review else {
            return true;
        };
        let rows = TreeRows::build(review, &self.filter).rows;
        let path = |row: &Row| -> Option<String> {
            match row {
                Row::Section { .. } => None,
                Row::Folder { path, .. } => Some(path.clone()),
                Row::File { ix, .. } => Some(review.detail.files[*ix].path.clone()),
            }
        };
        let current = self.vim.path.as_ref().map(String::as_str).or_else(|| {
            self.active_file(cx)
                .map(|ix| review.detail.files[ix].path.as_str())
        });
        let Some(index) = rows
            .iter()
            .position(|row| path(row).as_deref() == current)
            .or_else(|| {
                rows.iter()
                    .position(|row| !matches!(row, Row::Section { .. }))
            })
        else {
            return true;
        };
        let depth = |row: &Row| match row {
            Row::Section { .. } => 0,
            Row::Folder { depth, .. } | Row::File { depth, .. } => *depth,
        };
        let row = &rows[index];
        let parent = || {
            (0..index)
                .rev()
                .find(|&i| !matches!(rows[i], Row::Section { .. }) && depth(&rows[i]) < depth(row))
        };
        let directory = match key {
            // Filtering keeps matching paths expanded.
            'h' if self.filter.is_empty() => {
                if matches!(row, Row::Folder { closed: false, .. }) {
                    Some(index)
                } else {
                    parent()
                }
            }
            'l' if matches!(row, Row::Folder { closed: true, .. }) => Some(index),
            _ => None,
        };
        if let Some(index) = directory {
            if let Some(path) = path(&rows[index]) {
                let directories = Arc::make_mut(&mut self.review.as_mut().unwrap().directories);
                if key == 'h' {
                    directories.insert(path.clone());
                } else {
                    directories.remove(&path);
                }
                self.directories_changed(cx);
                self.select_vim_tree_index(path, false, index, window, cx);
            }
            return true;
        }

        let target = match (key, row) {
            ('j', _) => (index + 1..rows.len()).find(|&i| !matches!(rows[i], Row::Section { .. })),
            ('k', _) => (0..index)
                .rev()
                .find(|&i| !matches!(rows[i], Row::Section { .. })),
            ('-', _) => parent(),
            ('l', Row::Folder { .. }) => (index + 1 < rows.len()
                && !matches!(rows[index + 1], Row::Section { .. })
                && depth(&rows[index + 1]) > depth(row))
            .then_some(index + 1),
            _ => None,
        };
        if let Some(index) = target
            && let Some(entry_path) = path(&rows[index])
        {
            let is_file = matches!(rows[index], Row::File { .. });
            self.select_vim_tree_index(entry_path, is_file, index, window, cx);
        }
        true
    }

    pub(super) fn vim_tree_half_page(&self) -> usize {
        let h = self.tree_scroll.0.borrow().base_handle.bounds().size.height;
        ((h / px(24.)) / 2.).max(1.) as usize
    }

    pub(super) fn vim_move_tree_edge(
        &mut self,
        end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(review) = &self.review else {
            return true;
        };
        let rows = TreeRows::build(review, &self.filter).rows;
        let index = if end {
            rows.iter()
                .rposition(|row| !matches!(row, Row::Section { .. }))
        } else {
            rows.iter()
                .position(|row| !matches!(row, Row::Section { .. }))
        };
        if let Some(index) = index {
            let (entry_path, is_file) = match &rows[index] {
                Row::Section { .. } => return true,
                Row::Folder { path, .. } => (path.clone(), false),
                Row::File { ix, .. } => (review.detail.files[*ix].path.clone(), true),
            };
            self.select_vim_tree_index(entry_path, is_file, index, window, cx);
        }
        true
    }

    pub(super) fn vim_move_tree_rows(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(review) = &self.review else {
            return true;
        };
        let rows = TreeRows::build(review, &self.filter).rows;
        if rows.is_empty() {
            return true;
        }
        let current = self.vim.path.as_deref().or_else(|| {
            self.active_file(cx)
                .map(|ix| review.detail.files[ix].path.as_str())
        });
        let index = rows
            .iter()
            .position(|row| {
                let row_path = match row {
                    Row::Section { .. } => return false,
                    Row::Folder { path, .. } => path.as_str(),
                    Row::File { ix, .. } => review.detail.files[*ix].path.as_str(),
                };
                Some(row_path) == current
            })
            .unwrap_or(0);
        let candidate = index
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        let next = if !matches!(rows[candidate], Row::Section { .. }) {
            Some(candidate)
        } else if delta >= 0 {
            (candidate + 1..rows.len())
                .find(|&i| !matches!(rows[i], Row::Section { .. }))
                .or_else(|| {
                    (0..candidate)
                        .rev()
                        .find(|&i| !matches!(rows[i], Row::Section { .. }))
                })
        } else {
            (0..candidate)
                .rev()
                .find(|&i| !matches!(rows[i], Row::Section { .. }))
                .or_else(|| {
                    (candidate + 1..rows.len()).find(|&i| !matches!(rows[i], Row::Section { .. }))
                })
        };
        let Some(next) = next else {
            return true;
        };
        let (entry_path, is_file) = match &rows[next] {
            Row::Section { .. } => return true,
            Row::Folder { path, .. } => (path.clone(), false),
            Row::File { ix, .. } => (review.detail.files[*ix].path.clone(), true),
        };
        self.select_vim_tree_index(entry_path, is_file, next, window, cx);
        true
    }

    fn select_vim_tree_index(
        &mut self,
        path: String,
        is_file: bool,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vim.blur.is_none() {
            self.vim.blur = Some(cx.on_blur(&self.vim.focus, window, |this, _, cx| {
                App::notify(cx, this.tree_pane.entity_id());
            }));
        }
        self.vim.path = Some(path.clone());
        if let Some(review) = &self.review {
            review
                .tree_motion
                .borrow_mut()
                .reveal_row(index, &self.tree_scroll);
        }
        if is_file {
            self.reveal_tree_file_with_focus(&path, false, window, cx);
        }
        App::notify(cx, self.tree_pane.entity_id());
        cx.notify();
    }

    pub(super) fn file_tree_toggle(&self, visible: bool, cx: &Context<Self>) -> Button {
        let (icon, label) = if visible {
            (IconName::PanelRightClose, t!("git.close_files_index"))
        } else {
            (IconName::PanelRight, t!("git.open_files_index"))
        };
        icon_control("git-toggle-files", icon, label, visible)
            .debug_selector(|| "git-toggle-files".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_tree_visible(!visible, cx);
            }))
    }

    pub(super) fn tree_panel(
        &mut self,
        width: Pixels,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let review = self.review.as_ref().unwrap();
        let active = self.active_file(cx);
        let (rows, position, matching_count, target) = {
            let mut cache = review.tree_rows.borrow_mut();
            if cache.as_ref().is_none_or(|rows| rows.filter != self.filter) {
                *cache = Some(TreeRows::build(review, &self.filter));
            }
            let cached = cache.as_ref().unwrap();
            (
                cached.rows.clone(),
                active
                    .and_then(|ix| cached.positions[ix])
                    .map_or_else(|| "–".into(), |ix| ix.to_string()),
                cached.matching_count,
                active.and_then(|ix| cached.follow_rows[ix]),
            )
        };
        let selected_identity =
            target.and_then(
                |row| match TreeRows::identity(&rows[row], &review.detail.files) {
                    (RowKind::Folder, path) => Some((true, path.to_owned())),
                    (RowKind::File, path) => Some((false, path.to_owned())),
                    (RowKind::Section, _) => None,
                },
            );
        let (frame, mut reveal_row) = {
            let mut motion = review.tree_motion.borrow_mut();
            let frame = motion.frame(
                &rows,
                |row| match row {
                    Row::Section { kind, .. } => MotionKey::Section(*kind),
                    Row::Folder { path, .. } => MotionKey::Folder(path.clone()),
                    Row::File { ix, .. } => MotionKey::File(*ix),
                },
                self.filter.is_empty(),
                window,
                cx,
            );
            let reveal_row = motion.row_to_reveal(&self.tree_scroll, frame.is_some());
            (frame, reveal_row)
        };
        // Reveal the target at its final height so expanding rows stay in view.
        if frame.is_none() && self.tree_followed_row != selected_identity {
            self.tree_followed_row.clone_from(&selected_identity);
            if reveal_row.is_none() {
                if target.is_some() {
                    self.tree_scroll.0.borrow_mut().deferred_scroll_to_item = None;
                    reveal_row = target;
                } else if active.is_none() && !rows.is_empty() {
                    self.tree_scroll.0.borrow_mut().deferred_scroll_to_item = None;
                    reveal_row = Some(0);
                }
            }
        }
        let row_height = tree_motion::row_height(window);
        let reveal_span = reveal_row.and_then(|row| match &frame {
            Some(frame) => frame.row_span(row),
            None => (row < rows.len()).then_some((row_height * row, row_height)),
        });
        let selected_row = target.and_then(|row| {
            let top = match &frame {
                Some(frame) => frame.row_top(row)?,
                None => row_height * row,
            };
            Some((row, top))
        });
        let highlighted = self
            .vim
            .path
            .as_ref()
            .filter(|_| self.vim_tree_keyboard_focused(window))
            .and_then(|path| {
                rows.iter()
                    .find_map(|row| match TreeRows::identity(row, &review.detail.files) {
                        (RowKind::Folder, row_path) if row_path == path => {
                            Some((true, path.clone()))
                        }
                        (RowKind::File, row_path) if row_path == path => {
                            Some((false, path.clone()))
                        }
                        _ => None,
                    })
            })
            .or(selected_identity);
        let total = review.detail.files.len();
        let count = rows.len();
        let content_height = frame
            .as_ref()
            .map_or(row_height * count, |frame| frame.height());
        let detail = review.detail.clone();
        let counts = review.counts.clone();
        let stats = review.stats.clone();
        let hunks = active
            .map(|ix| review.documents[ix].hunk_locations().collect::<Vec<_>>())
            .unwrap_or_default();
        let stage_allowed = detail.status.is_some() && self.current_worktree();
        let stage_busy = self.writes_busy(cx);
        let view = cx.weak_entity();
        let retry_view = view.clone();
        let workspace = self.workspace.clone();
        let active_subrepo = self.active_subrepo.clone();
        let repository = self.repository.clone();
        let mode = detail.comparison.worktree_mode().unwrap_or(Mode::All);
        let historical = detail.comparison.commit_target().is_some() || mode == Mode::Staged;
        let rows = frame.as_ref().map_or(rows, |frame| frame.rows.clone());
        let list = tree_motion::tree_list(
            cx.entity(),
            "git-changed-tree",
            count,
            &self.tree_scroll,
            false,
            frame,
            move |index, visual, cx| {
                let file_name_size = file_name_font_size(cx);
                let checkbox_size = px(file_name_size);
                let stage_slot_width = (checkbox_size + px(8.)).max(MIN_STAGE_SLOT_WIDTH);
                let stage_slot = stage_allowed.then_some(stage_slot_width);
                let stage_checkbox = |path: &str, files: &[usize], directory: bool| {
                    let stage = stage_paths(&detail, files, true, stage_allowed);
                    let unstage = stage_paths(&detail, files, false, stage_allowed);
                    let Some(state) = staging_state(&stage, &unstage) else {
                        return div()
                            .w(stage_slot_width)
                            .ml(STAGE_SLOT_MARGIN_LEFT)
                            .flex_shrink_0()
                            .into_any_element();
                    };
                    let staged = match mode {
                        Mode::All => state != StagingState::Staged,
                        Mode::Staged => false,
                        Mode::Unstaged => true,
                    };
                    let (action, paths) = if staged {
                        (git::FileAction::Stage, stage)
                    } else {
                        (git::FileAction::Unstage, unstage)
                    };
                    let ready = !paths.is_empty()
                        && workspace
                            .read_with(cx, |workspace, _| {
                                paths.iter().all(|path| {
                                    let ws_path = match &active_subrepo {
                                        Some(prefix) => prefix.join(path),
                                        None => PathBuf::from(path),
                                    };
                                    workspace.check_git_file(&ws_path, action).is_ok()
                                })
                            })
                            .unwrap_or(false);
                    let status = match state {
                        StagingState::Unstaged => t!("git.unstaged"),
                        StagingState::Mixed => t!("git.partially_staged"),
                        StagingState::Staged => t!("git.staged"),
                    };
                    let intent = if !ready {
                        t!("git.save_before_git")
                    } else if directory {
                        t!(
                            "git.stage_folder_tooltip",
                            action = action.label(),
                            count = paths.len()
                        )
                    } else {
                        action.label()
                    };
                    let tooltip = format!("{status} · {intent}");
                    let disabled = stage_busy || !ready || visual.exiting;
                    let tooltip_label = format!("{path} · {tooltip}");
                    let path = path.to_owned();
                    // The checkbox owns the full staging slot, including the space to its left.
                    let view = view.clone();
                    Checkbox::new(SharedString::from(format!("git-tree-stage:{path}")))
                        .debug_selector(move || format!("git-tree-stage:{path}"))
                        .w(stage_slot_width)
                        .ml(STAGE_SLOT_MARGIN_LEFT)
                        .h_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_end()
                        .pr(STAGE_SLOT_PADDING_RIGHT)
                        .accessibility_label(tooltip_label)
                        .tooltip(tooltip)
                        .text_size(checkbox_size)
                        .checked(state == StagingState::Staged)
                        .indeterminate(state == StagingState::Mixed)
                        .indicator_border_color(colors.control)
                        .keep_indicator_color_when_disabled(ready && (stage_busy || visual.exiting))
                        .tab_stop(!visual.exiting)
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            _ = view.update(cx, |panel, cx| {
                                panel.stage_files(paths.clone(), staged, window, cx);
                            });
                        })
                        .into_any_element()
                };
                let entry = &rows[index];
                let selected = !visual.exiting
                    && highlighted.as_ref().is_some_and(|(directory, path)| {
                        let expected = if *directory {
                            RowKind::Folder
                        } else {
                            RowKind::File
                        };
                        (expected, path.as_str()) == TreeRows::identity(entry, &detail.files)
                    });
                Some(match entry {
                    Row::Section { kind, count } => {
                        let (label, color, glyph) = match kind {
                            SectionKind::Conflicts => (
                                t!("conflict.unresolved_section", count = *count),
                                colors.warning,
                                Some(IconName::GitMergeConflict),
                            ),
                            SectionKind::Changes => (
                                t!("conflict.changes_section", count = *count),
                                colors.muted,
                                None,
                            ),
                        };
                        let id = format!("git-tree-section:{}", kind.key());
                        h_flex()
                            .id(SharedString::from(id.clone()))
                            .debug_selector(move || id)
                            .h(TREE_ROW_HEIGHT)
                            .w_full()
                            .px(px(9.))
                            .gap_1p5()
                            .items_center()
                            .text_size(GIT_BADGE_SIZE)
                            .font_semibold()
                            .text_color(color)
                            .when_some(glyph, |row, glyph| row.child(icon(glyph, color, 13.)))
                            .child(div().truncate().child(label))
                            .into_any_element()
                    }
                    Row::Folder {
                        path,
                        label,
                        depth,
                        closed,
                        files,
                    } => {
                        let view = view.clone();
                        let path = path.clone();
                        let directory = path.clone();
                        let menu_detail = detail.clone();
                        let files = files.clone();
                        let context_view = view.clone();
                        let system_workspace = workspace.clone();
                        let drag_repository = repository.clone();
                        let row = tree_row("folder", &path, *depth, colors, stage_slot, selected)
                            .child(icon(
                                if *closed {
                                    IconName::Folder
                                } else {
                                    IconName::FolderOpen
                                },
                                colors.accent,
                                15.,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_medium()
                                    .text_size(px(file_name_size))
                                    .child(label.clone()),
                            )
                            .child(baseline_aligned(
                                cx,
                                GIT_BADGE_SIZE.as_f32(),
                                file_name_size,
                                div()
                                    .flex_shrink_0()
                                    .text_size(GIT_BADGE_SIZE)
                                    .text_color(colors.muted)
                                    .child(files.len().to_string()),
                            ))
                            .when(stage_allowed, |row| {
                                row.child(stage_checkbox(&path, &files, true))
                            })
                            .on_click(move |_, window, cx| {
                                _ = view.update(cx, |this, cx| {
                                    if this.vim_tree_keyboard_focused(window) {
                                        this.vim.path = Some(path.clone());
                                    }
                                    if let Some(review) = &mut this.review {
                                        let directories = Arc::make_mut(&mut review.directories);
                                        if !directories.remove(&path) {
                                            directories.insert(path.clone());
                                        }
                                        this.directories_changed(cx);
                                    }
                                });
                            });
                        super::super::tree_transfer::tree_path_drag_source(
                            row,
                            PathBuf::from(&directory),
                            true,
                            &drag_repository,
                        )
                        .context_menu(move |mut menu, _, cx| {
                            menu = append_reveal_in_workspace_item(
                                menu,
                                &directory,
                                true,
                                &files,
                                &context_view,
                                &system_workspace,
                                cx,
                            );
                            menu = append_system_menu(
                                menu,
                                Path::new(&directory),
                                true,
                                historical,
                                &system_workspace,
                                cx,
                            );
                            let path = directory.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("git.copy_directory"))
                                    .icon(IconName::Link2)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            path.clone(),
                                        ));
                                    }),
                            );
                            let agent_workspace = system_workspace.clone();
                            let mut agent_path = directory.clone();
                            if !agent_path.is_empty() && !agent_path.ends_with('/') {
                                agent_path.push('/');
                            }
                            menu = menu.item(
                                PopupMenuItem::new(t!("agent.add_to_agent"))
                                    .icon(IconName::Bot)
                                    .on_click(move |_, window, cx| {
                                        _ = agent_workspace.update(cx, |ws, cx| {
                                            ws.attach_path_to_agent(
                                                Path::new(&agent_path),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            let mut worktree_items = Vec::new();
                            for (staged, label) in [
                                (true, t!("git.stage_directory")),
                                (false, t!("git.unstage_directory")),
                            ] {
                                let paths =
                                    stage_paths(&menu_detail, &files, staged, stage_allowed);
                                if !paths.is_empty() {
                                    let view = context_view.clone();
                                    worktree_items.push(
                                        PopupMenuItem::new(label)
                                            .icon(if staged {
                                                IconName::Plus
                                            } else {
                                                IconName::Minus
                                            })
                                            .disabled(stage_busy)
                                            .on_click(move |_, window, cx| {
                                                _ = view.update(cx, |this, cx| {
                                                    this.stage_files(
                                                        paths.clone(),
                                                        staged,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }),
                                    );
                                }
                            }
                            worktree_items.extend(worktree_restore_items(
                                &context_view,
                                &menu_detail,
                                &files,
                                &directory,
                                true,
                                cx,
                            ));
                            if !worktree_items.is_empty() {
                                menu = menu.separator();
                                for item in worktree_items {
                                    menu = menu.item(item);
                                }
                            }
                            menu
                        })
                        .into_any_element()
                    }
                    Row::File { ix, depth } => {
                        let ix = *ix;
                        let file = &detail.files[ix];
                        let stat = change_stat(&stats, file);
                        let path = file.path.clone();
                        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                        let conflict_dir = file
                            .conflict()
                            .then(|| path.rsplit_once('/').map(|(dir, _)| dir.to_owned()))
                            .flatten();
                        let conflict_hunks = file
                            .conflict()
                            .then(|| {
                                workspace
                                    .read_with(cx, |ws, _| {
                                        let rel = Path::new(&path);
                                        if let Some(open) =
                                            ws.files.get(rel).filter(|f| f.conflict.active)
                                        {
                                            return Some(open.conflict.unresolved_marker_count());
                                        }
                                        if let Some(data) = ws.conflict_data.get(rel)
                                            && let Some(text) = data.disk_text.as_deref()
                                            && text.len() <= 512 * 1024
                                        {
                                            let parse = git::parse_conflicts_in_text(text);
                                            return Some(
                                                parse.conflicts.len()
                                                    + parse.malformed_marker_lines.len(),
                                            );
                                        }
                                        None
                                    })
                                    .ok()
                                    .flatten()
                            })
                            .flatten();
                        let select_view = view.clone();
                        let select_path = path.clone();
                        let menu_view = view.clone();
                        let menu_detail = detail.clone();
                        let system_workspace = workspace.clone();
                        let stage = stage_paths(&detail, &[ix], true, stage_allowed);
                        let unstage = stage_paths(&detail, &[ix], false, stage_allowed);
                        let row_stage_slot = stage_slot.filter(|_| !file.conflict());
                        let drag_repository = repository.clone();
                        let row = tree_row("file", &path, *depth, colors, row_stage_slot, selected)
                            .child(status_badge(file, colors, file_name_size, cx))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .items_baseline()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(file_name_size))
                                            .child(name),
                                    )
                                    .when_some(conflict_dir, |row, dir| {
                                        row.child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(GIT_BADGE_SIZE)
                                                .text_color(colors.muted)
                                                .child(dir),
                                        )
                                    }),
                            )
                            .when_some(conflict_hunks, |row, hunks| {
                                if hunks == 0 {
                                    row.child(icon(IconName::CircleCheck, cx.theme().success, 12.))
                                } else {
                                    row.child(
                                        baseline_aligned(
                                            cx,
                                            GIT_BADGE_SIZE.as_f32(),
                                            file_name_size,
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(colors.warning.opacity(0.14))
                                                .text_size(GIT_BADGE_SIZE)
                                                .font_medium()
                                                .text_color(colors.warning)
                                                .child(hunks.to_string()),
                                        )
                                        .debug_selector(
                                            || format!("git-tree-conflict-hunks:{path}"),
                                        ),
                                    )
                                }
                            })
                            .when_some(counts.get(&ix).copied().or(stat.counts), |row, counts| {
                                row.child(
                                    baseline_aligned(
                                        cx,
                                        GIT_BADGE_SIZE.as_f32(),
                                        file_name_size,
                                        diff_counts(counts, GIT_BADGE_SIZE, cx),
                                    )
                                    .debug_selector(|| format!("git-tree-counts:{path}")),
                                )
                            })
                            .when(stat.binary, |row| {
                                row.child(div().text_color(colors.muted).child("bin"))
                            })
                            .when(stage_allowed && !file.conflict(), |row| {
                                row.child(stage_checkbox(&path, &[ix], false))
                            })
                            .on_click(move |_, window, cx| {
                                _ = select_view.update(cx, |this, cx| {
                                    if this.vim_tree_keyboard_focused(window) {
                                        this.vim.path = Some(select_path.clone());
                                    }
                                    if let Some(review) = &this.review {
                                        review.tree_motion.borrow_mut().clear_row_reveal();
                                    }
                                    // The clicked row is already visible in the tree.
                                    this.tree_followed_row = Some((false, select_path.clone()));
                                    this.reveal_tree_file(&select_path, window, cx)
                                });
                            });
                        super::super::tree_transfer::tree_path_drag_source(
                            row,
                            PathBuf::from(&path),
                            false,
                            &drag_repository,
                        )
                        .context_menu(move |mut menu, window, cx| {
                            let can_open = menu_view
                                .read_with(cx, |panel, _| {
                                    panel.openable_review_file(&path).is_some()
                                })
                                .unwrap_or(false);
                            let view = menu_view.clone();
                            let editor_path = path.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("git.open_in_editor"))
                                    .icon(IconName::FileInput)
                                    .disabled(!can_open)
                                    .on_click(move |_, window, cx| {
                                        _ = view.update(cx, |panel, cx| {
                                            panel.open_diff_file_in_editor(
                                                &editor_path,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            if can_open && crate::docs::is_markdown(std::path::Path::new(&path)) {
                                let view = menu_view.clone();
                                let docs_path = path.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(t!("tabs.open_in_docs"))
                                        .icon(IconName::BookOpen)
                                        .on_click(move |_, window, cx| {
                                            _ = view.update(cx, |panel, cx| {
                                                panel.open_diff_markdown(&docs_path, window, cx);
                                            });
                                        }),
                                );
                            }
                            menu = append_reveal_in_workspace_item(
                                menu,
                                &path,
                                false,
                                &[],
                                &menu_view,
                                &system_workspace,
                                cx,
                            );
                            menu = append_system_menu(
                                menu,
                                Path::new(&path),
                                false,
                                historical,
                                &system_workspace,
                                cx,
                            );
                            let copy_path = path.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("git.copy_file_path"))
                                    .icon(IconName::Link2)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_path.clone(),
                                        ));
                                    }),
                            );
                            let agent_workspace = system_workspace.clone();
                            let agent_path = path.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t!("agent.add_to_agent"))
                                    .icon(IconName::Bot)
                                    .on_click(move |_, window, cx| {
                                        _ = agent_workspace.update(cx, |ws, cx| {
                                            ws.attach_path_to_agent(
                                                Path::new(&agent_path),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            let mut worktree_items = Vec::new();
                            for (paths, staged, label) in [
                                (&stage, true, t!("git.stage_file")),
                                (&unstage, false, t!("git.unstage")),
                            ] {
                                if !paths.is_empty() {
                                    let view = menu_view.clone();
                                    let paths = paths.clone();
                                    worktree_items.push(
                                        PopupMenuItem::new(label)
                                            .icon(if staged {
                                                IconName::Plus
                                            } else {
                                                IconName::Minus
                                            })
                                            .disabled(stage_busy)
                                            .on_click(move |_, window, cx| {
                                                _ = view.update(cx, |this, cx| {
                                                    this.stage_files(
                                                        paths.clone(),
                                                        staged,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }),
                                    );
                                }
                            }
                            if let Ok(Some(target)) = menu_view.read_with(cx, |panel, _| {
                                let file = menu_detail.files.get(ix)?;
                                if !file.submodule() {
                                    return None;
                                }
                                let ws_path = panel.workspace_path(&file.path);
                                panel.has_subrepo(&ws_path).then_some(ws_path)
                            }) {
                                let open_view = menu_view.clone();
                                menu = menu.separator().item(
                                    PopupMenuItem::new(t!("git.open_subrepo"))
                                        .icon(IconName::FolderGit2)
                                        .on_click(move |_, window, cx| {
                                            _ = open_view.update(cx, |panel, cx| {
                                                panel.select_subrepo(
                                                    Some(target.clone()),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                            worktree_items.extend(worktree_restore_items(
                                &menu_view,
                                &menu_detail,
                                &[ix],
                                &path,
                                false,
                                cx,
                            ));
                            let revision_items =
                                revision_restore_items(&menu_view, &menu_detail, ix, cx);
                            let has_worktree_items = !worktree_items.is_empty();
                            if has_worktree_items {
                                menu = menu.separator();
                                for item in worktree_items {
                                    menu = menu.item(item);
                                }
                            }
                            append_revision_restore_submenu(
                                menu,
                                revision_items,
                                !has_worktree_items,
                                window,
                                cx,
                            )
                        })
                        .into_any_element()
                    }
                })
            },
        );

        v_flex()
            .id("git-file-index")
            .track_focus(&self.vim.focus)
            .relative()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .child(
                        h_flex()
                            .debug_selector(|| "git-tree-toolbar".into())
                            .h(super::GIT_TOOLBAR_HEIGHT)
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_semibold()
                                    .text_size(pane_title_size(cx))
                                    .truncate()
                                    .child(t!("git.files_index")),
                            )
                            .child(baseline_aligned(
                                cx,
                                GIT_TEXT_SIZE.as_f32(),
                                pane_title_size(cx).as_f32(),
                                div()
                                    .text_size(GIT_TEXT_SIZE)
                                    .text_color(colors.muted)
                                    .child(format!("{position}/{}", matching_count)),
                            ))
                            .child(
                                icon_control(
                                    "git-tree-options",
                                    IconName::Ellipsis,
                                    t!("git.filter_and_collapse"),
                                    self.only_matching,
                                )
                                .dropdown_menu({
                                    let view = cx.weak_entity();
                                    let only_matching = self.only_matching;
                                    move |menu, _, _| {
                                        let toggle = view.clone();
                                        let collapse = view.clone();
                                        let expand = view.clone();
                                        let fold = view.clone();
                                        let unfold = view.clone();
                                        menu.check_side(gpui_component::Side::Right)
                                            .item(
                                                PopupMenuItem::new(t!("git.show_matching_files"))
                                                    .icon(IconName::ListFilter)
                                                    .checked(only_matching)
                                                    .on_click(move |_, _, cx| {
                                                        _ = toggle.update(cx, |this, cx| {
                                                            this.only_matching =
                                                                !this.only_matching;
                                                            this.sync_documents(cx);
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .separator()
                                            .item(
                                                PopupMenuItem::new(t!("git.collapse_directories"))
                                                    .icon(IconName::ChevronsDownUp)
                                                    .on_click(move |_, _, cx| {
                                                        _ = collapse.update(cx, |this, cx| {
                                                            this.set_directories(true, cx)
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new(t!("git.expand_directories"))
                                                    .icon(IconName::ChevronsUpDown)
                                                    .on_click(move |_, _, cx| {
                                                        _ = expand.update(cx, |this, cx| {
                                                            this.set_directories(false, cx)
                                                        });
                                                    }),
                                            )
                                            .separator()
                                            .item(
                                                PopupMenuItem::new(t!("git.collapse_diffs"))
                                                    .icon(IconName::FoldVertical)
                                                    .on_click(move |_, _, cx| {
                                                        _ = fold.update(cx, |this, cx| {
                                                            this.set_files_collapsed(true, cx)
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new(t!("git.expand_diffs"))
                                                    .icon(IconName::UnfoldVertical)
                                                    .on_click(move |_, _, cx| {
                                                        _ = unfold.update(cx, |this, cx| {
                                                            this.set_files_collapsed(false, cx)
                                                        });
                                                    }),
                                            )
                                    }
                                }),
                            )
                            .child(self.file_tree_toggle(true, cx)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "git-file-filter".into())
                            .child(search_input(
                                &self.filter_input,
                                "git-file-filter",
                                window,
                                cx,
                            )),
                    )
                    .when(matching_count != total, |row| {
                        row.child(
                            div()
                                .text_size(GIT_TEXT_SIZE)
                                .text_color(colors.muted)
                                .child(
                                    t!(
                                        "git.file_filter_count",
                                        matched = matching_count,
                                        total = total
                                    )
                                    .into_owned(),
                                ),
                        )
                    }),
            )
            .when(count == 0, |panel| {
                panel.child(message(
                    if total == 0 {
                        t!("git.no_changed_files")
                    } else {
                        t!("git.no_matching_files")
                    },
                    colors.muted,
                ))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(count > 0, |panel| {
                        panel
                            .when(reveal_span.is_some() || selected_row.is_some(), |panel| {
                                let scroll = self.tree_scroll.clone();
                                let retry_view = retry_view.clone();
                                panel.child(
                                    canvas(
                                        move |bounds, window, cx| {
                                            let handle = scroll.0.borrow().base_handle.clone();
                                            if let Some((top, row_size)) = reveal_span {
                                                let height = bounds.size.height;
                                                if height <= px(0.) {
                                                    let retry_view = retry_view.clone();
                                                    window.defer(cx, move |_, cx| {
                                                        _ = retry_view.update(cx, |this, cx| {
                                                            this.tree_followed_row = None;
                                                            App::notify(
                                                                cx,
                                                                this.tree_pane.entity_id(),
                                                            );
                                                        });
                                                    });
                                                    return;
                                                }
                                                let context = row_height * 2.;
                                                scroll_row_with_context(
                                                    &handle,
                                                    top..top + row_size,
                                                    height,
                                                    (content_height - height).max(px(0.)),
                                                    px(0.),
                                                    (context, context),
                                                );
                                                return;
                                            }
                                            let Some((row, row_top)) = selected_row else {
                                                return;
                                            };
                                            let top = row_top + handle.offset().y;
                                            let bottom = top + row_height;
                                            // Keep the selected row visible if the tree shrinks.
                                            if top >= px(0.)
                                                && bottom <= handle.bounds().size.height
                                                && bottom > bounds.size.height
                                            {
                                                scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                                            }
                                        },
                                        |_, _, _, _| (),
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                            })
                            .child(list)
                            .child(
                                div().absolute().inset_0().child(
                                    crate::workspace::pane_scrollbar(&self.tree_scroll)
                                        .id("git-tree-scroll")
                                        .viewport_from_layout(),
                                ),
                            )
                    }),
            )
            .when(count > 0, |panel| {
                let has_hunks = !hunks.is_empty();
                panel.child(
                    Collapsible::new()
                        .motion_id("git-hunk-list-reveal")
                        .open(self.layout.show_hunks)
                        .when(!has_hunks && !self.layout.show_hunks, |footer| {
                            footer.invisible()
                        })
                        .w_full()
                        .max_h(HUNK_PANEL_MAX_HEIGHT)
                        .min_h_0()
                        .border_t_1()
                        .border_color(colors.border)
                        .px_2()
                        .py_1()
                        .child(
                            quiet_button("git-toggle-hunks")
                                .small()
                                .w_full()
                                .disabled(!has_hunks && !self.layout.show_hunks)
                                .icon(if self.layout.show_hunks {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .label(
                                    t!("git.current_file_hunks", hunks = hunk_count(hunks.len()))
                                        .into_owned(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.layout.show_hunks = !this.layout.show_hunks;
                                    cx.notify();
                                })),
                        )
                        .content(
                            v_flex()
                                .id("git-hunk-list")
                                .w_full()
                                .min_h_0()
                                // Patch loading and file changes share the same open height.
                                .h((HUNK_PANEL_MAX_HEIGHT - window.rem_size() * 2. - px(1.))
                                    .max(px(0.)))
                                .overflow_y_scroll()
                                .when(!self.layout.show_hunks, |list| {
                                    list.block_mouse_except_scroll()
                                })
                                .children(hunks.into_iter().enumerate().map(
                                    |(ix, (label, position))| {
                                        h_flex()
                                            .id(("git-hunk", ix))
                                            .min_h(px(26.))
                                            .px_2()
                                            .gap_1()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .hover(|row| row.bg(colors.hover))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(GIT_TEXT_SIZE)
                                                    .text_color(colors.muted)
                                                    .child(label),
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.layout.show_hunks {
                                                    this.jump_to_line(position.clone(), window, cx);
                                                }
                                            }))
                                    },
                                )),
                        ),
                )
            })
            .child(panel_resize(
                "git-resize-tree",
                HandleEdge::Leading,
                super::GIT_TOOLBAR_HEIGHT,
            ))
            .child(super::pane_edge(
                HandleEdge::Leading,
                super::GIT_TOOLBAR_HEIGHT,
                cx.theme().mode,
            ))
    }

    fn set_directories(&mut self, closed: bool, cx: &mut Context<Self>) {
        let Some(review) = &mut self.review else {
            return;
        };
        let directories = Arc::make_mut(&mut review.directories);
        if closed {
            let matching = (0..review.detail.files.len()).collect::<Vec<_>>();
            let root = Directory::from_files(&review.detail.files, &matching);
            let mut rows = Vec::new();
            root.rows("", 0, &BTreeSet::new(), true, &matching, &mut rows);
            directories.extend(rows.into_iter().filter_map(|row| match row {
                Row::Folder { path, .. } => Some(path),
                Row::File { .. } | Row::Section { .. } => None,
            }));
        } else {
            directories.clear();
        }
        self.directories_changed(cx);
    }

    fn directories_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.review {
            review.tree_rows.get_mut().take();
            review.tree_motion.get_mut().start();
            if review.is_uncommitted() {
                self.worktree_directories.clone_from(&review.directories);
            }
            cx.notify();
        }
    }
}

fn append_reveal_in_workspace_item(
    menu: gpui_component::menu::PopupMenu,
    path: &str,
    directory: bool,
    files: &[usize],
    panel: &WeakEntity<GitPanel>,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> gpui_component::menu::PopupMenu {
    let can_reveal = workspace
        .read_with(cx, |ws, _| {
            let Some(repo) = ws
                .repository
                .as_ref()
                .filter(|_| !ws.standalone_state.standalone)
            else {
                return false;
            };
            let rel = Path::new(path);
            if rel.as_os_str().is_empty() || rel.is_absolute() {
                return false;
            }
            if repo.ssh.is_none() {
                let target = repo.root.join(rel);
                if directory {
                    target.is_dir()
                } else {
                    target.is_file()
                }
            } else if directory {
                ws.tree_snapshot()
                    .is_some_and(|snapshot| snapshot.children.contains_key(rel))
                    || panel
                        .read_with(cx, |panel, _| {
                            panel.review.as_ref().is_some_and(|review| {
                                files
                                    .iter()
                                    .any(|&ix| review.openable.get(ix).copied().unwrap_or(false))
                            })
                        })
                        .unwrap_or(false)
            } else {
                panel
                    .read_with(cx, |panel, _| panel.openable_review_file(path).is_some())
                    .unwrap_or(false)
            }
        })
        .unwrap_or(false);
    let reveal_workspace = workspace.clone();
    let reveal_path = PathBuf::from(path);
    menu.item(
        PopupMenuItem::new(t!("docs.reveal_in_workspace"))
            .icon(IconName::CircleDot)
            .disabled(!can_reveal)
            .on_click(move |_, window, cx| {
                _ = reveal_workspace.update(cx, |ws, cx| {
                    ws.reveal_in_file_tree(
                        reveal_path.clone(),
                        directory,
                        directory,
                        true,
                        window,
                        cx,
                    );
                });
            }),
    )
}

fn append_system_menu(
    menu: gpui_component::menu::PopupMenu,
    path: &Path,
    directory: bool,
    historical: bool,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> gpui_component::menu::PopupMenu {
    if let Some(workspace) = workspace.upgrade() {
        workspace
            .read(cx)
            .system_tree_menu(menu, path, directory, true, historical)
    } else {
        menu
    }
}

fn tree_row(
    kind: &str,
    path: &str,
    depth: usize,
    colors: Palette,
    stage_slot_width: Option<Pixels>,
    selected: bool,
) -> Stateful<Div> {
    let id = format!("git-tree-row:{kind}:{path}");
    // The indicator and the historical diff counts share the same visual edge.
    let right_padding = if stage_slot_width.is_some() {
        TREE_ROW_RIGHT_PADDING - STAGE_SLOT_PADDING_RIGHT
    } else {
        TREE_ROW_RIGHT_PADDING
    };
    h_flex()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .h(TREE_ROW_HEIGHT)
        .w_full()
        .gap_1()
        .pl(px(9. + depth.min(14) as f32 * 12.))
        .pr(right_padding)
        .cursor_pointer()
        .text_size(GIT_TEXT_SIZE)
        .map(|row| match stage_slot_width {
            None => row.hover(|row| row.bg(colors.hover)),
            Some(width) => {
                // The row keeps its hover feedback outside the staging hit area.
                // The background spans the row, but its hover region ends at the slot.
                let trailing = width + right_padding;
                row.relative().child(
                    div()
                        .absolute()
                        .inset_0()
                        .right(trailing)
                        .group(ROW_HOVER_GROUP)
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .right(-trailing)
                                .group_hover(ROW_HOVER_GROUP, |style| style.bg(colors.hover)),
                        ),
                )
            }
        })
        .when(selected, |row| {
            row.bg(colors.accent.opacity(0.13))
                .text_color(colors.accent)
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StagingState {
    Unstaged,
    Mixed,
    Staged,
}

fn staging_state(stage: &[String], unstage: &[String]) -> Option<StagingState> {
    match (stage.is_empty(), unstage.is_empty()) {
        (false, true) => Some(StagingState::Unstaged),
        (false, false) => Some(StagingState::Mixed),
        (true, false) => Some(StagingState::Staged),
        (true, true) => None,
    }
}

fn stage_paths(detail: &Changes, files: &[usize], staged: bool, allowed: bool) -> Vec<String> {
    if !allowed {
        return Vec::new();
    }
    files
        .iter()
        .filter_map(|&ix| {
            let file = &detail.files[ix];
            let state = file.worktree.as_ref()?;
            (!state.conflict
                && if staged {
                    state.untracked || state.unstaged
                } else {
                    state.staged
                })
            .then(|| file.path.clone())
        })
        .collect()
}

pub(super) fn worktree_restore_items(
    owner: &WeakEntity<GitPanel>,
    detail: &Changes,
    files: &[usize],
    path: &str,
    directory: bool,
    cx: &App,
) -> Vec<PopupMenuItem> {
    if !matches!(
        detail.comparison.worktree_mode(),
        Some(Mode::All | Mode::Unstaged)
    ) {
        return Vec::new();
    }
    owner
        .read_with(cx, |panel, cx| {
            if !panel.current_worktree() || !panel.backend.supports_git_operations() {
                return Vec::new();
            }
            let resolutions = files.iter().filter_map(|&ix| {
                let file = &detail.files[ix];
                panel.stage_resolution_item(&file.path, owner, cx)
            });
            let (untracked, tracked): (Vec<_>, Vec<_>) = files
                .iter()
                .filter_map(|&ix| {
                    let file = &detail.files[ix];
                    let status = file.worktree.as_ref()?;
                    // An intent-to-add file has no staged contents to restore.
                    (!file.submodule()
                        && (status.untracked || status.code != 'A')
                        && git::FileAction::Restore.available(status))
                    .then(|| {
                        (
                            file.path.clone(),
                            status.clone(),
                            !matches(file, &panel.filter),
                        )
                    })
                })
                .partition(|(_, status, _)| status.untracked);
            let busy = panel.writes_busy(cx);
            let restore_label = if directory {
                t!("git.restore_directory")
            } else {
                t!("git.restore_file")
            };
            resolutions
                .chain(
                    [
                        (untracked, t!("git.discard_changes"), IconName::Trash),
                        (tracked, restore_label, IconName::RotateCcw),
                    ]
                    .into_iter()
                    .filter(|(targets, _, _)| !targets.is_empty())
                    .map(|(targets, label, icon)| {
                        let path = path.to_owned();
                        let owner = owner.clone();
                        PopupMenuItem::new(format!("{label}…"))
                            .icon(icon)
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                _ = owner.update(cx, |panel, cx| {
                                    panel.prepare_worktree_restore(
                                        path.clone(),
                                        targets.clone(),
                                        directory,
                                        window,
                                        cx,
                                    );
                                });
                            })
                    }),
                )
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn append_revision_restore_submenu(
    menu: PopupMenu,
    items: Vec<PopupMenuItem>,
    separate: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if items.is_empty() {
        return menu;
    }
    let menu = if separate { menu.separator() } else { menu };
    append_submenu(
        menu,
        IconName::RotateCcw,
        t!("git.restore_file_menu"),
        items,
        window,
        cx,
    )
}

pub(super) fn revision_restore_items(
    owner: &WeakEntity<GitPanel>,
    detail: &Changes,
    ix: usize,
    cx: &App,
) -> Vec<PopupMenuItem> {
    if matches!(
        detail.comparison,
        Comparison::Worktree { .. } | Comparison::Stash { .. }
    ) {
        return Vec::new();
    }
    let Some(file) = detail.files.get(ix) else {
        return Vec::new();
    };
    if file.submodule() {
        return Vec::new();
    }
    owner
        .read_with(cx, |panel, cx| {
            if !panel.backend.supports_reflog_and_history_tools() {
                return Vec::new();
            }
            let busy = panel.writes_busy(cx);
            let mut items = Vec::new();
            if file.code != 'D'
                && let Some(revision) = detail.comparison.commit_target()
            {
                let owner = owner.clone();
                let revision = revision.to_owned();
                let source_path = file.path.clone();
                let target_path = file.path.clone();
                items.push(
                    PopupMenuItem::new(t!("git.restore_this_version"))
                        .icon(IconName::RotateCcw)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            _ = owner.update(cx, |panel, cx| {
                                panel.confirm_restore_file_from_revision(
                                    revision.clone(),
                                    source_path.clone(),
                                    target_path.clone(),
                                    false,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            if file.code != 'A' && !detail.base.is_empty() && !git::is_empty_tree(&detail.base) {
                let owner = owner.clone();
                let revision = detail.base.clone();
                let source_path = file.old_path.as_deref().unwrap_or(&file.path).to_owned();
                let target_path = file.path.clone();
                items.push(
                    PopupMenuItem::new(t!("git.restore_before_version"))
                        .icon(IconName::RotateCcwClock)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            _ = owner.update(cx, |panel, cx| {
                                panel.confirm_restore_file_from_revision(
                                    revision.clone(),
                                    source_path.clone(),
                                    target_path.clone(),
                                    false,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            items
        })
        .unwrap_or_default()
}
