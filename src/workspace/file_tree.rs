use std::{cell::RefCell, io::Write, rc::Weak};

use gpui_component::{
    input::{Input, InputState},
    menu::{ContextMenuExt, PopupMenu},
};

use super::*;
use crate::repository::files::{CopyTarget, EntryVersion, FileOperation, valid_name};

const TREE_GUTTER: f32 = 15.;
const TREE_INDENT: f32 = 14.;
const MAX_TREE_DEPTH: usize = u16::BITS as usize;
pub(super) const TREE_ICON_SIZE: f32 = 15.;
pub(super) const TREE_LABEL_GAP: Pixels = px(5.);
pub(super) const TREE_END_PADDING: Pixels = px(8.);
const SIDE_BUTTON_SCROLL_STEP: Pixels = px(24.);
const HORIZONTAL_WHEEL_SCALE: f32 = 1. / 4.;

pub(super) fn tree_indent(depth: usize) -> Pixels {
    px(TREE_GUTTER + TREE_INDENT * depth.min(MAX_TREE_DEPTH) as f32)
}

pub(super) fn tree_row(
    id: String,
    row: &TreeRow,
    selected: bool,
    colors: Palette,
) -> Stateful<Div> {
    tree_row_base(id, row.depth, row.guides, colors.muted)
        .hover(|style| style.bg(colors.hover))
        .when(selected, |row| {
            row.bg(colors.accent.opacity(0.15))
                .text_color(colors.accent)
                .font_semibold()
        })
}

pub(super) fn tree_row_base(
    id: String,
    depth: usize,
    guides: TreeGuides,
    guide_color: Hsla,
) -> Stateful<Div> {
    h_flex()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id.clone())
        .relative()
        .h(tree_motion::ROW_HEIGHT)
        .w_full()
        .gap(TREE_LABEL_GAP)
        .pl(tree_indent(depth))
        .pr(TREE_END_PADDING)
        .children(guides.element(guide_color))
}

pub(super) fn directory_icon_color(row: &TreeRow, selected: bool, colors: Palette) -> Hsla {
    if selected {
        colors.accent
    } else if row.dimmed {
        colors.muted
    } else {
        colors.ink.blend(colors.muted.opacity(0.25))
    }
}

#[derive(Default)]
pub(super) struct TreeHorizontalScroll {
    pub(super) handle: ScrollHandle,
    measured: RefCell<Option<TreeWidth>>,
}

struct TreeWidth {
    rows: Weak<Vec<TreeRow>>,
    titles_version: Option<u64>,
    font: Font,
    font_size: Pixels,
    width: Pixels,
}

impl TreeHorizontalScroll {
    pub(super) fn content_width(
        &self,
        rows: &Rc<Vec<TreeRow>>,
        titles: Option<(&HashMap<PathBuf, Option<SharedString>>, u64)>,
        window: &Window,
        cx: &App,
    ) -> Pixels {
        let theme = cx.theme();
        let mut font = font(theme.font_family.clone());
        font.fallbacks = theme.font_fallbacks.clone();
        let font_size = px(file_name_font_size(cx));
        let rows_key = Rc::downgrade(rows);
        let titles_version = titles.map(|(_, version)| version);
        let mut measured = self.measured.borrow_mut();
        if let Some(cached) = measured.as_ref()
            && cached.rows.ptr_eq(&rows_key)
            && cached.titles_version == titles_version
            && cached.font == font
            && cached.font_size == font_size
        {
            return cached.width;
        }

        let text_system = window.text_system();
        let mut run = TextStyle::default().to_run(0);
        run.font = font.clone();
        let width = rows
            .iter()
            .map(|row| {
                let name = file_name(&row.entry.path);
                let label = if row.entry.directory && row.depth > 0 {
                    // The first sticky row may include a marker for omitted ancestors.
                    std::borrow::Cow::Owned(format!("…/{name}"))
                } else if row.entry.is_openable_file()
                    && let Some((map, _)) = titles
                    && let Some(title) = map.get(&row.entry.path).and_then(|t| t.as_deref())
                {
                    std::borrow::Cow::Borrowed(title)
                } else {
                    std::borrow::Cow::Borrowed(name)
                };
                run.len = label.len();
                run.font.weight = FontWeight::NORMAL;
                let regular = text_system.layout_line(&label, font_size, &[run.clone()], None);
                run.font.weight = FontWeight::SEMIBOLD;
                let selected = text_system.layout_line(&label, font_size, &[run.clone()], None);
                tree_indent(row.depth)
                    + px(TREE_ICON_SIZE)
                    + TREE_LABEL_GAP
                    + regular.width.max(selected.width).ceil()
                    + TREE_END_PADDING
            })
            .max()
            .unwrap_or(px(0.));
        *measured = Some(TreeWidth {
            rows: rows_key,
            titles_version,
            font,
            font_size,
            width,
        });
        width
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct TreeGuides {
    full: u16,
    half: u16,
}

impl TreeGuides {
    pub(super) fn new(ancestors: u16, depth: usize, last: bool) -> Self {
        let branch = match depth {
            1..=MAX_TREE_DEPTH => 1 << (depth - 1),
            _ => 0,
        };
        if last {
            Self {
                full: ancestors,
                half: branch,
            }
        } else {
            Self {
                full: ancestors | branch,
                half: 0,
            }
        }
    }

    pub(super) fn continuing(self) -> u16 {
        self.full
    }

    pub(super) fn element(self, color: Hsla) -> Option<impl IntoElement> {
        (self.full | self.half != 0).then(|| {
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    for level in 0..MAX_TREE_DEPTH {
                        let bit = 1 << level;
                        if (self.full | self.half) & bit == 0 {
                            continue;
                        }
                        let height = if self.half & bit != 0 {
                            bounds.size.height / 2.
                        } else {
                            bounds.size.height
                        };
                        let x = bounds.left() + px(TREE_GUTTER + TREE_INDENT * level as f32 + 7.);
                        let mut y = px(0.);
                        while y < height {
                            let dash = Bounds::new(
                                point(x, bounds.top() + y),
                                size(px(1.), px(2.).min(height - y)),
                            );
                            window.paint_quad(fill(dash, color.opacity(0.35)));
                            y += px(4.);
                        }
                    }
                },
            )
            .absolute()
            .inset_0()
        })
    }
}

pub(super) struct TreeEdit {
    path: PathBuf,
    directory: bool,
    version: Option<EntryVersion>,
    input: Entity<InputState>,
    error: Option<TreeEditError>,
    return_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

struct TreeEditError {
    value: String,
    message: SharedString,
}

impl TreeEdit {
    pub(super) fn row(&self, rows: &[TreeRow]) -> Option<(usize, usize, bool)> {
        if self.version.is_some() {
            let index = rows.iter().position(|row| row.entry.path == self.path)?;
            Some((index, rows[index].depth, true))
        } else if self.path.as_os_str().is_empty() {
            Some((0, 0, false))
        } else {
            let index = rows.iter().position(|row| row.entry.path == self.path)?;
            Some((index + 1, rows[index].depth + 1, false))
        }
    }

    pub(super) fn element(
        &self,
        row: Stateful<Div>,
        colors: Palette,
        font_size: Pixels,
        busy: bool,
        workspace: WeakEntity<Workspace>,
    ) -> AnyElement {
        let outside = workspace.clone();
        let border = if self.error.is_some() {
            colors.danger
        } else {
            colors.accent
        };
        row.on_mouse_down_out(move |_, window, cx| {
            _ = outside.update(cx, |this, cx| this.finish_tree_edit(window, cx));
        })
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" && !busy {
                cx.stop_propagation();
                _ = workspace.update(cx, |this, cx| this.finish_tree_edit(window, cx));
            }
        })
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .child(
                    Input::new(&self.input)
                        .small()
                        .appearance(false)
                        .readonly(busy)
                        .aria_label(t!("workspace.tree_entry_name").into_owned())
                        .h(px(24.))
                        .w_full()
                        .pl(px(2.))
                        .text_size(font_size)
                        .border_1()
                        .border_color(border)
                        .rounded_sm(),
                )
                .when_some(
                    self.error.as_ref().map(|error| error.message.clone()),
                    |field, message| {
                        field.child(
                            div().absolute().top_0().left_full().child(deferred(
                                anchored().offset(point(px(4.), px(0.))).child(
                                    div()
                                        .id("tree-edit-error")
                                        .debug_selector(|| "tree-edit-error".into())
                                        .max_w(px(300.))
                                        .px_2()
                                        .py_1()
                                        .bg(colors.elevated)
                                        .text_color(colors.ink)
                                        .text_size(font_size)
                                        .border_1()
                                        .border_color(colors.danger)
                                        .rounded_sm()
                                        .shadow_sm()
                                        .child(message),
                                ),
                            )),
                        )
                    },
                ),
        )
        .into_any_element()
    }
}

#[derive(Clone, Copy)]
pub(super) enum TreeAction {
    Open(bool),
    OpenInDocs,
    OpenStandalone,
    OpenSource,
    RevealInWorkspace,
    AddToAgent,
    PreviewAudio,
    SaveCopy,
    Create(bool),
    CopyPath(bool),
    CopyEntry(bool),
    PasteEntry,
    Rename,
    Delete,
    Refresh,
    Collapse,
}

actions!(
    workspace,
    [
        CopyTreeRelativePath,
        RenameTreeEntry,
        DeleteTreeEntry,
        RefreshTree,
        SelectAllTreeEntries,
        ClearTreeSelection
    ]
);

#[derive(Action, Clone, Copy, PartialEq)]
#[action(namespace = workspace, no_json)]
pub(super) enum ExtendTreeSelection {
    Up,
    Down,
}

#[cfg(test)]
pub(super) fn top_level_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::new();
    let mut seen = BTreeSet::new();
    for path in paths {
        if path.as_os_str().is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        unique.push(path);
    }
    unique
        .into_iter()
        .filter(|path| {
            !seen
                .iter()
                .any(|other| other != path && path.starts_with(other))
        })
        .collect()
}

pub(super) fn top_level_entries(entries: &[Entry]) -> Vec<Entry> {
    let mut unique = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in entries {
        if entry.path.as_os_str().is_empty() || !seen.insert(entry.path.clone()) {
            continue;
        }
        unique.push(entry.clone());
    }
    unique
        .into_iter()
        .filter(|entry| {
            !seen
                .iter()
                .any(|other| other != &entry.path && entry.path.starts_with(other))
        })
        .collect()
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json)]
pub(super) struct OpenTreeFile {
    pub(super) preview: bool,
}

#[derive(Action, Clone, Copy, PartialEq)]
#[action(namespace = workspace, no_json)]
pub(super) enum NavigateTree {
    Up,
    Down,
    Left,
    Right,
    Collapse,
    Parent,
    First,
    Last,
    HalfPageUp,
    HalfPageDown,
}

impl TreeAction {
    fn shortcut_action(self) -> Option<Box<dyn Action>> {
        match self {
            Self::CopyPath(false) => Some(Box::new(CopyTreeRelativePath)),
            Self::CopyEntry(false) => Some(Box::new(tree_transfer::CopyTreeEntry)),
            Self::CopyEntry(true) => Some(Box::new(tree_transfer::CutTreeEntry)),
            Self::PasteEntry => Some(Box::new(tree_transfer::PasteTreeEntry)),
            Self::Rename => Some(Box::new(RenameTreeEntry)),
            Self::Delete => Some(Box::new(DeleteTreeEntry)),
            Self::Refresh => Some(Box::new(RefreshTree)),
            _ => None,
        }
    }

    fn icon(self, colors: Palette, enabled: bool) -> Icon {
        let (name, color) = match self {
            Self::Open(true) => (IconName::FileInput, None),
            Self::Open(false) => (IconName::Pin, None),
            Self::OpenInDocs => (IconName::BookOpen, None),
            Self::OpenStandalone => (IconName::FileInput, None),
            Self::OpenSource => (IconName::FileCode, None),
            Self::RevealInWorkspace => (IconName::CircleDot, None),
            Self::AddToAgent => (IconName::Bot, None),
            Self::PreviewAudio => (IconName::Play, None),
            Self::SaveCopy => (IconName::Download, None),
            Self::Create(false) => (IconName::FilePlus, None),
            Self::Create(true) => (IconName::FolderPlus, None),
            Self::CopyPath(_) => (IconName::Link2, None),
            Self::CopyEntry(false) => (IconName::Copy, None),
            Self::CopyEntry(true) => (IconName::Scissors, None),
            Self::PasteEntry => (IconName::ClipboardPaste, None),
            Self::Rename => (IconName::Pencil, None),
            Self::Delete => (IconName::Trash, Some(colors.danger)),
            Self::Refresh => (IconName::RefreshCw, None),
            Self::Collapse => (IconName::ChevronsDownUp, None),
        };
        Icon::new(name).when_some(color.filter(|_| enabled), |icon, color| {
            icon.text_color(color)
        })
    }
}

pub(super) fn tree_menu(
    element: Stateful<Div>,
    entry: Option<Entry>,
    workspace: WeakEntity<Workspace>,
) -> AnyElement {
    element
        .context_menu(move |mut menu, _, cx| {
            let Some((repo, busy, clipboard, paste, focus, is_subrepo, targets)) = workspace
                .update(cx, |this, cx| {
                    this.repository.clone().map(|repo| {
                        let targets = if let Some(clicked) = entry.as_ref() {
                            if !this.tree.tree_selection.is_empty()
                                && !this.tree.tree_selection.contains(&clicked.path)
                            {
                                this.tree.tree_selection.clear();
                                this.tree.tree_keyboard_path = clicked.path.clone();
                                this.tree.tree_selection_anchor =
                                    (!clicked.path.as_os_str().is_empty())
                                        .then(|| clicked.path.clone());
                                cx.notify();
                                vec![clicked.clone()]
                            } else if this.tree.tree_selection.len() > 1
                                && this.tree.tree_selection.contains(&clicked.path)
                            {
                                this.selected_tree_entries()
                            } else {
                                vec![clicked.clone()]
                            }
                        } else {
                            Vec::new()
                        };
                        let is_subrepo = entry
                            .as_ref()
                            .is_some_and(|e| e.directory && this.is_subrepository_dir(&e.path));
                        (
                            repo,
                            this.tree_busy || this.tree.tree_edit.is_some(),
                            this.tree_clipboard_available(cx),
                            this.tree_paste_available(cx),
                            this.tree.tree_focus.clone(),
                            is_subrepo,
                            targets,
                        )
                    })
                })
                .ok()
                .flatten()
            else {
                return menu;
            };
            menu = menu.action_context(focus);
            let mutable = !busy
                && repo
                    .ssh
                    .as_ref()
                    .is_none_or(|ssh| ssh.supports_workspace_files());
            if !busy && !mutable {
                menu = menu
                    .item(PopupMenuItem::new(t!("workspace.tree_requires_helper")).disabled(true))
                    .separator();
            } else if !busy
                && repo
                    .ssh
                    .as_ref()
                    .is_some_and(|ssh| !ssh.supports_workspace_transfer())
            {
                menu = menu
                    .item(
                        PopupMenuItem::new(t!("workspace.tree_transfer_requires_helper"))
                            .disabled(true),
                    )
                    .separator();
            }
            let colors = Palette::for_mode(cx.theme().mode);
            if targets.len() > 1 {
                let top_level = top_level_entries(&targets);
                let count = top_level.len();
                let can_copy = clipboard && !top_level.iter().any(|entry| entry.symlink);
                let item = tree_entries_action_item(
                    &workspace,
                    &repo,
                    &targets,
                    WorkspaceView::Editor,
                    colors,
                );
                let copy_label = if count == 1 {
                    t!("workspace.tree_copy_entry").into()
                } else {
                    t!("workspace.tree_copy_entries", count = count).into()
                };
                let cut_label = if count == 1 {
                    t!("workspace.tree_cut_entry").into()
                } else {
                    t!("workspace.tree_cut_entries", count = count).into()
                };
                let delete_label = if count == 1 {
                    t!("workspace.tree_delete").into()
                } else {
                    t!("workspace.tree_delete_entries", count = count).into()
                };
                return menu
                    .item(item(TreeAction::CopyEntry(false), copy_label, can_copy))
                    .item(item(TreeAction::CopyEntry(true), cut_label, clipboard))
                    .separator()
                    .item(item(
                        TreeAction::CopyPath(false),
                        t!("workspace.tree_copy_relative_paths").into(),
                        true,
                    ))
                    .item(item(
                        TreeAction::CopyPath(true),
                        t!("workspace.tree_copy_absolute_paths").into(),
                        true,
                    ))
                    .separator()
                    .item(item(
                        TreeAction::AddToAgent,
                        t!("agent.add_to_agent").into(),
                        true,
                    ))
                    .separator()
                    .item(item(TreeAction::Delete, delete_label, mutable));
            }
            let item = tree_action_item(&workspace, &repo, &entry, WorkspaceView::Editor, colors);
            if entry.as_ref().is_none_or(|entry| entry.directory) {
                menu = menu
                    .item(item(
                        TreeAction::Create(false),
                        t!("workspace.tree_new_file").into(),
                        mutable,
                    ))
                    .item(item(
                        TreeAction::Create(true),
                        t!("workspace.tree_new_directory").into(),
                        mutable,
                    ));
                if is_subrepo && let Some(entry) = entry.as_ref() {
                    let sub_path = entry.path.clone();
                    let ws = workspace.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t!("git.open_subrepo"))
                            .icon(IconName::FolderGit2)
                            .on_click(move |_, window, cx| {
                                _ = ws.update(cx, |this, cx| {
                                    this.open_subrepo_in_git_view(sub_path.clone(), window, cx);
                                });
                            }),
                    );
                }
                menu = menu.separator();
            } else if let Some(entry) = &entry
                && entry.is_openable_file()
                && !(entry.symlink
                    && repo
                        .ssh
                        .as_ref()
                        .is_some_and(|ssh| !ssh.supports_symlink_tree()))
            {
                if audio_preview::is_audio(&entry.path) {
                    menu = menu.item(item(
                        TreeAction::PreviewAudio,
                        t!("audio.preview").into(),
                        true,
                    ));
                } else {
                    menu = menu
                        .item(item(
                            TreeAction::Open(true),
                            t!("workspace.tree_open").into(),
                            true,
                        ))
                        .item(item(
                            TreeAction::Open(false),
                            t!("workspace.tree_keep_open").into(),
                            true,
                        ));
                    if docs::is_markdown(&entry.path) {
                        menu = menu.item(item(
                            TreeAction::OpenInDocs,
                            t!("tabs.open_in_docs").into(),
                            true,
                        ));
                    }
                }
                menu = menu.item(item(
                    TreeAction::SaveCopy,
                    t!("workspace.tree_save_copy").into(),
                    true,
                ));
                if repo.ssh.is_none() {
                    menu = menu.item(item(
                        TreeAction::OpenStandalone,
                        t!("workspace.open_in_standalone_window").into(),
                        true,
                    ));
                }
                menu = menu.separator();
            }
            if repo.ssh.is_none() {
                menu = system_menu_for_entry(menu, entry.as_ref(), &workspace, cx).separator();
            }
            if let Some(entry) = entry.as_ref() {
                menu = menu
                    .item(item(
                        TreeAction::CopyEntry(false),
                        t!("workspace.tree_copy_entry").into(),
                        clipboard && !entry.symlink,
                    ))
                    .item(item(
                        TreeAction::CopyEntry(true),
                        t!("workspace.tree_cut_entry").into(),
                        clipboard,
                    ));
            }
            if entry.as_ref().is_some() || entry.is_none() {
                menu = menu.item(item(
                    TreeAction::PasteEntry,
                    t!("workspace.tree_paste_entry").into(),
                    paste,
                ));
            }
            menu = menu.separator();
            if entry.is_some() {
                path_copy_menu(menu, &item)
                    .separator()
                    .item(item(
                        TreeAction::AddToAgent,
                        t!("agent.add_to_agent").into(),
                        true,
                    ))
                    .separator()
                    .item(item(
                        TreeAction::Rename,
                        t!("workspace.tree_rename").into(),
                        mutable,
                    ))
                    .item(item(
                        TreeAction::Delete,
                        t!("workspace.tree_delete").into(),
                        mutable,
                    ))
            } else {
                menu.item(item(
                    TreeAction::Refresh,
                    t!("workspace.tree_refresh").into(),
                    true,
                ))
                .item(item(
                    TreeAction::Collapse,
                    t!("workspace.collapse_all").into(),
                    !busy,
                ))
            }
        })
        .shared_layer()
        .into_any_element()
}

pub(super) fn document_tree_menu(
    element: Stateful<Div>,
    entry: Option<Entry>,
    workspace: WeakEntity<Workspace>,
) -> AnyElement {
    element
        .context_menu(move |menu, _, cx| {
            let Some((repo, focus)) = workspace
                .read_with(cx, |this, _| {
                    this.repository
                        .clone()
                        .map(|repo| (repo, this.tree.tree_focus.clone()))
                })
                .ok()
                .flatten()
            else {
                return menu;
            };
            let colors = Palette::for_mode(cx.theme().mode);
            let item = tree_action_item(&workspace, &repo, &entry, WorkspaceView::Docs, colors);
            let menu = menu.when(
                entry.as_ref().is_some_and(Entry::is_openable_file),
                |menu| {
                    menu.item(item(
                        TreeAction::OpenSource,
                        t!("docs.open_source").into(),
                        true,
                    ))
                    .item(item(
                        TreeAction::RevealInWorkspace,
                        t!("docs.reveal_in_workspace").into(),
                        true,
                    ))
                    .separator()
                },
            );
            let menu = system_menu_for_entry(menu, entry.as_ref(), &workspace, cx);
            if entry.is_some() {
                path_copy_menu(
                    menu.action_context(focus)
                        .separator()
                        .item(item(
                            TreeAction::AddToAgent,
                            t!("agent.add_to_agent").into(),
                            true,
                        ))
                        .separator(),
                    &item,
                )
            } else {
                menu
            }
        })
        .shared_layer()
        .into_any_element()
}

fn tree_entries_action_item<'a>(
    workspace: &'a WeakEntity<Workspace>,
    repo: &'a Arc<Repository>,
    entries: &'a [Entry],
    view: WorkspaceView,
    colors: Palette,
) -> impl Fn(TreeAction, SharedString, bool) -> PopupMenuItem + 'a {
    move |action, label, enabled| {
        let workspace = workspace.clone();
        let repo = repo.clone();
        let entries = entries.to_vec();
        PopupMenuItem::new(label)
            .icon(action.icon(colors, enabled))
            .when_some(action.shortcut_action(), |item, action| item.action(action))
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                _ = workspace.update(cx, |this, cx| {
                    if this.view == view
                        && this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        this.tree_action_for_entries(action, entries.clone(), window, cx);
                    }
                });
            })
    }
}

fn tree_action_item<'a>(
    workspace: &'a WeakEntity<Workspace>,
    repo: &'a Arc<Repository>,
    entry: &'a Option<Entry>,
    view: WorkspaceView,
    colors: Palette,
) -> impl Fn(TreeAction, SharedString, bool) -> PopupMenuItem + 'a {
    move |action, label, enabled| {
        let workspace = workspace.clone();
        let repo = repo.clone();
        let entry = entry.clone();
        PopupMenuItem::new(label)
            .icon(action.icon(colors, enabled))
            .when_some(action.shortcut_action(), |item, action| item.action(action))
            .disabled(!enabled)
            .on_click(move |_, window, cx| {
                _ = workspace.update(cx, |this, cx| {
                    if this.view == view
                        && this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        this.tree_action(action, entry.clone(), window, cx);
                    }
                });
            })
    }
}

fn path_copy_menu(
    menu: PopupMenu,
    item: &impl Fn(TreeAction, SharedString, bool) -> PopupMenuItem,
) -> PopupMenu {
    menu.item(item(
        TreeAction::CopyPath(false),
        t!("tabs.copy_relative_path").into(),
        true,
    ))
    .item(item(
        TreeAction::CopyPath(true),
        t!("tabs.copy_absolute_path").into(),
        true,
    ))
}

fn system_menu_for_entry(
    menu: PopupMenu,
    entry: Option<&Entry>,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> PopupMenu {
    if let Some(workspace) = workspace.upgrade() {
        let path = entry.map_or(Path::new(""), |entry| &entry.path);
        let directory = entry.is_none_or(|entry| entry.directory);
        workspace
            .read(cx)
            .system_tree_menu(menu, path, directory, false, false)
    } else {
        menu
    }
}

impl Workspace {
    pub(super) fn clear_tree_selection(&mut self) {
        self.tree.tree_selection.clear();
        self.tree.tree_selection_anchor = (!self.tree.tree_keyboard_path.as_os_str().is_empty())
            .then(|| self.tree.tree_keyboard_path.clone());
    }

    pub(super) fn prune_tree_selection_to_rows(&mut self) {
        if self.tree.tree_selection.is_empty() && self.tree.tree_selection_anchor.is_none() {
            return;
        }
        let visible: HashSet<&Path> = self
            .rows
            .iter()
            .map(|row| row.entry.path.as_path())
            .collect();
        self.tree
            .tree_selection
            .retain(|path| !path.as_os_str().is_empty() && visible.contains(path.as_path()));
        if self
            .tree
            .tree_selection_anchor
            .as_deref()
            .is_some_and(|path| !visible.contains(path))
        {
            self.tree.tree_selection_anchor = None;
        }
    }

    pub(super) fn current_single_tree_selection(&self, window: &Window) -> Option<PathBuf> {
        if self.tree.tree_focus.is_focused(window)
            && !self.tree.tree_keyboard_path.as_os_str().is_empty()
            && self
                .rows
                .iter()
                .any(|row| row.entry.path == self.tree.tree_keyboard_path)
        {
            return Some(self.tree.tree_keyboard_path.clone());
        }
        self.tabs
            .active()
            .filter(|path| {
                !path.is_absolute()
                    && !untitled::is_untitled(path)
                    && self.rows.iter().any(|row| row.entry.path == *path)
            })
            .map(Path::to_owned)
    }

    pub(super) fn selected_tree_entries(&self) -> Vec<Entry> {
        if self.view == WorkspaceView::Editor && !self.tree.tree_selection.is_empty() {
            return self
                .rows
                .iter()
                .filter(|row| self.tree.tree_selection.contains(&row.entry.path))
                .map(|row| row.entry.clone())
                .collect();
        }
        self.rows
            .iter()
            .find(|row| row.entry.path == self.tree.tree_keyboard_path)
            .map(|row| vec![row.entry.clone()])
            .unwrap_or_default()
    }

    pub(super) fn top_level_selected_tree_entries(&self) -> Vec<Entry> {
        top_level_entries(&self.selected_tree_entries())
    }

    pub(super) fn tree_has_multi_selection(&self) -> bool {
        self.view == WorkspaceView::Editor && self.tree.tree_selection.len() > 1
    }

    pub(super) fn extend_tree_selection(
        &mut self,
        direction: ExtendTreeSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || !self.tree.tree_focus.is_focused(window)
            || self.tree.tree_edit.is_some()
            || self.rows.is_empty()
        {
            return;
        }
        let current_index = self
            .rows
            .iter()
            .position(|row| row.entry.path == self.tree.tree_keyboard_path)
            .unwrap_or(0);
        let next_index = match direction {
            ExtendTreeSelection::Up => current_index.saturating_sub(1),
            ExtendTreeSelection::Down => (current_index + 1).min(self.rows.len() - 1),
        };
        let anchor = self
            .tree
            .tree_selection_anchor
            .clone()
            .filter(|path| self.rows.iter().any(|row| &row.entry.path == path))
            .unwrap_or_else(|| self.rows[current_index].entry.path.clone());
        let anchor_index = self
            .rows
            .iter()
            .position(|row| row.entry.path == anchor)
            .unwrap_or(current_index);
        let (lo, hi) = if anchor_index <= next_index {
            (anchor_index, next_index)
        } else {
            (next_index, anchor_index)
        };
        self.tree.tree_selection.clear();
        for row in &self.rows[lo..=hi] {
            if !row.entry.path.as_os_str().is_empty() {
                self.tree.tree_selection.insert(row.entry.path.clone());
            }
        }
        self.tree.tree_selection_anchor = Some(anchor);
        let next_path = self.rows[next_index].entry.path.clone();
        self.scroll_tree_row_into_view(next_index);
        self.focus_tree_preserving_selection(next_path, window, cx);
    }

    pub(super) fn select_all_tree_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != WorkspaceView::Editor
            || !self.tree.tree_focus.is_focused(window)
            || self.tree.tree_edit.is_some()
            || self.rows.is_empty()
        {
            return;
        }
        self.tree.tree_selection = self
            .rows
            .iter()
            .filter(|row| !row.entry.path.as_os_str().is_empty())
            .map(|row| row.entry.path.clone())
            .collect();
        if !self
            .rows
            .iter()
            .any(|row| row.entry.path == self.tree.tree_keyboard_path)
            && let Some(first) = self.rows.first()
        {
            self.tree.tree_keyboard_path = first.entry.path.clone();
        }
        if self
            .tree
            .tree_selection_anchor
            .as_ref()
            .is_none_or(|path| !self.rows.iter().any(|row| &row.entry.path == path))
            && !self.tree.tree_keyboard_path.as_os_str().is_empty()
        {
            self.tree.tree_selection_anchor = Some(self.tree.tree_keyboard_path.clone());
        }
        cx.notify();
    }

    pub(super) fn clear_tree_selection_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || !self.tree.tree_focus.is_focused(window)
            || self.tree.tree_edit.is_some()
            || self.tree.tree_selection.is_empty()
        {
            cx.propagate();
            return;
        }
        self.clear_tree_selection();
        cx.notify();
    }

    pub(super) fn scroll_tree_with_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.content_delta().x;
        if event.is_wheel() && !delta.is_zero() {
            self.scroll_tree_horizontally(delta * HORIZONTAL_WHEEL_SCALE, window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn scroll_tree_with_side_button(
        &self,
        direction: NavigationDirection,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let visible = match self.view {
            WorkspaceView::Editor => self.session.panels.editor_tree,
            WorkspaceView::Docs => self.session.panels.docs_tree,
            WorkspaceView::Git => false,
        };
        let handle = &self.tree_horizontal.handle;
        if !self.config.current().appearance.file_tree_horizontal_scroll
            || !visible
            || self.standalone_state.standalone
            || self.tree.tree_edit.is_some()
            || self.tab_bar.confirming_close
            || self.repository_overlay_open()
            || self.repository_ui.opening.is_some()
            || self.locator.open
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
            || handle.max_offset().x <= px(0.)
            || !handle.bounds().contains(&position)
        {
            return false;
        }

        let step = match direction {
            NavigationDirection::Back => SIDE_BUTTON_SCROLL_STEP,
            NavigationDirection::Forward => -SIDE_BUTTON_SCROLL_STEP,
        };
        self.scroll_tree_horizontally(step, window, cx);
        true
    }

    fn scroll_tree_horizontally(&self, step: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.tree_horizontal.handle.clone();
        let smooth_scroll = handle.smooth_scroll();
        let current = handle.offset();
        let target = smooth_scroll.target(current, point(step, px(0.)), window);
        let target = point(target.x.clamp(-handle.max_offset().x, px(0.)), current.y);
        let view = cx.entity_id();
        smooth_scroll.animate(current, target, window, cx, move |last, next, _, cx| {
            if handle.offset() != last {
                return None;
            }
            let next = point(next.x.clamp(-handle.max_offset().x, px(0.)), next.y);
            if next != last {
                handle.set_offset(next);
                cx.notify(view);
            }
            Some(next)
        });
    }

    pub(super) fn reveal_tree_path_with_expand(
        &mut self,
        path: &Path,
        expand_target: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if path.as_os_str().is_empty() {
            return true;
        }
        let expanded = if self.view == WorkspaceView::Docs {
            &mut self.docs_state.docs_expanded
        } else {
            &mut self.expanded
        };
        let count = expanded.len();
        expanded.extend(
            path.ancestors()
                .skip(usize::from(!expand_target))
                .take_while(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_owned),
        );
        if expanded.len() != count {
            self.rebuild_tree();
        }
        if let Some(index) = self.rows.iter().position(|row| row.entry.path == path) {
            self.scroll_tree_row_into_view(index);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn scroll_tree_row_into_view(&self, index: usize) {
        self.tree_motion
            .borrow_mut()
            .reveal_row(index, &self.tree_scroll);
    }

    pub(super) fn is_legacy_ssh_symlink(&self, entry: &Entry) -> bool {
        entry.symlink
            && self
                .repository
                .as_ref()
                .and_then(|repo| repo.ssh.as_ref())
                .is_some_and(|ssh| !ssh.supports_symlink_tree())
    }

    pub(super) fn open_tree_file(
        &mut self,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree.tree_focus.is_focused(window)
            || self.tree.tree_edit.is_some()
            || self.repository_ui.opening.is_some()
            || self.tab_bar.confirming_close
        {
            return;
        }
        let Some(entry) = self.rows.iter().map(|row| &row.entry).find(|entry| {
            entry.path == self.tree.tree_keyboard_path
                && entry.is_openable_file()
                && !self.is_legacy_ssh_symlink(entry)
        }) else {
            return;
        };
        let path = entry.path.clone();
        if self.view == WorkspaceView::Docs {
            self.navigate_document(path, None, window, cx);
        } else if audio_preview::is_audio(&path) {
            self.preview_audio(path, window, cx);
        } else {
            self.request_file(path, FileOpen::Tree { preview }, window, cx);
        }
    }

    pub(super) fn navigate_tree(
        &mut self,
        direction: NavigateTree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree.tree_focus.is_focused(window)
            || self.tree.tree_edit.is_some()
            || self.rows.is_empty()
        {
            return;
        }

        let viewport = self.tree_scroll.0.borrow().base_handle.bounds();
        let row_height = self.tree_motion.borrow().row_height();
        let half_page = ((viewport.size.height / row_height) / 2.).max(1.) as usize;
        let mut visible_path = self
            .tree
            .tree_keyboard_path
            .ancestors()
            .filter_map(|path| self.rows.iter().position(|row| row.entry.path == path));
        let target = match direction {
            NavigateTree::First => Some(0),
            NavigateTree::Last => Some(self.rows.len() - 1),
            _ => match visible_path.next() {
                Some(index) if self.rows[index].entry.path == self.tree.tree_keyboard_path => {
                    let row = &self.rows[index];
                    match direction {
                        NavigateTree::Up => index.checked_sub(1),
                        NavigateTree::Down => (index + 1 < self.rows.len()).then_some(index + 1),
                        NavigateTree::HalfPageUp => Some(index.saturating_sub(half_page)),
                        NavigateTree::HalfPageDown => {
                            Some((index + half_page).min(self.rows.len() - 1))
                        }
                        NavigateTree::Left | NavigateTree::Collapse if row.expanded => {
                            self.toggle_tree_directory(row.entry.path.clone(), window, cx);
                            Some(index)
                        }
                        NavigateTree::Left | NavigateTree::Parent => row.parent,
                        NavigateTree::Collapse => row.parent.map(|parent| {
                            self.toggle_tree_directory(
                                self.rows[parent].entry.path.clone(),
                                window,
                                cx,
                            );
                            parent
                        }),
                        NavigateTree::Right if row.entry.directory && !row.expanded => {
                            self.toggle_tree_directory(row.entry.path.clone(), window, cx);
                            Some(index)
                        }
                        NavigateTree::Right => (index + 1 < row.subtree_end).then_some(index + 1),
                        NavigateTree::First | NavigateTree::Last => unreachable!(),
                    }
                }
                ancestor => Some(ancestor.unwrap_or(0)),
            },
        };
        if let Some(index) = target {
            self.scroll_tree_row_into_view(index);
            self.focus_tree(self.rows[index].entry.path.clone(), window, cx);
        }
    }

    pub(super) fn copy_tree_relative_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tree.tree_focus.is_focused(window) || self.tree.tree_edit.is_some() {
            return;
        }
        if self.view == WorkspaceView::Editor {
            let entries = self.selected_tree_entries();
            if !entries.is_empty() {
                self.tree_action_for_entries(TreeAction::CopyPath(false), entries, window, cx);
            }
            return;
        }
        if let Some(row) = self
            .rows
            .iter()
            .find(|row| row.entry.path == self.tree.tree_keyboard_path)
        {
            self.tree_action(
                TreeAction::CopyPath(false),
                Some(row.entry.clone()),
                window,
                cx,
            );
        }
    }

    pub(super) fn tree_key_action(
        &mut self,
        action: TreeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor || self.tree_busy || self.tree.tree_edit.is_some() {
            return;
        }
        let Some(repo) = &self.repository else {
            return;
        };
        if !matches!(action, TreeAction::Refresh)
            && repo
                .ssh
                .as_ref()
                .is_some_and(|ssh| !ssh.supports_workspace_files())
        {
            return;
        }
        if matches!(action, TreeAction::Delete) {
            let entries = self.selected_tree_entries();
            if !entries.is_empty() {
                self.tree_action_for_entries(action, entries, window, cx);
            }
            return;
        }
        if matches!(action, TreeAction::Rename) && self.tree_has_multi_selection() {
            return;
        }
        let entry = self
            .rows
            .iter()
            .find(|row| row.entry.path == self.tree.tree_keyboard_path)
            .map(|row| row.entry.clone());
        if entry.is_some() || matches!(action, TreeAction::Refresh | TreeAction::Create(_)) {
            self.tree_action(action, entry, window, cx);
        }
    }

    fn tree_action_for_entries(
        &mut self,
        action: TreeAction,
        entries: Vec<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        match action {
            TreeAction::CopyPath(absolute) => {
                let text = entries
                    .iter()
                    .map(|entry| {
                        let path = if absolute {
                            repo.root.join(&entry.path)
                        } else {
                            entry.path.clone()
                        };
                        paths::display(&path)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            TreeAction::AddToAgent => {
                let last = entries.len() - 1;
                for (index, entry) in entries.iter().enumerate() {
                    if !entry.path.as_os_str().is_empty() {
                        let mut display = self.agent_display_path(&entry.path);
                        if entry.directory && !display.ends_with('/') {
                            display.push('/');
                        }
                        self.attach_path_to_agent(Path::new(&display), index == last, window, cx);
                    }
                }
            }
            TreeAction::CopyEntry(cut) => self.tree_copy_entries(&entries, cut, window, cx),
            TreeAction::Delete => self.start_tree_delete(entries, window, cx),
            _ if entries.len() == 1 => {
                self.tree_action(action, entries.into_iter().next(), window, cx);
            }
            _ => {}
        }
    }

    fn tree_action(
        &mut self,
        action: TreeAction,
        entry: Option<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let path = entry
            .as_ref()
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        match action {
            TreeAction::Open(preview) => self.open_file(path, preview, window, cx),
            TreeAction::OpenInDocs => self.open_markdown_in_docs(path, window, cx),
            TreeAction::OpenStandalone => {
                let target = repo.root.join(path);
                cx.defer(move |cx| {
                    let _ = super::app_coordinator::AppCoordinator::open_local_files(
                        vec![target],
                        None,
                        true,
                        None,
                        None,
                        false,
                        cx,
                    );
                });
            }
            TreeAction::OpenSource => self.open_document_source(path, window, cx),
            TreeAction::RevealInWorkspace => {
                self.switch_view_with_tree_target(
                    WorkspaceView::Editor,
                    None,
                    Some(path),
                    true,
                    window,
                    cx,
                );
            }
            TreeAction::AddToAgent => {
                if !path.as_os_str().is_empty() {
                    let mut display = self.agent_display_path(&path);
                    if entry.as_ref().is_some_and(|e| e.directory) && !display.ends_with('/') {
                        display.push('/');
                    }
                    self.attach_path_to_agent(Path::new(&display), true, window, cx);
                }
            }
            TreeAction::PreviewAudio => self.preview_audio(path, window, cx),
            TreeAction::SaveCopy => self.save_tree_copy(repo, path, window, cx),
            TreeAction::CopyPath(absolute) => {
                let path = if absolute { repo.root.join(path) } else { path };
                cx.write_to_clipboard(ClipboardItem::new_string(paths::display(&path)));
            }
            TreeAction::CopyEntry(cut) => {
                if let Some(entry) = entry.as_ref() {
                    self.tree_copy(entry, cut, window, cx);
                }
            }
            TreeAction::PasteEntry => {
                let directory = match entry.as_ref() {
                    Some(entry) if !entry.directory => {
                        entry.path.parent().unwrap_or(Path::new("")).to_owned()
                    }
                    _ => path,
                };
                self.tree_paste(directory, false, window, cx);
            }
            TreeAction::Create(directory) => {
                let target = match entry.as_ref() {
                    Some(entry) if !entry.directory => {
                        entry.path.parent().unwrap_or(Path::new("")).to_owned()
                    }
                    _ => path,
                };
                self.begin_tree_edit(target, directory, None, window, cx)
            }
            TreeAction::Rename | TreeAction::Delete => {
                if self.tree_busy || self.tree.tree_edit.is_some() {
                    return;
                }
                self.tree_busy = true;
                let lookup = repo.clone();
                let source = path.clone();
                let version = cx.background_spawn(async move { lookup.entry_version(&source) });
                cx.spawn_in(window, async move |this, cx| {
                    let version = version.await;
                    _ = this.update_in(cx, |this, window, cx| {
                        if !this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        {
                            return;
                        }
                        this.tree_busy = false;
                        cx.notify();
                        if this.view != WorkspaceView::Editor {
                            return;
                        }
                        match version {
                            Ok(version) if matches!(action, TreeAction::Rename) => {
                                this.begin_tree_edit(
                                    path,
                                    entry.unwrap().directory,
                                    Some(version),
                                    window,
                                    cx,
                                );
                            }
                            Ok(version) => this.confirm_tree_delete(path, version, window, cx),
                            Err(error) => this.show_error(error, window, cx),
                        }
                    });
                })
                .detach();
            }
            TreeAction::Refresh => self.rescan_workspace(window, cx),
            TreeAction::Collapse => {
                self.tree_motion.get_mut().start();
                self.expanded.clear();
                self.tree.tree_reveal = None;
                self.cancel_tree_operation_reveal();
                self.rebuild_tree();
                self.prune_tree_selection_to_rows();
                cx.notify();
            }
        }
    }

    fn begin_tree_edit(
        &mut self,
        path: PathBuf,
        directory: bool,
        version: Option<EntryVersion>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || self.tree.tree_edit.is_some() {
            return;
        }
        self.cancel_tree_operation_reveal();
        let value = if version.is_some() {
            file_name(&path)
        } else {
            ""
        };
        let selection_end = if directory {
            value.len()
        } else {
            Path::new(value)
                .file_stem()
                .map_or(value.len(), |stem| stem.len())
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value.to_owned()));
        let return_focus = window.focused(cx);
        let subscription =
            cx.subscribe_in(
                &input,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_tree_edit(window, cx),
                    InputEvent::Change => {
                        if let Some(edit) = &mut this.tree.tree_edit
                            && edit
                                .error
                                .as_ref()
                                .is_some_and(|error| input.read(cx).value().as_ref() != error.value)
                        {
                            edit.error = None;
                            cx.notify();
                        }
                    }
                    InputEvent::Blur if this.tree.tree_edit.is_some() => {
                        this.finish_tree_edit(window, cx)
                    }
                    _ => {}
                },
            );
        if version.is_none() && !path.as_os_str().is_empty() {
            for ancestor in path
                .ancestors()
                .take_while(|ancestor| !ancestor.as_os_str().is_empty())
            {
                self.expanded.insert(ancestor.to_owned());
            }
            self.load_expanded_tree_directories(window, cx);
            self.rebuild_tree();
        }
        let edit = TreeEdit {
            path,
            directory,
            version,
            input,
            error: None,
            return_focus,
            _subscription: subscription,
        };
        if let Some((index, _, _)) = edit.row(&self.rows) {
            self.tree_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
        edit.input.read(cx).focus_handle(cx).focus(window, cx);
        edit.input.update(cx, |state, cx| {
            state.set_selected_range(0..selection_end, cx)
        });
        self.tree.tree_edit = Some(edit);
        cx.notify();
    }

    pub(super) fn start_vim_tree_create(
        &mut self,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.standalone_state.standalone || self.tree_busy || self.tree.tree_edit.is_some() {
            return;
        }
        let Some(repo) = &self.repository else {
            return;
        };
        if repo
            .ssh
            .as_ref()
            .is_some_and(|ssh| !ssh.supports_workspace_files())
        {
            return;
        }
        let target_dir =
            if self.view == WorkspaceView::Editor && self.tree.tree_focus.is_focused(window) {
                self.rows
                    .iter()
                    .find(|row| row.entry.path == self.tree.tree_keyboard_path)
                    .map(|row| {
                        if row.entry.directory {
                            row.entry.path.clone()
                        } else {
                            row.entry.path.parent().unwrap_or(Path::new("")).to_owned()
                        }
                    })
                    .unwrap_or_default()
            } else {
                self.tabs
                    .active()
                    .filter(|path| !super::untitled::is_untitled(path) && !path.is_absolute())
                    .and_then(|path| path.parent())
                    .map(Path::to_path_buf)
                    .unwrap_or_default()
            };
        if self.view != WorkspaceView::Editor {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        self.set_file_tree_visible(true);
        self.begin_tree_edit(target_dir, directory, None, window, cx);
    }

    pub(super) fn finish_tree_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.tree.tree_edit.take()
            && edit.input.read(cx).focus_handle(cx).is_focused(window)
            && let Some(focus) = edit.return_focus
        {
            focus.focus(window, cx);
        }
        self.resume_tree_reveal(window, cx);
        cx.notify();
    }

    fn submit_tree_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.tree.tree_edit.as_mut().filter(|_| !self.tree_busy) else {
            return;
        };
        let name = edit.input.read(cx).value().to_string();
        let (path, operation) = match &edit.version {
            Some(version) => {
                if !valid_name(&name) {
                    edit.error = Some(TreeEditError {
                        value: name,
                        message: t!("workspace.tree_invalid_name").into_owned().into(),
                    });
                    cx.notify();
                    return;
                }
                if edit
                    .path
                    .file_name()
                    .is_some_and(|current| current == name.as_str())
                {
                    let path = edit.path.clone();
                    self.finish_tree_edit(window, cx);
                    self.focus_tree(path, window, cx);
                    return;
                }
                (
                    edit.path.clone(),
                    FileOperation::Rename {
                        name,
                        version: version.clone(),
                    },
                )
            }
            None => {
                let is_sep = |ch: char| ch == '/' || cfg!(windows) && ch == '\\';
                let trailing_sep = name.ends_with(is_sep);
                let trimmed = if trailing_sep {
                    &name[..name.len() - name.chars().next_back().unwrap().len_utf8()]
                } else {
                    name.as_str()
                };
                let parts = || trimmed.split(is_sep);
                if trimmed.is_empty() || !parts().all(valid_name) {
                    edit.error = Some(TreeEditError {
                        value: name,
                        message: t!("workspace.tree_invalid_create_path").into_owned().into(),
                    });
                    cx.notify();
                    return;
                }
                let mut path = edit.path.clone();
                path.extend(parts());
                (
                    path,
                    FileOperation::Create {
                        directory: edit.directory || trailing_sep,
                    },
                )
            }
        };
        self.run_tree_operation(path, operation, window, cx);
    }

    pub(super) fn affected_tree_files(&self, path: &Path) -> BTreeSet<PathBuf> {
        self.repository_snapshot
            .as_ref()
            .or(self.repository.as_ref())
            .into_iter()
            .flat_map(|repo| repo.children.values().flatten())
            .filter(|entry| !entry.directory && entry.path.starts_with(path))
            .map(|entry| entry.path.clone())
            .chain(
                self.tabs
                    .paths()
                    .iter()
                    .filter(|item| item.starts_with(path))
                    .cloned(),
            )
            .chain(
                self.files
                    .keys()
                    .filter(|item| item.starts_with(path))
                    .cloned(),
            )
            .chain(
                self.session
                    .files
                    .keys()
                    .chain(self.session.file_wraps.keys())
                    .filter(|item| item.starts_with(path))
                    .cloned(),
            )
            .collect()
    }

    fn start_tree_delete(
        &mut self,
        entries: Vec<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || self.tree.tree_edit.is_some() {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let targets = top_level_entries(&entries);
        if targets.is_empty() {
            return;
        }
        if targets.len() == 1 {
            let entry = targets.into_iter().next().unwrap();
            self.tree_action(TreeAction::Delete, Some(entry), window, cx);
            return;
        }
        let paths: Vec<PathBuf> = targets.into_iter().map(|entry| entry.path).collect();
        self.tree_busy = true;
        let lookup = repo.clone();
        let version_task = cx.background_spawn(async move {
            let mut versions = Vec::with_capacity(paths.len());
            for path in paths {
                let version = lookup.entry_version(&path)?;
                versions.push((path, version));
            }
            anyhow::Ok(versions)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = version_task.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.tree_busy = false;
                cx.notify();
                if this.view != WorkspaceView::Editor {
                    return;
                }
                match result {
                    Ok(targets) => this.confirm_tree_delete_many(targets, window, cx),
                    Err(error) => this.show_error(error, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_tree_delete_many(
        &self,
        targets: Vec<(PathBuf, EntryVersion)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let repo = self.repository.clone().unwrap();
        let count = targets.len();
        let display_paths: Vec<_> = targets
            .iter()
            .take(6)
            .map(|(path, _)| paths::display(path))
            .collect();
        let drafts: Vec<_> = targets
            .iter()
            .flat_map(|(path, _)| self.affected_tree_files(path))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|path| self.tab_is_dirty(path))
            .map(|path| paths::display(&path))
            .collect();
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm = {
                let workspace = workspace.clone();
                let targets = targets.clone();
                let repo = repo.clone();
                move |window: &mut Window, cx: &mut App| {
                    _ = workspace.update(cx, |this, cx| {
                        if this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        {
                            this.run_tree_delete_many(targets.clone(), window, cx);
                        }
                    });
                }
            };
            let ok = confirm.clone();
            dialog
                .centered()
                .width(px(480.))
                .title(t!("workspace.tree_delete_many_title", count = count))
                .on_ok(move |_, window, cx| {
                    ok(window, cx);
                    true
                })
                .child(
                    v_flex()
                        .gap_1()
                        .children(
                            display_paths
                                .iter()
                                .cloned()
                                .map(|path| div().truncate().child(path)),
                        )
                        .when(count > 6, |list| {
                            list.child(
                                div()
                                    .text_sm()
                                    .child(t!("workspace.tree_more_entries", count = count - 6)),
                            )
                        }),
                )
                .when(!drafts.is_empty(), |dialog| {
                    dialog.child(
                        div()
                            .text_sm()
                            .child(t!("workspace.tree_delete_drafts"))
                            .children(
                                drafts
                                    .iter()
                                    .take(6)
                                    .cloned()
                                    .map(|path| div().truncate().child(path)),
                            )
                            .when(drafts.len() > 6, |list| {
                                list.child(t!(
                                    "workspace.tree_more_drafts",
                                    count = drafts.len() - 6
                                ))
                            }),
                    )
                })
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-file-delete")
                                .secondary()
                                .label(t!("common.cancel")),
                            false,
                            |window, cx| window.close_dialog(cx),
                        ))
                        .child(
                            dialog_action_button(
                                action_button("confirm-file-delete")
                                    .danger()
                                    .label(t!("workspace.tree_delete")),
                                false,
                                move |window, cx| {
                                    window.close_dialog(cx);
                                    confirm(window, cx);
                                },
                            )
                            .initial_focus(true),
                        ),
                )
        });
    }

    fn run_tree_delete_many(
        &mut self,
        targets: Vec<(PathBuf, EntryVersion)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || targets.is_empty() {
            return;
        }
        if self
            .saving
            .iter()
            .chain(self.git_edit.iter())
            .any(|item| targets.iter().any(|(path, _)| item.starts_with(path)))
        {
            toast::error(window, cx, t!("workspace.tree_operation_busy"));
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let affected_map: Vec<_> = targets
            .iter()
            .map(|(path, _)| (path.clone(), self.affected_tree_files(path)))
            .collect();
        self.cancel_file_open();
        self.tree_busy = true;
        let working = repo.clone();
        let task = cx.background_spawn(async move {
            targets
                .into_iter()
                .map(|(path, version)| {
                    let result = working.operate(&path, FileOperation::Delete { version });
                    (path, result)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.tree_busy = false;
                let mut affected_by_path: HashMap<PathBuf, BTreeSet<PathBuf>> =
                    affected_map.into_iter().collect();
                let mut succeeded = Vec::new();
                let mut failed = Vec::new();
                let mut errors = Vec::new();
                for (path, result) in results {
                    match result {
                        Ok(()) => succeeded.push(path),
                        Err(error) => {
                            errors.push(format!("{} — {error:#}", paths::display(&path)));
                            failed.push(path);
                        }
                    }
                }
                let deleted_set: BTreeSet<PathBuf> = succeeded.iter().cloned().collect();
                let fallback_cursor = if deleted_set
                    .iter()
                    .any(|target| this.tree.tree_keyboard_path.starts_with(target))
                {
                    let deleted_row = |row: &TreeRow| {
                        deleted_set
                            .iter()
                            .any(|target| row.entry.path.starts_with(target))
                    };
                    this.rows
                        .iter()
                        .position(|row| row.entry.path == this.tree.tree_keyboard_path)
                        .and_then(|index| {
                            this.rows[index + 1..]
                                .iter()
                                .find(|row| !deleted_row(row))
                                .or_else(|| {
                                    this.rows[..index]
                                        .iter()
                                        .rev()
                                        .find(|row| !deleted_row(row))
                                })
                                .map(|row| row.entry.path.clone())
                        })
                        .or_else(|| {
                            this.rows
                                .iter()
                                .find(|row| !deleted_row(row))
                                .map(|row| row.entry.path.clone())
                        })
                        .unwrap_or_default()
                } else {
                    this.tree.tree_keyboard_path.clone()
                };
                let mut parents = BTreeSet::new();
                for path in &succeeded {
                    parents.insert(path.parent().unwrap_or(Path::new("")).to_owned());
                    let affected = affected_by_path.remove(path).unwrap_or_default();
                    this.remove_tree_path(&repo, path, affected, window, cx);
                }
                if !succeeded.is_empty() {
                    this.tree.tree_keyboard_path = fallback_cursor;
                    this.tree.tree_selection = failed.into_iter().collect();
                    this.tree.tree_selection_anchor =
                        (!this.tree.tree_keyboard_path.as_os_str().is_empty())
                            .then(|| this.tree.tree_keyboard_path.clone());
                    if this.view == WorkspaceView::Editor
                        && this.session.panels.editor_tree
                        && !window.has_active_dialog(cx)
                        && !this.locator.open
                        && !this.repository_overlay_open()
                        && !this.tab_bar.confirming_close
                    {
                        this.tree.tree_focus.focus(window, cx);
                    }
                }
                if !errors.is_empty() {
                    toast::error(window, cx, errors.join("\n"));
                    this.rescan_workspace(window, cx);
                } else if !parents.is_empty() {
                    this.refresh_tree_paths(parents, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_tree_delete(
        &self,
        path: PathBuf,
        version: EntryVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let repo = self.repository.clone().unwrap();
        let drafts: Vec<_> = self
            .affected_tree_files(&path)
            .into_iter()
            .filter(|path| self.tab_is_dirty(path))
            .map(|path| paths::display(&path))
            .collect();
        window.open_dialog(cx, move |dialog, _, _| {
            let confirm = {
                let workspace = workspace.clone();
                let path = path.clone();
                let version = version.clone();
                let repo = repo.clone();
                move |window: &mut Window, cx: &mut App| {
                    _ = workspace.update(cx, |this, cx| {
                        if this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        {
                            this.run_tree_operation(
                                path.clone(),
                                FileOperation::Delete {
                                    version: version.clone(),
                                },
                                window,
                                cx,
                            );
                        }
                    });
                }
            };
            let ok = confirm.clone();
            dialog
                .centered()
                .width(px(480.))
                .title(t!("workspace.tree_delete_title"))
                .on_ok(move |_, window, cx| {
                    ok(window, cx);
                    true
                })
                .child(div().child(paths::display(&path)))
                .when(!drafts.is_empty(), |dialog| {
                    dialog.child(
                        div()
                            .text_sm()
                            .child(t!("workspace.tree_delete_drafts"))
                            .children(
                                drafts
                                    .iter()
                                    .take(6)
                                    .cloned()
                                    .map(|path| div().truncate().child(path)),
                            )
                            .when(drafts.len() > 6, |list| {
                                list.child(t!(
                                    "workspace.tree_more_drafts",
                                    count = drafts.len() - 6
                                ))
                            }),
                    )
                })
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-file-delete")
                                .secondary()
                                .label(t!("common.cancel")),
                            false,
                            |window, cx| window.close_dialog(cx),
                        ))
                        .child(
                            dialog_action_button(
                                action_button("confirm-file-delete")
                                    .danger()
                                    .label(t!("workspace.tree_delete")),
                                false,
                                move |window, cx| {
                                    window.close_dialog(cx);
                                    confirm(window, cx);
                                },
                            )
                            .initial_focus(true),
                        ),
                )
        });
    }

    fn run_tree_operation(
        &mut self,
        path: PathBuf,
        operation: FileOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy {
            return;
        }
        if self
            .saving
            .iter()
            .chain(self.git_edit.iter())
            .any(|item| item.starts_with(&path))
        {
            toast::error(window, cx, t!("workspace.tree_operation_busy"));
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let action = match &operation {
            FileOperation::Rename { name, .. } => Some(Some(path.with_file_name(name))),
            FileOperation::Delete { .. } => Some(None),
            FileOperation::Create { .. } => None,
            FileOperation::Transfer { .. } => {
                unreachable!("Transfers use the shared tree transfer flow")
            }
        };
        let create = matches!(operation, FileOperation::Create { .. });
        let open = matches!(operation, FileOperation::Create { directory: false });
        let affected = action
            .as_ref()
            .map(|_| self.affected_tree_files(&path))
            .unwrap_or_default();
        self.cancel_file_open();
        self.tree_busy = true;
        if let Some(edit) = &mut self.tree.tree_edit {
            edit.error = None;
        }
        let target = path.clone();
        let working = repo.clone();
        let task = cx.background_spawn(async move { working.operate(&target, operation) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.tree_busy = false;
                match result {
                    Ok(()) => {
                        let editing = this.view == WorkspaceView::Editor
                            && this.repository_ui.opening.is_none()
                            && !this.tab_bar.confirming_close
                            && this.tree.tree_edit.as_ref().is_some_and(|edit| {
                                edit.input.read(cx).focus_handle(cx).is_focused(window)
                            });
                        if editing {
                            this.tree.tree_reveal = None;
                        }
                        this.finish_tree_edit(window, cx);
                        let reveal = if create {
                            Some(path.clone())
                        } else {
                            action.clone().flatten()
                        };
                        let deleted = matches!(action, Some(None));
                        if let Some(action) = action {
                            if let Some(destination) = action {
                                this.relocate_tree_path(&path, &destination, affected, window, cx);
                            } else {
                                this.remove_tree_path(&repo, &path, affected, window, cx);
                            }
                        }
                        if editing && let Some(target) = reveal {
                            this.tree.tree_operation_reveal =
                                Some(repo_sync::TreeOperationReveal::new(&target));
                            if !open {
                                this.tree.tree_focus.focus(window, cx);
                            }
                        } else if deleted
                            && this.view == WorkspaceView::Editor
                            && this.session.panels.editor_tree
                            && !window.has_active_dialog(cx)
                            && !this.locator.open
                            && !this.repository_overlay_open()
                            && !this.tab_bar.confirming_close
                        {
                            this.tree.tree_focus.focus(window, cx);
                        }
                        let parents = path.ancestors().skip(1);
                        if create {
                            this.refresh_tree_paths(parents.map(Path::to_owned), window, cx);
                            if open && editing {
                                this.request_file(
                                    path,
                                    FileOpen::Tree { preview: false },
                                    window,
                                    cx,
                                );
                            }
                        } else {
                            this.refresh_tree_paths(
                                parents.take(1).map(Path::to_owned),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        if let Some(edit) = &mut this.tree.tree_edit {
                            edit.error = Some(TreeEditError {
                                value: edit.input.read(cx).value().to_string(),
                                message: format!("{error:#}").into(),
                            });
                        } else {
                            this.show_error(error, window, cx);
                        }
                        this.rescan_workspace(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn relocate_tree_path(
        &mut self,
        from: &Path,
        to: &Path,
        paths: BTreeSet<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        self.file_probes
            .invalidate(|path| path.starts_with(from) || path.starts_with(to));
        self.markdown_titles
            .invalidate(|path| path.starts_with(from) || path.starts_with(to));
        self.invalidate_locator_titles(|path| path.starts_with(from) || path.starts_with(to));
        let repo = self.repository.clone();
        let map = |path: &Path| {
            path.strip_prefix(from).map_or_else(
                |_| path.to_owned(),
                |suffix| {
                    if suffix.as_os_str().is_empty() {
                        to.to_owned()
                    } else {
                        to.join(suffix)
                    }
                },
            )
        };
        let active_moved = self
            .tabs
            .active()
            .is_some_and(|path| path.starts_with(from));
        self.capture_active_file_position(cx);
        self.capture_document_position(cx);
        if self.standalone_state.standalone {
            self.sync_standalone_title(window, cx);
            self.sync_standalone_watcher(window, cx);
        }
        let mut relocations = Vec::new();
        for path in paths {
            let target = map(&path);
            if let Some(mut file) = self.files.remove(&path) {
                if self.files.contains_key(&target) {
                    self.files.insert(path, file);
                    continue;
                }
                let state = file.draft_write.clone();
                let mut pending = state.lock().unwrap();
                let draft = file
                    .has_unsaved_changes()
                    .then(|| file.committed.to_string());
                relocations.push(self.store.draft_relocation(
                    repo.as_deref(),
                    &path,
                    &target,
                    Some((
                        file.document.edit_baseline(),
                        draft,
                        file.committed_invalid_utf8.clone(),
                    )),
                ));
                pending.revision = file.revision;
                pending.result = None;
                file.revision += 1;
                file.queued_revision = None;
                file.pending_draft = true;
                file.path = target.clone();
                if file.language_override.is_none() {
                    let detected = self.detect_language(&target, &file.committed);
                    let next_id: SharedString = detected.id.clone().into();
                    let next_editor_lang: SharedString = detected.editor_language.clone().into();
                    let next_syntax = (detected.syntax.as_ref()
                        != detected.editor_language.as_str())
                    .then_some(detected.syntax);
                    let language_changed = file.detected_language != next_id;
                    file.detected_language = next_id.clone();
                    file._shebang_lsp_task = Task::ready(());
                    if !file.large_file {
                        self.source_resources(&target)
                            .configure_editor_for_id(&detected.id, cx);
                        let is_md = next_id == "markdown" || docs::is_markdown(&target);
                        file.editor.update(cx, |editor, cx| {
                            if is_md {
                                if let Some(handler) = markdown_editing::newline_edit_handler() {
                                    editor.set_newline_edit_handler(handler);
                                }
                            } else {
                                editor.set_newline_edit_handler(|_, _| None);
                            }
                            let editor_lang_changed = editor.language_name() != next_editor_lang;
                            if editor_lang_changed {
                                editor.set_highlighter(next_editor_lang, cx);
                            }
                            if language_changed || editor_lang_changed {
                                editor.set_highlighter_factory(
                                    source_highlighter_factory(next_syntax),
                                    cx,
                                );
                                editor.apply_highlighter_fold_candidates(Vec::new(), cx);
                                editor.prepare_language(window, cx);
                            }
                        });
                    }
                }
                self.files.insert(target.clone(), file);
                self.resolve_file_language_service(&target, cx);
            } else {
                relocations.push(self.store.draft_relocation(
                    repo.as_deref(),
                    &path,
                    &target,
                    None,
                ));
            }
            if let Some(details) = self.file_information.remove(&path) {
                self.file_information
                    .entry(target.clone())
                    .or_insert(details);
            }
            if let Some(format) = Rc::make_mut(&mut self.file_formats).remove(&path) {
                Rc::make_mut(&mut self.file_formats).insert(target.clone(), format);
            }
            if let Some(position) = self.session.files.remove(&path) {
                self.session.files.insert(target.clone(), position);
            }
            if let Some(wrap) = self.session.file_wraps.remove(&path) {
                self.session.file_wraps.insert(target, wrap);
            }
        }
        let images: Vec<_> = self
            .images
            .keys()
            .filter(|path| path.starts_with(from))
            .cloned()
            .collect();
        for path in images {
            let target = map(&path);
            if crate::image_viewer::is_image(&target) && !self.images.contains_key(&target) {
                let image = self.images.remove(&path).unwrap();
                self.images.insert(target.clone(), image);
                self.load_image_tab(target, window, cx);
            } else {
                self.remove_image_tab(&path, window);
            }
        }
        self.tabs.remap(&map);
        self.remap_editor_previews(&map);
        if let Some(history) = self.source_history_mut() {
            history.remap(&map);
        }
        self.tree.tree_keyboard_path = map(&self.tree.tree_keyboard_path);
        self.tree.tree_selection = self
            .tree
            .tree_selection
            .iter()
            .map(|path| map(path))
            .collect();
        self.tree.tree_selection_anchor = self.tree.tree_selection_anchor.as_deref().map(map);
        self.expanded = self.expanded.iter().map(|path| map(path)).collect();
        self.docs_state.docs_expanded = self
            .docs_state
            .docs_expanded
            .iter()
            .map(|path| map(path))
            .collect();
        self.session.documents = std::mem::take(&mut self.session.documents)
            .into_iter()
            .map(|(path, position)| (map(&path), position))
            .collect();
        if let Some(docs) = self.session.open_documents.as_mut() {
            for doc in docs {
                doc.path = map(&doc.path);
            }
        }
        if let Some(doc) = self
            .session
            .document
            .clone()
            .filter(|path| path.starts_with(from))
        {
            let target = map(&doc);
            self.session.document = Some(target.clone());
            self.doc = None;
            if self.view == WorkspaceView::Docs {
                self.open_doc(target, None, window, cx);
            }
        }
        if active_moved && self.view == WorkspaceView::Editor {
            if self.active_file().is_none()
                && self.active_image_tab().is_none()
                && self.active_file_information().is_none()
            {
                self.restore_active_file(window, cx);
            } else {
                self.watch_editor_git(window, cx);
            }
        }
        self.window_session.session_revision += 1;
        self.queue_draft_relocations(relocations);
        if let Err(error) = self.flush_session(cx) {
            self.show_error(error, window, cx);
        } else {
            self.queue_drafts(window, cx);
        }
        self.rebuild_tree();
    }

    pub(super) fn files_for_external_rename(&self, source: &Path) -> BTreeSet<PathBuf> {
        self.affected_tree_files(source)
    }

    pub(super) fn remove_tree_path(
        &mut self,
        repo: &Repository,
        target: &Path,
        paths: BTreeSet<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree.tree_keyboard_path.starts_with(target) {
            self.tree.tree_keyboard_path =
                if let Some(index) = self.rows.iter().position(|row| row.entry.path == target) {
                    let parent = self.rows[index].parent;
                    let subtree_end = self.rows[index].subtree_end;
                    self.rows
                        .get(subtree_end)
                        .filter(|next| next.parent == parent)
                        .or_else(|| {
                            self.rows[..index]
                                .iter()
                                .rev()
                                .find(|prev| prev.parent == parent)
                        })
                        .map(|row| row.entry.path.clone())
                        .unwrap_or_else(|| target.parent().unwrap_or(Path::new("")).to_owned())
                } else {
                    target.parent().unwrap_or(Path::new("")).to_owned()
                };
        }
        self.tree
            .tree_selection
            .retain(|path| !path.starts_with(target));
        if self
            .tree
            .tree_selection_anchor
            .as_deref()
            .is_some_and(|path| path.starts_with(target))
        {
            self.tree.tree_selection_anchor = None;
        }
        self.tree.tree_reveal = None;
        self.docs_state.docs_tree_reveal = None;
        self.cancel_tree_operation_reveal();
        let previous = self.tabs.active().map(Path::to_owned);
        if matches!(
            self.loading_file,
            Some((_, super::FileOpen::History { .. }))
        ) {
            self.cancel_file_open();
        }
        if let Some(history) = self.source_history_mut() {
            history.remove(target);
        }
        self.file_probes.invalidate(|path| path.starts_with(target));
        self.markdown_titles
            .invalidate(|path| path.starts_with(target));
        self.invalidate_locator_titles(|path| path.starts_with(target));
        Rc::make_mut(&mut self.file_formats).retain(|path, _| !path.starts_with(target));
        for path in paths {
            self.file_information.remove(&path);
            self.large_files.remove(&path);
            if let Some(file) = self.files.remove(&path) {
                let mut pending = file.draft_write.lock().unwrap();
                pending.revision = file.revision;
            }
            self.remove_image_tab(&path, window);
            self.tabs.close(&path);
            self.forget_editor_preview(&path);
            self.session.files.remove(&path);
            self.session.file_wraps.remove(&path);
            if let Err(error) = self.store.discard_draft(repo, &path) {
                self.show_error(error, window, cx);
            }
        }
        let removed: Vec<_> = self
            .session
            .open_documents
            .iter()
            .flatten()
            .filter(|document| document.path.starts_with(target))
            .map(|document| document.path.clone())
            .collect();
        for path in removed {
            self.session.close_document(&path);
            self.session.documents.remove(&path);
        }
        if self
            .doc
            .as_ref()
            .is_some_and(|doc| doc.read(cx).path.starts_with(target))
        {
            self.doc = None;
            if self.view == WorkspaceView::Docs
                && let Some(path) = self.session.document.clone()
            {
                self.open_doc(path, None, window, cx);
            }
        }
        self.expanded.retain(|path| !path.starts_with(target));
        self.docs_state
            .docs_expanded
            .retain(|path| !path.starts_with(target));
        self.tree.tree_selected = self
            .tabs
            .active()
            .filter(|path| !path.is_absolute() && !untitled::is_untitled(path))
            .map(Path::to_owned);
        if previous.as_deref() != self.tabs.active() {
            self.restore_active_file_preserving_tree(window, cx);
        }
        self.window_session.session_revision += 1;
    }

    fn save_tree_copy(
        &self,
        repo: Arc<Repository>,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buffer = self.files.get(&path).and_then(|file| {
            file.is_dirty().then(|| {
                file.document
                    .encode_editor_buffer(&file.committed, &file.committed_invalid_utf8)
            })
        });
        let store = self.store.clone();
        let initial = if repo.ssh.is_none() {
            repo.root.join(path.parent().unwrap_or(Path::new("")))
        } else {
            dirs::home_dir().unwrap_or_else(env::temp_dir)
        };
        let selection =
            cx.prompt_for_new_path(&initial, path.file_name().and_then(|name| name.to_str()));
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some(destination) = selection.await?? else {
                    return Ok(());
                };
                let source = repo.ssh.is_none().then(|| repo.root.join(&path));
                let target = cx
                    .background_spawn(
                        async move { CopyTarget::prepare(destination, source.as_deref()) },
                    )
                    .await?;
                if target.exists() {
                    let (tx, rx) = async_channel::bounded::<bool>(1);
                    let display = paths::display(target.path());
                    this.update_in(cx, |_, window, cx| {
                        let ok = tx.clone();
                        let cancel = tx.clone();
                        let close = tx.clone();
                        let click_cancel = tx.clone();
                        let click_replace = tx.clone();
                        window.open_dialog(cx, move |dialog, _, _| {
                            let ok = ok.clone();
                            let cancel = cancel.clone();
                            let close = close.clone();
                            let click_cancel = click_cancel.clone();
                            let click_replace = click_replace.clone();
                            dialog
                                .centered()
                                .width(px(460.))
                                .title(t!("workspace.tree_replace_title"))
                                .on_ok(move |_, _, _| {
                                    let _ = ok.try_send(true);
                                    true
                                })
                                .on_cancel(move |_, _, _| {
                                    let _ = cancel.try_send(false);
                                    true
                                })
                                .on_close(move |_, _, _| {
                                    let _ = close.try_send(false);
                                })
                                .child(div().child(display.clone()))
                                .footer(
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(dialog_action_button(
                                            action_button("cancel-save-replace")
                                                .secondary()
                                                .label(t!("common.cancel")),
                                            false,
                                            move |window, cx| {
                                                let _ = click_cancel.try_send(false);
                                                window.close_dialog(cx);
                                            },
                                        ))
                                        .child(
                                            dialog_action_button(
                                                action_button("confirm-save-replace")
                                                    .danger()
                                                    .label(t!("workspace.tree_replace")),
                                                false,
                                                move |window, cx| {
                                                    let _ = click_replace.try_send(true);
                                                    window.close_dialog(cx);
                                                },
                                            )
                                            .initial_focus(true),
                                        ),
                                )
                        });
                    })?;
                    if !rx.recv().await.unwrap_or(false) {
                        return Ok(());
                    }
                }
                cx.background_spawn(async move {
                    target.write(|output| {
                        if let Some(bytes) = buffer {
                            output.write_all(&bytes)?;
                            return Ok(());
                        }
                        if store.has_draft(&repo, &path) {
                            let mut document = Document::open_editor(Some(&repo), &path, &store)?;
                            if document.restored {
                                let markers = document.take_editor_invalid_utf8();
                                let rope = document.into_rope();
                                output
                                    .write_all(&document.encode_editor_buffer(&rope, &markers))?;
                                return Ok(());
                            }
                        }
                        repo.copy_to(&path, output)
                    })
                })
                .await
            }
            .await;
            if let Err(error) = result {
                _ = this.update_in(cx, |this, window, cx| this.show_error(error, window, cx));
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DirectoryStatus {
    Added,
    Changed,
    Conflict,
}

#[derive(Default, PartialEq)]
pub(super) struct TreeStatus {
    files: Arc<crate::git::WorktreeStatus>,
    directories: HashMap<PathBuf, DirectoryStatus>,
}

impl TreeStatus {
    pub(super) fn new(files: Arc<crate::git::WorktreeStatus>) -> Self {
        let mut directories = HashMap::<_, DirectoryStatus>::new();
        for (path, status) in files.iter() {
            let change = match status.code {
                _ if status.conflict => DirectoryStatus::Conflict,
                'A' | '?' => DirectoryStatus::Added,
                _ => DirectoryStatus::Changed,
            };
            for path in std::iter::once(path).chain(status.old_path.iter()) {
                for directory in Path::new(path).ancestors().skip(1) {
                    let entry = directories.entry(directory.to_owned()).or_insert(change);
                    *entry = (*entry).max(change);
                }
            }
        }
        Self { files, directories }
    }

    pub(super) fn from_repositories(
        root: Arc<crate::git::WorktreeStatus>,
        subrepos: Vec<(PathBuf, Arc<crate::git::WorktreeStatus>)>,
    ) -> Self {
        if subrepos.is_empty() {
            return Self::new(root);
        }
        let mut merged = crate::git::WorktreeStatus::new();
        for (path, status) in root.iter() {
            let entry_path = Path::new(path);
            let inside_subrepo = subrepos.iter().any(|(rel, _)| {
                entry_path
                    .strip_prefix(rel)
                    .is_ok_and(|rest| !rest.as_os_str().is_empty())
            });
            if !inside_subrepo {
                merged.insert(path.clone(), status.clone());
            }
        }
        // Apply shallowest to deepest so nested subrepo statuses override enclosing ones.
        let mut subrepos = subrepos;
        subrepos.sort_by_key(|(rel, _)| rel.components().count());
        for (rel, status) in subrepos {
            let prefix = rel
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if prefix.is_empty() {
                continue;
            }
            for (file_path, file_status) in status.iter() {
                let mut prefixed = file_status.clone();
                if let Some(old) = &prefixed.old_path {
                    prefixed.old_path = Some(format!("{prefix}/{old}"));
                }
                merged.insert(format!("{prefix}/{file_path}"), prefixed);
            }
        }
        Self::new(Arc::new(merged))
    }

    pub(super) fn decoration_color(
        &self,
        entry: &Entry,
        colors: Palette,
        cx: &App,
    ) -> Option<Hsla> {
        let code = if entry.directory {
            if let Some(status) = self.directories.get(&entry.path) {
                match status {
                    DirectoryStatus::Added => 'A',
                    DirectoryStatus::Changed => 'M',
                    DirectoryStatus::Conflict => 'U',
                }
            } else if entry.symlink {
                let key = entry.path.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
                let status = self.files.get(&key)?;
                if status.conflict { 'U' } else { status.code }
            } else {
                return None;
            }
        } else {
            let key = entry.path.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
            let status = self.files.get(&key)?;
            if status.conflict { 'U' } else { status.code }
        };
        let mut color = super::git_panel::status_color(code, colors, cx);
        if matches!(code, 'A' | '?') {
            color.s *= 0.55;
        }
        Some(color)
    }
}

#[cfg(test)]
mod tree_status_tests {
    use super::*;
    use crate::git::WorktreeFile;

    #[::core::prelude::v1::test]
    fn merges_subrepo_statuses_and_propagates_to_ancestors() {
        let mut root = crate::git::WorktreeStatus::new();
        let mut modified = WorktreeFile::default();
        modified.code = 'M';
        modified.unstaged = true;
        root.insert("root.rs".to_owned(), modified.clone());
        root.insert("vendor/sub".to_owned(), modified);

        let mut sub = crate::git::WorktreeStatus::new();
        let mut conflict = WorktreeFile::default();
        conflict.code = 'U';
        conflict.conflict = true;
        sub.insert("src/lib.rs".to_owned(), conflict);

        let empty_merged = TreeStatus::from_repositories(Arc::new(root.clone()), Vec::new());
        let plain = TreeStatus::new(Arc::new(root.clone()));
        assert!(empty_merged == plain);

        let merged = TreeStatus::from_repositories(
            Arc::new(root),
            vec![(PathBuf::from("vendor/sub"), Arc::new(sub))],
        );
        assert!(merged.files.contains_key("root.rs"));
        assert_eq!(merged.files["vendor/sub/src/lib.rs"].code, 'U');
        assert_eq!(
            merged.directories.get(Path::new("vendor/sub/src")),
            Some(&DirectoryStatus::Conflict)
        );
        assert_eq!(
            merged.directories.get(Path::new("vendor/sub")),
            Some(&DirectoryStatus::Conflict)
        );
        assert_eq!(
            merged.directories.get(Path::new("vendor")),
            Some(&DirectoryStatus::Conflict)
        );
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
