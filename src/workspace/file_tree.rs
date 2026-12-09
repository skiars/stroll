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
                } else if !row.entry.directory
                    && !row.entry.symlink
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
        RefreshTree
    ]
);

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
            let Some((repo, busy, clipboard, paste, focus)) = workspace
                .read_with(cx, |this, _| {
                    this.repository.clone().map(|repo| {
                        (
                            repo,
                            this.tree_busy || this.tree_edit.is_some(),
                            this.tree_clipboard_available(cx),
                            this.tree_paste_available(cx),
                            this.tree_focus.clone(),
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
                    ))
                    .separator();
            } else if let Some(entry) = &entry
                && !entry.symlink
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
                        .map(|repo| (repo, this.tree_focus.clone()))
                })
                .ok()
                .flatten()
            else {
                return menu;
            };
            let colors = Palette::for_mode(cx.theme().mode);
            let item = tree_action_item(&workspace, &repo, &entry, WorkspaceView::Docs, colors);
            let menu = menu.when(
                entry
                    .as_ref()
                    .is_some_and(|entry| !entry.directory && !entry.symlink),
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
                path_copy_menu(menu.action_context(focus).separator(), &item)
            } else {
                menu
            }
        })
        .shared_layer()
        .into_any_element()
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
            || self.standalone
            || self.tree_edit.is_some()
            || self.confirming_close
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
            &mut self.docs_expanded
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

    pub(super) fn open_tree_file(
        &mut self,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_focus.is_focused(window)
            || self.tree_edit.is_some()
            || self.repository_ui.opening.is_some()
            || self.confirming_close
        {
            return;
        }
        let Some(entry) = self.rows.iter().map(|row| &row.entry).find(|entry| {
            entry.path == self.tree_keyboard_path && !entry.directory && !entry.symlink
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
        if !self.tree_focus.is_focused(window) || self.tree_edit.is_some() || self.rows.is_empty() {
            return;
        }

        let viewport = self.tree_scroll.0.borrow().base_handle.bounds();
        let row_height = self.tree_motion.borrow().row_height();
        let half_page = ((viewport.size.height / row_height) / 2.).max(1.) as usize;
        let mut visible_path = self
            .tree_keyboard_path
            .ancestors()
            .filter_map(|path| self.rows.iter().position(|row| row.entry.path == path));
        let target = match direction {
            NavigateTree::First => Some(0),
            NavigateTree::Last => Some(self.rows.len() - 1),
            _ => match visible_path.next() {
                Some(index) if self.rows[index].entry.path == self.tree_keyboard_path => {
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
        if !self.tree_focus.is_focused(window) || self.tree_edit.is_some() {
            return;
        }
        if let Some(row) = self
            .rows
            .iter()
            .find(|row| row.entry.path == self.tree_keyboard_path)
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
        if self.view != WorkspaceView::Editor || self.tree_busy || self.tree_edit.is_some() {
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
        let entry = self
            .rows
            .iter()
            .find(|row| row.entry.path == self.tree_keyboard_path)
            .map(|row| row.entry.clone());
        if entry.is_some() || matches!(action, TreeAction::Refresh) {
            self.tree_action(action, entry, window, cx);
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
                self.begin_tree_edit(path, directory, None, window, cx)
            }
            TreeAction::Rename | TreeAction::Delete => {
                if self.tree_busy || self.tree_edit.is_some() {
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
                self.tree_reveal = None;
                self.cancel_tree_operation_reveal();
                self.rebuild_tree();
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
        if self.tree_busy || self.tree_edit.is_some() {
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
                        if let Some(edit) = &mut this.tree_edit
                            && edit
                                .error
                                .as_ref()
                                .is_some_and(|error| input.read(cx).value().as_ref() != error.value)
                        {
                            edit.error = None;
                            cx.notify();
                        }
                    }
                    InputEvent::Blur if this.tree_edit.is_some() => {
                        this.finish_tree_edit(window, cx)
                    }
                    _ => {}
                },
            );
        if version.is_none() && !path.as_os_str().is_empty() {
            self.expanded.insert(path.clone());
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
        self.tree_edit = Some(edit);
        cx.notify();
    }

    pub(super) fn finish_tree_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.tree_edit.take()
            && edit.input.read(cx).focus_handle(cx).is_focused(window)
            && let Some(focus) = edit.return_focus
        {
            focus.focus(window, cx);
        }
        self.resume_tree_reveal(window, cx);
        cx.notify();
    }

    fn submit_tree_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.tree_edit.as_mut().filter(|_| !self.tree_busy) else {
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
                let parts = || name.split(|ch| ch == '/' || cfg!(windows) && ch == '\\');
                if !parts().all(valid_name) {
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
                        directory: edit.directory,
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
                        .child(dialog_action_button(
                            action_button("confirm-file-delete")
                                .danger()
                                .label(t!("workspace.tree_delete")),
                            false,
                            move |window, cx| {
                                window.close_dialog(cx);
                                confirm(window, cx);
                            },
                        )),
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
        if let Some(edit) = &mut self.tree_edit {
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
                            && !this.confirming_close
                            && this.tree_edit.as_ref().is_some_and(|edit| {
                                edit.input.read(cx).focus_handle(cx).is_focused(window)
                            });
                        if editing {
                            this.tree_reveal = None;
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
                            this.tree_operation_reveal =
                                Some(repo_sync::TreeOperationReveal::new(&target));
                            if !open {
                                this.tree_focus.focus(window, cx);
                            }
                        } else if deleted
                            && this.view == WorkspaceView::Editor
                            && this.session.panels.editor_tree
                            && !window.has_active_dialog(cx)
                            && !this.locator.open
                            && !this.repository_overlay_open()
                            && !this.confirming_close
                        {
                            this.tree_focus.focus(window, cx);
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
                        if let Some(edit) = &mut this.tree_edit {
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
        if self.standalone {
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
                    self.source_resources(&target).configure_editor(&target, cx);
                    let old_syntax = self.associated_highlight(&path).map(|(_, syntax)| syntax);
                    let new_syntax = self.associated_highlight(&target).map(|(_, syntax)| syntax);
                    let syntax_changed = old_syntax != new_syntax;
                    file.editor.update(cx, |editor, cx| {
                        let language = self.source_language(&target, editor.text());
                        let language_changed = editor.language_name() != language;
                        if language_changed {
                            editor.set_highlighter(language, cx);
                        }
                        if syntax_changed {
                            editor.set_highlighter_factory(
                                source_highlighter_factory(new_syntax),
                                cx,
                            );
                            editor.apply_highlighter_fold_candidates(Vec::new(), cx);
                        }
                        if syntax_changed || language_changed {
                            editor.prepare_language(window, cx);
                        }
                    });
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
        self.tree_keyboard_path = map(&self.tree_keyboard_path);
        self.expanded = self.expanded.iter().map(|path| map(path)).collect();
        self.docs_expanded = self.docs_expanded.iter().map(|path| map(path)).collect();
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
        self.session_revision += 1;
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
        if self.tree_keyboard_path.starts_with(target) {
            self.tree_keyboard_path =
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
        self.tree_reveal = None;
        self.docs_tree_reveal = None;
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
        self.docs_expanded.retain(|path| !path.starts_with(target));
        self.tree_selected = self
            .tabs
            .active()
            .filter(|path| !path.is_absolute() && !untitled::is_untitled(path))
            .map(Path::to_owned);
        if previous.as_deref() != self.tabs.active() {
            self.restore_active_file_preserving_tree(window, cx);
        }
        self.session_revision += 1;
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
                                        .child(dialog_action_button(
                                            action_button("confirm-save-replace")
                                                .danger()
                                                .label(t!("workspace.tree_replace")),
                                            false,
                                            move |window, cx| {
                                                let _ = click_replace.try_send(true);
                                                window.close_dialog(cx);
                                            },
                                        )),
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

    pub(super) fn decoration_color(
        &self,
        entry: &Entry,
        colors: Palette,
        cx: &App,
    ) -> Option<Hsla> {
        let code = if entry.directory {
            match self.directories.get(&entry.path)? {
                DirectoryStatus::Added => 'A',
                DirectoryStatus::Changed => 'M',
                DirectoryStatus::Conflict => 'U',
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

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    const COPY_RELATIVE_PATH_KEY: &str = if cfg!(target_os = "macos") {
        "alt-cmd-shift-c"
    } else {
        "ctrl-shift-c"
    };
    const COPY_RELATIVE_PATH_HINT: &str = if cfg!(target_os = "macos") {
        "kbd:alt-cmd-shift-c"
    } else {
        "kbd:ctrl-shift-c"
    };

    #[::core::prelude::v1::test]
    fn tree_directories_use_added_color_when_all_changes_are_additions() {
        use crate::git::WorktreeFile;

        let files = [
            ("new/staged.txt", 'A', None, false),
            ("new/nested/untracked.txt", '?', None, false),
            ("mixed/added.txt", 'A', None, false),
            ("mixed/modified.txt", 'M', None, false),
            ("conflicted/added.txt", 'A', None, false),
            ("conflicted/nested/conflict.txt", 'U', None, true),
            (
                "moved-to/renamed.txt",
                'R',
                Some("moved-from/renamed.txt"),
                false,
            ),
            ("moved-from/added.txt", '?', None, false),
        ]
        .into_iter()
        .map(|(path, code, old_path, conflict)| {
            let mut status = WorktreeFile::default();
            status.code = code;
            status.old_path = old_path.map(str::to_owned);
            status.conflict = conflict;
            (path.to_owned(), status)
        })
        .collect();
        let status = TreeStatus::new(Arc::new(files));

        TestAppContext::single().update(|cx| {
            gpui_component::init(cx);
            let colors = Palette::for_mode(cx.theme().mode);
            let mut added = cx.theme().success;
            added.s *= 0.55;
            for (path, color) in [
                ("new", Some(added)),
                ("new/nested", Some(added)),
                ("mixed", Some(colors.warning)),
                ("conflicted", Some(cx.theme().danger)),
                ("moved-from", Some(colors.warning)),
                ("moved-to", Some(colors.warning)),
                ("clean", None),
            ] {
                let directory = Entry {
                    path: path.into(),
                    directory: true,
                    symlink: false,
                    ignored: false,
                };
                assert_eq!(
                    status.decoration_color(&directory, colors, cx),
                    color,
                    "{path}"
                );
            }
        });
    }

    fn test_repository_location(root: PathBuf) -> PathBuf {
        match env::var("STROLL_TEST_WORKSPACE_SSH_AUTHORITY") {
            Ok(authority) => PathBuf::from(format!("ssh://{authority}{}", root.display())),
            Err(_) => root,
        }
    }

    #[track_caller]
    fn settle(
        visual: &mut VisualTestContext,
        workspace: &Entity<Workspace>,
        ready: impl Fn(&Workspace) -> bool,
    ) {
        settle_with_frame_step(visual, workspace, crate::git::watch::DEBOUNCE, ready);
    }

    fn draw_tree_frame(visual: &mut VisualTestContext, step: Duration) {
        visual.executor().advance_clock(step);
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }

    #[track_caller]
    fn settle_with_frame_step(
        visual: &mut VisualTestContext,
        workspace: &Entity<Workspace>,
        step: Duration,
        ready: impl Fn(&Workspace) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            draw_tree_frame(visual, step);
            if visual.update(|_, cx| ready(workspace.read(cx))) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "workspace did not settle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "linux")]
    fn watched_tree(
        fixture: &tempfile::TempDir,
        view: WorkspaceView,
    ) -> Result<(PathBuf, Entity<Workspace>, VisualTestContext)> {
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("a/nested"))?;
        fs::write(root.join("a/nested/deep.md"), "# Nested\n")?;
        for index in 0..4 {
            fs::write(root.join(format!("a/child-{index}.md")), "# Child\n")?;
        }
        for index in 0..45 {
            fs::write(root.join(format!("row-{index:02}.md")), "# Page\n")?;
        }
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Workspace::with_config(store, config, view, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(560.)));
        visual.update(|window, cx| {
            cx.set_smooth_scrolling(false);
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            this.repository_watch_active
                && !this.workspace_refreshing
                && (view != WorkspaceView::Docs
                    || (this.docs_tree_complete
                        && !this.docs_tree_loading
                        && this.doc_loading.is_none()))
                && tree_row(this, "row-44.md").is_some()
        });
        Ok((root, workspace, visual.clone()))
    }

    #[cfg(target_os = "linux")]
    fn tree_row<'a>(workspace: &'a Workspace, path: &str) -> Option<&'a TreeRow> {
        workspace
            .rows
            .iter()
            .find(|row| row.entry.path == Path::new(path))
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn repository_updates_anchor_the_scrolled_file_tree() -> Result<()> {
        for view in [WorkspaceView::Editor, WorkspaceView::Docs] {
            let fixture = tempfile::tempdir()?;
            let (root, workspace, mut visual) = watched_tree(&fixture, view)?;
            let first = visual.debug_bounds("workspace-tree-row:row-00.md").unwrap();
            let initial_offset = px(-344.);
            visual.simulate_event(ScrollEvent {
                position: first.center(),
                delta: ScrollDelta::Pixels(point(px(0.), initial_offset)),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            });
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree("row-15.md".into(), window, cx)
                });
            });
            draw_tree_frame(&mut visual, Duration::ZERO);
            let id = "workspace-tree-row:row-15.md";
            let before = visual.debug_bounds(id).unwrap();
            let offset = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .tree_scroll
                        .0
                        .borrow()
                        .base_handle
                        .offset()
                        .y
                })
            };
            assert_eq!(offset(&mut visual), initial_offset);

            let added = "00-external.md";
            fs::write(root.join(added), "# Added above the viewport\n")?;
            settle(&mut visual, &workspace, |this| {
                tree_row(this, added).is_some()
            });
            assert_eq!(visual.debug_bounds(id), Some(before), "{view:?}");
            assert_eq!(
                offset(&mut visual),
                initial_offset - tree_motion::ROW_HEIGHT
            );
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert_eq!(this.tree_keyboard_path, Path::new("row-15.md"));
                assert!(this.tree_focus.is_focused(window));
            });

            fs::remove_file(root.join(added))?;
            settle(&mut visual, &workspace, |this| {
                tree_row(this, added).is_none()
            });
            assert_eq!(visual.debug_bounds(id), Some(before), "{view:?}");
            assert_eq!(offset(&mut visual), initial_offset);

            // Delete the partially visible anchor and keep the next surviving row in place.
            let top = visual.update(|_, cx| {
                let index = (-initial_offset / tree_motion::ROW_HEIGHT) as usize;
                workspace.read(cx).rows[index].entry.path.clone()
            });
            fs::remove_file(root.join(&top))?;
            settle(&mut visual, &workspace, |this| {
                this.rows.iter().all(|row| row.entry.path != top)
            });
            assert_eq!(visual.debug_bounds(id), Some(before), "{view:?}");
            assert_eq!(
                offset(&mut visual),
                initial_offset + tree_motion::ROW_HEIGHT
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn repository_refresh_preserves_an_expanding_tree_animation() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let (root, workspace, mut visual) = watched_tree(&fixture, WorkspaceView::Editor)?;
        let id = "workspace-tree-row:row-00.md";
        let initial = visual.debug_bounds(id).unwrap().top();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.toggle_tree_directory("a".into(), window, cx)
            });
        });
        settle_with_frame_step(&mut visual, &workspace, Duration::ZERO, |this| {
            tree_row(this, "a/child-3.md").is_some()
        });
        assert_eq!(visual.debug_bounds(id).unwrap().top(), initial);

        draw_tree_frame(&mut visual, Duration::from_millis(60));
        let during = visual.debug_bounds(id).unwrap().top();
        let end = initial + 5. * tree_motion::ROW_HEIGHT;
        assert!(during > initial && during < end);

        // Complete an unrelated refresh without advancing the animation clock.
        let added = "zz-external.md";
        fs::write(root.join(added), "# Added below the viewport\n")?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.refresh_tree_paths([PathBuf::new()], window, cx);
            });
        });
        settle_with_frame_step(&mut visual, &workspace, Duration::ZERO, |this| {
            tree_row(this, added).is_some()
        });
        assert_eq!(visual.debug_bounds(id).unwrap().top(), during);
        draw_tree_frame(&mut visual, Duration::from_millis(45));
        let continued = visual.debug_bounds(id).unwrap().top();
        assert!(continued > during && continued < end);
        draw_tree_frame(&mut visual, Duration::from_millis(75));
        assert_eq!(visual.debug_bounds(id).unwrap().top(), end);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn tree_rows_keep_their_position_at_fractional_zoom_when_motion_ends() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let (_, workspace, mut visual) = watched_tree(&fixture, WorkspaceView::Editor)?;
        visual.simulate_scale_factor_change(1.);
        let row_height = visual.update(|window, cx| {
            window.set_ui_scale(0.8, cx);
            assert!((window.scale_factor() - 0.8).abs() < f32::EPSILON);
            window.pixel_snap(tree_motion::ROW_HEIGHT)
        });
        assert_ne!(row_height, tree_motion::ROW_HEIGHT);
        draw_tree_frame(&mut visual, Duration::ZERO);

        let id = "workspace-tree-row:row-12.md";
        let closed = visual.debug_bounds(id).unwrap().top();
        for (expanded, target) in [(true, closed + 5. * row_height), (false, closed)] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.toggle_tree_directory("a".into(), window, cx);
                });
            });
            settle_with_frame_step(&mut visual, &workspace, Duration::ZERO, |this| {
                tree_row(this, "a/child-3.md").is_some() == expanded
            });
            draw_tree_frame(&mut visual, Duration::from_millis(179));
            let before_end = visual.debug_bounds(id).unwrap().top();
            draw_tree_frame(&mut visual, Duration::from_millis(1));
            let after_end = visual.debug_bounds(id).unwrap().top();
            assert_eq!(before_end, after_end, "expanded: {expanded}");
            assert!(
                (after_end - target).abs() < px(0.01),
                "{after_end} vs {target}"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn externally_renamed_tree_keeps_expanded_descendants_in_the_first_frame() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let (root, workspace, mut visual) = watched_tree(&fixture, WorkspaceView::Editor)?;
        for path in ["a", "a/nested"] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.toggle_tree_directory(path.into(), window, cx);
                });
            });
            let child = if path == "a" {
                "a/nested"
            } else {
                "a/nested/deep.md"
            };
            settle(&mut visual, &workspace, |this| {
                tree_row(this, child).is_some()
            });
            draw_tree_frame(&mut visual, Duration::from_millis(180));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.focus_tree("a/nested/deep.md".into(), window, cx);
            });
        });
        draw_tree_frame(&mut visual, Duration::ZERO);
        let old = "workspace-tree-row:a/nested/deep.md";
        let before = visual.debug_bounds(old).unwrap();
        fs::rename(root.join("a"), root.join("renamed"))?;
        settle_with_frame_step(&mut visual, &workspace, Duration::from_millis(16), |this| {
            tree_row(this, "renamed").is_some()
        });
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            for path in ["renamed", "renamed/nested"] {
                assert!(tree_row(this, path).unwrap().expanded);
            }
            assert_eq!(this.tree_keyboard_path, Path::new("renamed/nested/deep.md"));
            assert!(this.tree_focus.is_focused(window));
        });
        assert_eq!(visual.debug_bounds(old), None);
        assert_eq!(
            visual.debug_bounds("workspace-tree-row:renamed/nested/deep.md"),
            Some(before)
        );
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn document_tree_keyboard_navigation_and_open_reveal() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("guide/nested"))?;
        fs::write(root.join("README.md"), "# Project\n")?;
        for index in 0..40 {
            fs::write(root.join(format!("guide/nested/{index:02}.md")), "# Page\n")?;
        }
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q", "--"])
                .arg(&root)
                .status()?
                .success()
        );

        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view =
                cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Docs, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        let visual = &mut visual;
        visual.simulate_resize(size(px(900.), px(500.)));
        visual.update(|window, cx| {
            window.activate_window();
            cx.set_reduce_motion(true);
            workspace.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });

        let document_is_open = |this: &Workspace, path: &str| {
            this.doc.is_some()
                && this.doc_loading.is_none()
                && this.session.document.as_deref() == Some(Path::new(path))
        };
        let assert_visible = |visual: &mut VisualTestContext, selector: &'static str| {
            let row = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"));
            let viewport = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .tree_scroll
                    .0
                    .borrow()
                    .base_handle
                    .bounds()
            });
            assert!(row.top() >= viewport.top() && row.bottom() <= viewport.bottom());
        };

        settle(visual, &workspace, |this| {
            this.docs_tree_complete && document_is_open(this, "README.md")
        });
        let guide = visual.debug_bounds("workspace-tree-row:guide").unwrap();
        visual.simulate_click(guide.center(), Modifiers::default());
        visual.simulate_keystrokes("right right right");
        let assert_context =
            |visual: &mut VisualTestContext, index: usize, selector: &'static str| {
                settle(visual, &workspace, |_| true);
                let row = visual.debug_bounds(selector).unwrap();
                let viewport = visual.debug_bounds("workspace-file-tree-viewport").unwrap();
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    let row_height = tree_motion::row_height(window);
                    assert_eq!(
                        this.tree_keyboard_path,
                        PathBuf::from(format!("guide/nested/{index:02}.md"))
                    );
                    assert!(row.top() - viewport.top() >= row_height * 4. - px(1.));
                    assert!(viewport.bottom() - row.bottom() >= row_height * 2. - px(1.));
                });
            };
        visual.simulate_keystrokes(&["down"; 20].join(" "));
        assert_context(visual, 20, "workspace-tree-row:guide/nested/20.md");
        visual.simulate_keystrokes(&["up"; 10].join(" "));
        assert_context(visual, 10, "workspace-tree-row:guide/nested/10.md");
        visual.simulate_keystrokes(&["down"; 29].join(" "));
        settle(visual, &workspace, |_| true);
        let target = "guide/nested/39.md";
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(this.tree_focus.is_focused(window));
            assert_eq!(this.tree_keyboard_path, Path::new(target));
            assert!(document_is_open(this, "README.md"));
        });
        assert_visible(visual, "workspace-tree-row:guide/nested/39.md");

        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| document_is_open(this, target));
        visual.simulate_keystrokes("up space");
        settle(visual, &workspace, |this| {
            document_is_open(this, "guide/nested/38.md")
        });

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.focus.focus(window, cx);
                this.set_file_tree_visible(false);
                this.toggle_tree_directory("guide".into(), window, cx);
                this.docs_tree = Rc::new(DocumentTree::from_paths(vec!["README.md".into()]));
                this.docs_tree_complete = false;
                this.docs_tree_dirty = true;
                this.rebuild_tree();
                this.follow_document_link(Path::new("README.md"), target, window, cx);
            });
        });
        settle(visual, &workspace, |this| document_is_open(this, target));
        let show = visual.debug_bounds("show-file-tree").unwrap();
        visual.simulate_click(show.center(), Modifiers::default());
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert_eq!(this.docs_tree_reveal.as_deref(), Some(Path::new(target)));
                this.load_docs_tree(window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.docs_tree_complete && this.docs_tree_reveal.is_none()
        });
        assert_visible(visual, "workspace-tree-row:guide/nested/39.md");
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(!this.tree_focus.is_focused(window));
            assert!(this.docs_expanded.contains(Path::new("guide")));
            assert!(this.docs_expanded.contains(Path::new("guide/nested")));
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_and_docs_tree_horizontal_scroll() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("a"))?;
        for index in 0..26 {
            fs::write(root.join(format!("a/{index:02}.md")), "# Page\n")?;
        }
        let long_path = format!("a/zz-{}.md", "long-file-name-".repeat(6));
        fs::write(root.join(&long_path), "# Long title\n")?;
        fs::write(root.join("README.md"), "# Project\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config_path = fixture.path().join("config.toml");
        let config = ConfigFile::load(Some(config_path.clone()));
        assert!(!config.current().appearance.file_tree_horizontal_scroll);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(560.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });

        let configure = |visual: &mut VisualTestContext, enabled| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let previous = this.config.clone();
                    let mut config = previous.current().clone();
                    config.appearance.file_tree_horizontal_scroll = enabled;
                    this.config.save(config).unwrap();
                    this.apply_config(&previous, window, cx);
                    cx.notify();
                });
            });
            settle(visual, &workspace, |_| true);
        };
        let offsets = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                point(
                    this.tree_horizontal.handle.offset().x,
                    this.tree_scroll.0.borrow().base_handle.offset().y,
                )
            })
        };
        let click_side = |visual: &mut VisualTestContext, position, direction| {
            let button = MouseButton::Navigate(direction);
            visual.simulate_mouse_down(position, button, Modifiers::none());
            visual.simulate_mouse_up(position, button, Modifiers::none());
        };
        let scroll = |visual: &mut VisualTestContext, position, delta, source| {
            visual.simulate_event(ScrollEvent {
                position,
                delta,
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                source,
            });
            settle(visual, &workspace, |_| true);
        };

        for view in [WorkspaceView::Editor, WorkspaceView::Docs] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.switch_view(view, window, cx));
            });
            settle(visual, &workspace, |this| {
                (view != WorkspaceView::Docs || this.docs_tree_complete)
                    && this.rows.iter().any(|row| row.entry.path == Path::new("a"))
            });
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.toggle_tree_directory("a".into(), window, cx)
                });
            });
            settle(visual, &workspace, |this| {
                this.rows
                    .iter()
                    .any(|row| row.entry.path == Path::new(&long_path))
            });

            let row_id = "workspace-tree-row:a/00.md";
            let initial = visual.debug_bounds(row_id).unwrap();
            let pointer = point(initial.left() + px(80.), initial.center().y);
            click_side(visual, pointer, NavigationDirection::Forward);
            assert_eq!(offsets(visual).x, px(0.));
            assert_eq!(visual.debug_bounds(row_id), Some(initial));

            configure(visual, true);
            let max =
                visual.update(|_, cx| workspace.read(cx).tree_horizontal.handle.max_offset().x);
            assert!(max > SIDE_BUTTON_SCROLL_STEP * 2.);
            let before = visual.debug_bounds(row_id).unwrap();
            assert!(before.size.width > initial.size.width);

            visual.update(|_, cx| cx.set_smooth_scrolling(false));
            click_side(visual, pointer, NavigationDirection::Forward);
            assert_eq!(offsets(visual), point(-SIDE_BUTTON_SCROLL_STEP, px(0.)));
            click_side(visual, pointer, NavigationDirection::Back);
            assert_eq!(offsets(visual), point(px(0.), px(0.)));

            visual.update(|_, cx| cx.set_smooth_scrolling(true));
            click_side(visual, pointer, NavigationDirection::Forward);
            let during = offsets(visual).x;
            assert!(during > -SIDE_BUTTON_SCROLL_STEP && during <= px(0.));
            for _ in 0..40 {
                visual.executor().advance_clock(Duration::from_millis(16));
                visual.update(|window, cx| window.simulate_next_frame(cx));
            }
            settle(visual, &workspace, |_| true);
            assert_eq!(offsets(visual), point(-SIDE_BUTTON_SCROLL_STEP, px(0.)));
            let after = visual.debug_bounds(row_id).unwrap();
            assert_eq!(after.left(), before.left() - SIDE_BUTTON_SCROLL_STEP);
            assert_eq!(after.top(), before.top());

            scroll(
                visual,
                pointer,
                ScrollDelta::Pixels(point(px(0.), -6. * tree_motion::ROW_HEIGHT)),
                ScrollSource::Pointer,
            );
            let pinned_id = "workspace-tree-sticky-row:a";
            let pinned = visual.debug_bounds(pinned_id).unwrap();
            let y = offsets(visual).y;
            assert!(y < px(0.));
            let pinned_pointer = point(pointer.x, pinned.center().y);
            visual.update(|_, cx| cx.set_smooth_scrolling(false));
            click_side(visual, pinned_pointer, NavigationDirection::Back);
            settle(visual, &workspace, |_| true);
            assert_eq!(offsets(visual), point(px(0.), y));
            scroll(
                visual,
                pinned_pointer,
                ScrollDelta::Lines(point(-3., 0.)),
                ScrollSource::Pointer,
            );
            assert_eq!(offsets(visual), point(px(-15.), y));
            scroll(
                visual,
                pinned_pointer,
                ScrollDelta::Pixels(point(px(-84.), px(0.))),
                ScrollSource::PreciseWheel,
            );
            assert_eq!(offsets(visual), point(px(-36.), y));
            scroll(
                visual,
                pinned_pointer,
                ScrollDelta::Pixels(point(px(12.), px(0.))),
                ScrollSource::Pointer,
            );
            assert_eq!(offsets(visual), point(-SIDE_BUTTON_SCROLL_STEP, y));
            assert_eq!(
                visual.debug_bounds(pinned_id).unwrap().left(),
                pinned.left()
            );

            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.toggle_tree_directory("a".into(), window, cx)
                });
            });
            settle(visual, &workspace, |this| {
                this.tree_horizontal.handle.max_offset().x == px(0.)
            });
            assert_eq!(offsets(visual).x, px(0.));
            assert!(
                ConfigFile::load(Some(config_path.clone()))
                    .current()
                    .appearance
                    .file_tree_horizontal_scroll
            );
            configure(visual, false);
        }
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_and_docs_tree_sticky_scroll() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        for directory in ["a/b", "a/c"] {
            fs::create_dir_all(root.join(directory))?;
            for index in 0..30 {
                fs::write(
                    root.join(directory).join(format!("{index:02}.md")),
                    "# Page\n",
                )?;
            }
        }
        fs::write(root.join("README.md"), "# Project\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config_path = fixture.path().join("config.toml");
        fs::write(&config_path, "[appearance]\ngradient_title_bar = true\n")?;
        let config = ConfigFile::load(Some(config_path.clone()));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(560.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });

        let scroll = |visual: &mut VisualTestContext, position, rows: f32| {
            visual.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), -tree_motion::ROW_HEIGHT * rows)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            });
            settle(visual, &workspace, |_| true);
        };
        for (view, mode) in [
            (WorkspaceView::Editor, ThemeMode::Light),
            (WorkspaceView::Docs, ThemeMode::Dark),
        ] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.switch_view(view, window, cx));
                cx.set_reduce_motion(true);
            });
            settle(visual, &workspace, |this| {
                (view != WorkspaceView::Docs || this.docs_tree_complete)
                    && this.rows.iter().any(|row| row.entry.path == Path::new("a"))
            });
            for (folder, child) in [("a", "a/b"), ("a/b", "a/b/00.md"), ("a/c", "a/c/00.md")] {
                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.toggle_tree_directory(folder.into(), window, cx);
                    });
                });
                settle(visual, &workspace, |this| {
                    this.rows
                        .iter()
                        .any(|row| row.entry.path == Path::new(child))
                });
            }
            let root_id = "workspace-tree-sticky-row:a";
            let b_id = "workspace-tree-sticky-row:a/b";
            let c_id = "workspace-tree-sticky-row:a/c";
            let b_icon_id = "workspace-tree-sticky-collapse:a/b";
            visual.update(|window, cx| {
                apply_theme(mode, cx);
                window.draw(cx).clear(cx);
            });
            assert!(visual.debug_bounds(root_id).is_none());
            let initial = visual.debug_bounds("workspace-tree-row:a").unwrap();
            scroll(visual, initial.center(), 6.);
            let pinned_root = visual.debug_bounds(root_id).unwrap();
            let pinned_b = visual.debug_bounds(b_id).unwrap();
            assert_eq!(pinned_root.top(), initial.top());
            assert_eq!(pinned_b.top(), initial.bottom());
            let folder = visual.debug_bounds(b_icon_id).unwrap();
            assert_eq!(folder.left(), initial.left() + tree_indent(1));
            assert_eq!(pinned_b.left(), folder.right() + px(5.));
            assert!(visual.debug_bounds(c_id).is_none());

            visual.simulate_mouse_down(pinned_b.center(), MouseButton::Right, Modifiers::default());
            visual.simulate_mouse_up(pinned_b.center(), MouseButton::Right, Modifiers::default());
            settle(visual, &workspace, |_| true);
            assert!(visual.debug_bounds("popup-menu-surface").is_some());
            if view == WorkspaceView::Docs {
                visual.simulate_keystrokes("up up enter");
                settle(visual, &workspace, |_| true);
                assert_eq!(
                    visual
                        .read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some("a/b")
                );
            } else {
                visual.simulate_keystrokes("escape");
                settle(visual, &workspace, |_| true);
            }

            visual.update(|window, _| {
                let scale = window.scale_factor();
                let quads = window.painted_quads();
                let guide_x = initial.left() + px(TREE_GUTTER + 7.);
                let seam = pinned_b.bottom();
                let guide = ProjectGradient::controls(Palette::for_mode(mode), mode)
                    .muted
                    .opacity(0.35);
                for y in [seam - px(4.), seam] {
                    let dash = Bounds::new(point(guide_x, y), size(px(1.), px(2.))).scale(scale);
                    assert!(
                        quads.iter().any(|quad| {
                            quad.bounds == dash && quad.background.as_solid() == Some(guide)
                        }),
                        "missing {mode:?} guide dash at {y:?}"
                    );
                }
                let shadow_bounds = Bounds::new(
                    point(initial.left(), seam),
                    size(initial.size.width, px(5.)),
                )
                .scale(scale);
                let sticky_bounds = Bounds::from_corners(
                    point(initial.left(), pinned_root.top()),
                    point(initial.right(), seam),
                )
                .scale(scale);
                let background = quads
                    .iter()
                    .find(|quad| {
                        quad.bounds.size.height == px(120.).scale(scale)
                            && quad.bounds.left() == sticky_bounds.left()
                            && quad.content_mask.bounds.left() == sticky_bounds.left()
                            && quad.content_mask.bounds.right() == sticky_bounds.right()
                            && quad.content_mask.bounds.top() < sticky_bounds.top()
                            && quad.background.as_solid().is_none()
                    })
                    .expect("project gradient behind the scrolling file tree");
                assert!(
                    quads.iter().any(|quad| {
                        quad.bounds == background.bounds
                            && quad.background == background.background
                            && quad.content_mask.bounds == sticky_bounds
                    }),
                    "sticky rows should repaint the project gradient at the same coordinates"
                );
                let black = Hsla::black();
                let opacity = if mode.is_dark() { 0.24 } else { 0.07 };
                let shadow = linear_gradient(
                    180.,
                    linear_color_stop(black.opacity(opacity), 0.),
                    linear_color_stop(black.opacity(0.), 1.),
                );
                assert!(
                    quads
                        .iter()
                        .any(|quad| { quad.bounds == shadow_bounds && quad.background == shadow }),
                    "missing {mode:?} shadow"
                );
                assert!(
                    !quads.iter().any(|quad| {
                        quad.bounds.size.width == shadow_bounds.size.width
                            && quad.bounds.size.height.0 == scale
                            && (quad.bounds.bottom() == shadow_bounds.top()
                                || quad.bounds.top() == shadow_bounds.top())
                    }),
                    "unexpected divider at the {mode:?} seam"
                );
            });

            let seam = pinned_b.center().y;
            for position in [
                folder.center(),
                pinned_b.center(),
                point(initial.left() + px(4.), seam),
                point(folder.right() + px(2.), seam),
            ] {
                visual.simulate_mouse_move(position, None, Modifiers::default());
                visual.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    let row = Bounds::new(point(initial.left(), pinned_b.top()), initial.size)
                        .scale(window.scale_factor());
                    let hover = Palette::for_mode(mode).hover;
                    assert!(
                        window.painted_quads().iter().any(|quad| {
                            quad.bounds == row && quad.background.as_solid() == Some(hover)
                        }),
                        "missing full-row hover at {position:?} in {mode:?}"
                    );
                });
            }

            visual.simulate_resize(size(px(900.), px(238.)));
            settle(visual, &workspace, |_| true);
            assert!(visual.debug_bounds(root_id).is_none());
            assert_eq!(visual.debug_bounds(b_id).unwrap().top(), initial.top());
            assert_eq!(
                visual.debug_bounds(b_icon_id).unwrap().left(),
                folder.left()
            );
            visual.simulate_resize(size(px(900.), px(560.)));
            settle(visual, &workspace, |_| true);

            scroll(visual, pinned_root.center(), 24.5);
            assert!(visual.debug_bounds(b_id).is_some());
            assert!(visual.debug_bounds(c_id).is_none());
            scroll(visual, pinned_root.center(), 4.5);
            assert_eq!(visual.debug_bounds(root_id), Some(pinned_root));
            assert!(visual.debug_bounds(b_id).is_none());
            let sticky_c = visual.debug_bounds(c_id).unwrap();
            visual.simulate_click(sticky_c.center(), Modifiers::default());
            settle(visual, &workspace, |this| {
                this.tree_keyboard_path == Path::new("a/c")
            });
            let c = visual.debug_bounds("workspace-tree-row:a/c").unwrap();
            assert!(c.top() >= pinned_root.bottom());
            assert!(visual.debug_bounds(c_id).is_none());
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert!(this.tree_focus.is_focused(window));
                assert!(
                    this.rows
                        .iter()
                        .any(|row| { row.entry.path == Path::new("a/c") && row.expanded })
                );
            });

            scroll(visual, c.center(), 18.);
            visual.update(|_, cx| cx.set_reduce_motion(false));
            let collapse = visual
                .debug_bounds("workspace-tree-sticky-collapse:a/c")
                .unwrap();
            let offset = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .tree_scroll
                        .0
                        .borrow()
                        .base_handle
                        .offset()
                        .y
                })
            };
            let before = offset(visual);
            visual.simulate_click(collapse.center(), Modifiers::default());
            draw_tree_frame(visual, Duration::ZERO);
            assert_eq!(
                offset(visual),
                before,
                "{view:?} collapse snapped the viewport"
            );
            let mut previous = before;
            for _ in 0..12 {
                draw_tree_frame(visual, Duration::from_millis(16));
                let current = offset(visual);
                assert!(current >= previous, "{view:?} reveal reversed direction");
                previous = current;
            }
            assert!(previous > before);
            visual.update(|_, cx| {
                assert!(
                    workspace
                        .read(cx)
                        .rows
                        .iter()
                        .any(|row| { row.entry.path == Path::new("a/c") && !row.expanded })
                );
            });
            assert!(visual.debug_bounds(c_id).is_none());
            assert!(visual.debug_bounds("workspace-tree-row:a/c").is_some());

            if view == WorkspaceView::Editor {
                // A short viewport gives the nested folder the only sticky slot.
                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.toggle_tree_directory("a/c".into(), window, cx);
                    });
                });
                settle(visual, &workspace, |this| {
                    this.rows
                        .iter()
                        .any(|row| row.entry.path == Path::new("a/c/00.md"))
                });
                visual.simulate_resize(size(px(900.), px(238.)));
                let list = initial.center();
                scroll(visual, list, -100.);
                scroll(visual, list, 6.);
                assert!(visual.debug_bounds(root_id).is_none());
                let collapse = visual.debug_bounds(b_icon_id).unwrap();
                visual.simulate_click(collapse.center(), Modifiers::default());
                draw_tree_frame(visual, Duration::ZERO);
                draw_tree_frame(visual, Duration::from_millis(200));
                let parent = visual
                    .debug_bounds(root_id)
                    .or_else(|| visual.debug_bounds("workspace-tree-row:a"))
                    .unwrap();
                let folder = visual.debug_bounds("workspace-tree-row:a/b").unwrap();
                assert!(folder.top() >= parent.bottom());
                visual.simulate_resize(size(px(900.), px(560.)));
            }
        }

        let root_id = "workspace-tree-sticky-row:a";
        let b_id = "workspace-tree-sticky-row:a/b";
        let top = visual.debug_bounds(root_id).unwrap();
        scroll(visual, top.center(), -14.);
        assert!(visual.debug_bounds(b_id).is_some());
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                let mut config = this.config.current().clone();
                config.appearance.file_tree_sticky_scroll = false;
                this.config.save(config).unwrap();
                cx.notify();
            });
        });
        settle(visual, &workspace, |_| true);
        assert!(visual.debug_bounds(root_id).is_none());
        assert!(visual.debug_bounds(b_id).is_none());
        assert!(
            !ConfigFile::load(Some(config_path))
                .current()
                .appearance
                .file_tree_sticky_scroll
        );
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn file_tree_opens_noneditable_tabs_without_an_editor_buffer() -> Result<()> {
        use crate::repository::{FileReadIssue, MAX_FILE_BYTES};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let binary = Path::new("program");
        let encoded = Path::new("utf16.txt");
        let large = Path::new("large.txt");
        let elf = Path::new("large-program");
        let script = Path::new("script");
        fs::write(root.join(binary), b"\0binary")?;
        fs::write(root.join(encoded), b"\xff\xfeA\0")?;
        fs::write(root.join(elf), b"\x7fELF\x02\x01")?;
        fs::OpenOptions::new()
            .write(true)
            .open(root.join(elf))?
            .set_len(MAX_FILE_BYTES + 1)?;
        fs::write(root.join(script), "#!/bin/sh\nexit 0\n")?;
        let mut text_file = fs::File::create(root.join(large))?;
        for _ in 0..MAX_FILE_BYTES / 4096 {
            text_file.write_all(&[b'x'; 4096])?;
        }
        text_file.write_all(b"\n")?;
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(620.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                )
            });
        });
        settle(visual, &workspace, |this| {
            this.file_formats.get(elf) == Some(&file_icons::KnownFormat::Binary)
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(
                this.file_formats.get(binary),
                Some(&file_icons::KnownFormat::Binary)
            );
            assert!(!this.file_formats.contains_key(script));
            assert!(this.tabs.paths().is_empty());
        });

        for (selector, path, expected) in [
            ("workspace-tree-row:program", binary, FileReadIssue::Binary),
            (
                "workspace-tree-row:utf16.txt",
                encoded,
                FileReadIssue::Utf16,
            ),
            (
                "workspace-tree-row:large-program",
                elf,
                FileReadIssue::Binary,
            ),
        ] {
            let position = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(position, Modifiers::default());
            settle(visual, &workspace, |this| {
                this.active_file_information()
                    .is_some_and(|(active, _)| active == path)
            });
            assert!(visual.debug_bounds("editor-file-information").is_some());
            assert!(visual.debug_bounds("workspace-editor").is_none());
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    assert_eq!(this.active_file_information().unwrap().1.issue, expected);
                    assert!(!this.tab_is_dirty(path));
                    this.keep_tab(path, cx);
                    this.save(&SaveFile, window, cx);
                    assert!(this.saving.is_empty());
                })
            });
        }
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.tabs.paths().len(), 3);
            assert_eq!(
                this.file_formats.get(binary),
                Some(&file_icons::KnownFormat::Binary)
            );
            assert_eq!(
                this.file_formats.get(elf),
                Some(&file_icons::KnownFormat::Binary)
            );
            assert!(!this.file_formats.contains_key(large));
        });
        // > 8 MiB local text opens in Tier 2 large-file mode without drafting to SQLite.
        let large_pos = visual
            .debug_bounds("workspace-tree-row:large.txt")
            .unwrap()
            .center();
        visual.simulate_click(large_pos, Modifiers::default());
        settle(visual, &workspace, |this| this.files.contains_key(large));
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(this.files[large].large_file);
            assert!(!this.files[large].wrap);
            assert_eq!(this.tabs.paths().len(), 4);
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn file_tree_context_menus_open_docs_and_source_and_copy_paths() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let path = Path::new("guide.md");
        fs::write(root.join(path), "# Project guide\n")?;
        let source = Path::new("nested/other.md");
        fs::create_dir(root.join("nested"))?;
        fs::write(root.join(source), "# Other document\n")?;
        let editor = Path::new("existing.txt");
        fs::write(root.join(editor), "Existing tab\n")?;
        let absolute_source = paths::display(&root.canonicalize()?.join(source));

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(620.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(editor.into()),
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| row.entry.path == path) && this.tabs.active() == Some(editor)
        });

        let position = visual
            .debug_bounds("workspace-tree-row:guide.md")
            .unwrap()
            .center();
        visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
        settle(visual, &workspace, |_| true);
        // The first two items open the file as a preview or a regular tab.
        visual.simulate_keystrokes("down down down enter");
        settle(visual, &workspace, |this| {
            this.view == WorkspaceView::Docs && this.doc.is_some()
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.doc.as_ref().unwrap().read(cx).path, path);
            assert_eq!(this.session.document.as_deref(), Some(path));
            assert!(!this.tabs.paths().iter().any(|tab| tab == path));
        });
        settle(visual, &workspace, |this| this.docs_tree_complete);
        let folder = visual.debug_bounds("workspace-tree-row:nested").unwrap();
        visual.simulate_click(folder.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| row.entry.path == source)
        });
        let position = visual
            .debug_bounds("workspace-tree-row:guide.md")
            .unwrap()
            .center();
        visual.simulate_click(position, Modifiers::default());
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes(COPY_RELATIVE_PATH_KEY);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some("guide.md".into()),
        );

        let open_docs_menu = |visual: &mut VisualTestContext| {
            let position = visual
                .debug_bounds("workspace-tree-row:nested/other.md")
                .unwrap()
                .center();
            visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
            visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
            settle(visual, &workspace, |_| true);
            assert!(visual.debug_bounds(COPY_RELATIVE_PATH_HINT).is_some());
        };
        for (keys, expected) in [
            ("up enter", absolute_source.as_str()),
            ("up up enter", "nested/other.md"),
        ] {
            open_docs_menu(visual);
            visual.simulate_keystrokes(keys);
            settle(visual, &workspace, |_| true);
            assert_eq!(
                visual
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(expected),
            );
        }
        open_docs_menu(visual);
        visual.simulate_keystrokes("down down enter");
        settle(visual, &workspace, |this| {
            this.view == WorkspaceView::Editor
                && this.tree_keyboard_path == source
                && this.loading_file.is_none()
        });
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(this.tree_focus.is_focused(window));
            assert!(this.expanded.contains(Path::new("nested")));
            assert_eq!(this.tabs.active(), Some(editor));
            assert_eq!(this.tabs.paths().len(), 1);
        });
        assert!(
            visual
                .debug_bounds("workspace-tree-row:nested/other.md")
                .is_some()
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.switch_view(WorkspaceView::Docs, window, cx)
            });
        });
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| row.entry.path == source)
        });
        open_docs_menu(visual);
        visual.simulate_keystrokes("down enter");
        settle(visual, &workspace, |this| {
            this.view == WorkspaceView::Editor && this.tabs.active() == Some(source)
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_tree_opens_image_tabs_and_previews_audio_in_place() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join("notes.txt"), "Keep this buffer focused.\n")?;
        fs::write(root.join("clip.wav"), b"Invalid audio fixture")?;
        fs::write(root.join("broken.webp"), b"Invalid image fixture")?;
        fs::write(
            root.join("tiny.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="16"><rect width="24" height="16" fill="blue"/></svg>"#,
        )?;
        let image = image::RgbaImage::from_pixel(1600, 960, image::Rgba([93, 146, 223, 160]));
        image.save(root.join("picture.png"))?;
        fs::copy(root.join("picture.png"), root.join("second.png"))?;
        fs::create_dir(root.join("nested"))?;
        fs::copy(root.join("picture.png"), root.join("nested/third.png"))?;

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(620.)));
        let root = test_repository_location(root);
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some("notes.txt".into()),
                    },
                    window,
                    cx,
                );
            });
        });
        let notes = Path::new("notes.txt");
        let picture = Path::new("picture.png");
        let broken = Path::new("broken.webp");
        settle(visual, &workspace, |this| this.active_file().is_some());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.keep_tab(notes, cx);
                this.finish_tab_selection(Some(notes), window, cx);
            })
        });

        let audio_row = visual
            .debug_bounds("workspace-tree-row:clip.wav")
            .unwrap()
            .center();
        let focused = visual.update(|window, cx| window.focused(cx));
        assert!(focused.is_some());
        visual.simulate_click(audio_row, Modifiers::default());
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: audio_row,
            click_count: 2,
            ..Default::default()
        });
        visual.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: audio_row,
            click_count: 2,
            ..Default::default()
        });
        visual.update(|window, cx| {
            assert_eq!(workspace.read(cx).tabs.paths(), [notes.to_owned()]);
            assert_eq!(window.focused(cx), focused);
        });

        let image_row = visual
            .debug_bounds("workspace-tree-row:picture.png")
            .unwrap()
            .center();
        let hover_delay = visual
            .update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
        let tab = visual.debug_bounds("select-tab:notes.txt").unwrap();
        visual.simulate_mouse_move(tab.center(), None, Modifiers::default());
        visual
            .executor()
            .advance_clock(hover_delay + Duration::from_millis(32));
        settle(visual, &workspace, |this| this.active_file().is_some());
        assert!(visual.debug_bounds("hover-info").is_some());

        let tiny = visual
            .debug_bounds("workspace-tree-row:tiny.svg")
            .unwrap()
            .center();
        visual.simulate_mouse_move(tiny, None, Modifiers::default());
        settle(visual, &workspace, |this| this.active_file().is_some());
        let tiny_preview = visual
            .debug_bounds("image-hover-loaded")
            .expect("SVG hover handoff");
        assert!(tiny_preview.size.width <= px(24.) && tiny_preview.size.height <= px(16.));
        let tiny_surface = visual.debug_bounds("image-hover-surface").unwrap();
        assert!(
            tiny_surface.size.width < px(240.) && tiny_surface.size.height < px(140.),
            "{tiny_surface:?}"
        );

        visual.simulate_mouse_move(image_row, None, Modifiers::default());
        visual
            .executor()
            .advance_clock(hover_delay + Duration::from_millis(32));
        settle(visual, &workspace, |this| this.active_file().is_some());
        let hover = visual
            .debug_bounds("image-hover-preview")
            .expect("tree image hover");
        assert!(hover.bottom() <= visual.debug_bounds("hover-info").unwrap().top());
        let surface = visual.debug_bounds("image-hover-surface").unwrap();
        let tree = visual.debug_bounds("workspace-file-tree-viewport").unwrap();
        assert!(
            (px(6.)..=px(11.)).contains(&(surface.left() - tree.right())),
            "{surface:?} {tree:?}"
        );
        let loaded = visual.debug_bounds("image-hover-loaded").unwrap();
        assert!(loaded.size.width <= px(310.) && loaded.size.height < px(200.));
        assert!((px(4.)..=px(6.)).contains(&(loaded.top() - surface.top())));

        // A redraw while the pointer stays put must keep the decoded image visible.
        settle(visual, &workspace, |this| this.active_file().is_some());
        assert!(visual.debug_bounds("image-hover-loaded").is_some());

        visual.simulate_click(image_row, Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(picture)
        });
        let viewport = visual.debug_bounds("workspace-image-viewport").unwrap();
        let controls = visual.debug_bounds("workspace-image-controls").unwrap();
        assert_eq!(viewport.top(), controls.top());
        assert!(viewport.contains(&controls.center()));
        let status = visual.debug_bounds("workspace-status").unwrap();
        assert!(viewport.bottom() <= status.top());
        assert!(visual.debug_bounds("status-file-path").is_some());
        assert!(visual.debug_bounds("status-vim-toggle").is_some());
        assert!(visual.debug_bounds("status-file-encoding").is_none());
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(this.tabs.is_preview(picture));
            assert!(this.active_file().is_none());
            assert!(!this.tab_is_dirty(picture));
            assert!(this.image_preview.is_none());
        });

        let mut scroll = ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(13.))),
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            source: ScrollSource::Touchpad,
            touch_phase: TouchPhase::Started,
        };
        let zoom = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| workspace.read(cx).active_image_tab().unwrap().1.zoom())
        };
        let tick = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_millis(16));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        for _ in 0..3 {
            visual.simulate_event(scroll.clone());
            scroll.touch_phase = TouchPhase::Moved;
            tick(visual);
        }
        assert_eq!(zoom(visual), None);
        visual.simulate_event(scroll.clone());
        for _ in 0..5 {
            tick(visual);
        }
        assert_eq!(zoom(visual), Some(1.));
        scroll.delta = ScrollDelta::Lines(point(0., 1.));
        scroll.source = ScrollSource::Pointer;
        visual.simulate_event(scroll);
        assert_eq!(zoom(visual), Some(1.25));

        let offset = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| workspace.read(cx).active_image_tab().unwrap().1.offset())
        };
        let before = offset(visual);
        visual.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(21.), px(-19.))),
            modifiers: Modifiers::default(),
            source: ScrollSource::Touchpad,
            touch_phase: TouchPhase::Started,
        });
        for _ in 0..5 {
            tick(visual);
        }
        assert_eq!(offset(visual) - before, point(px(21.), px(-19.)));
        let before = offset(visual);
        visual.simulate_mouse_down(viewport.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            viewport.center() + point(px(-7.), px(12.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(viewport.center(), MouseButton::Left, Modifiers::default());
        assert_eq!(offset(visual) - before, point(px(-7.), px(12.)));
        visual.simulate_keystrokes("right");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("second.png"))
        });
        visual.simulate_keystrokes("down");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("tiny.svg"))
        });
        visual.simulate_keystrokes("down");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(broken)
        });
        visual.simulate_keystrokes("up up left");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(picture)
        });

        let broken_row = visual
            .debug_bounds("workspace-tree-row:broken.webp")
            .unwrap()
            .center();
        visual.simulate_click(broken_row, Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(broken)
        });
        assert!(visual.debug_bounds("workspace-image-status").is_some());
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.tabs.paths().iter().any(|path| path == picture));
            assert!(!this.images.contains_key(picture));
        });

        visual.simulate_click(image_row, Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(picture)
        });
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: image_row,
            click_count: 2,
            ..Default::default()
        });
        visual.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: image_row,
            click_count: 2,
            ..Default::default()
        });
        settle(visual, &workspace, |this| !this.tabs.is_preview(picture));
        visual.update(|_, cx| {
            let (_, tab) = workspace.read(cx).active_image_tab().unwrap();
            assert_eq!(tab.sampling(), ImageSampling::Linear);
        });
        let control = visual.debug_bounds("workspace-image-sampling").unwrap();
        assert_eq!(control.size.height, px(26.));
        visual.simulate_click(control.center(), Modifiers::default());
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("down down enter");
        settle(visual, &workspace, |this| {
            this.active_image_tab()
                .is_some_and(|(_, tab)| tab.sampling() == ImageSampling::Nearest)
        });

        let second = Path::new("second.png");
        let second_row = visual
            .debug_bounds("workspace-tree-row:second.png")
            .unwrap();
        visual.simulate_click(second_row.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(second)
        });
        visual.update(|_, cx| {
            let (_, tab) = workspace.read(cx).active_image_tab().unwrap();
            assert_eq!(tab.sampling(), ImageSampling::Linear);
        });
        visual.simulate_click(image_row, Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(picture)
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert_eq!(
                    this.active_image_tab().unwrap().1.sampling(),
                    ImageSampling::Nearest
                );
                assert!(!this.tabs.is_preview(picture));
                this.close_tabs(vec![second.to_owned(), picture.to_owned()], window, cx);
                assert_eq!(this.tabs.active(), Some(notes));
                assert!(!this.images.contains_key(picture));
                assert!(this.request_window_close(window, cx));
            });
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn tree_expansion_survives_switching_worktrees_and_reopening() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let directory = fixture.path().canonicalize()?;
        let root = directory.join("repo");
        let other = directory.join("other");
        for directory in ["shared/deep", "editor/nested", "docs"] {
            fs::create_dir_all(root.join(directory))?;
            fs::write(root.join(directory).join("page.md"), "# Page")?;
        }
        fs::write(root.join("README.md"), "# Project")?;
        let git = |args: &[&str]| -> Result<()> {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .status()?
                    .success()
            );
            Ok(())
        };
        git(&["init", "-qb", "main"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "initial",
        ])?;
        git(&["worktree", "add", "-qb", "other", other.to_str().unwrap()])?;

        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        fn open_window<'a>(
            cx: &'a mut TestAppContext,
            directory: &Path,
        ) -> Result<(Entity<Workspace>, &'a mut VisualTestContext)> {
            let store = Arc::new(Store::new(directory.join("state"))?);
            let config = ConfigFile::load(Some(directory.join("config.toml")));
            let mut workspace = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                cx.set_reduce_motion(true);
                let view = cx.new(|cx| {
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
                });
                workspace = Some(view.clone());
                gpui_component::Root::new(view, window, cx)
            });
            visual.simulate_resize(size(px(1024.), px(650.)));
            Ok((workspace.unwrap(), visual))
        }
        let open = |visual: &mut VisualTestContext, workspace: &Entity<Workspace>, root: &Path| {
            visual.update(|window, cx| {
                window.activate_window();
                workspace.update(cx, |this, cx| {
                    this.open_repository(
                        Location {
                            root: root.to_owned(),
                            file: None,
                        },
                        window,
                        cx,
                    );
                });
            });
            settle(visual, workspace, |this| {
                this.repository
                    .as_ref()
                    .is_some_and(|repo| repo.root == root)
                    && this.repository_ui.opening.is_none()
            });
        };
        let switch_docs = |visual: &mut VisualTestContext, workspace: &Entity<Workspace>| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.switch_view(WorkspaceView::Docs, window, cx)
                });
            });
            settle(visual, workspace, |this| this.docs_tree_complete);
        };
        let has_row = |workspace: &Workspace, path: &str| {
            workspace
                .rows
                .iter()
                .any(|row| row.entry.path == Path::new(path))
        };
        let click = |visual: &mut VisualTestContext, selector| {
            let bounds = visual.debug_bounds(selector).unwrap();
            visual.simulate_click(bounds.center(), Modifiers::default());
        };

        let (workspace, visual) = open_window(&mut cx, &directory)?;
        open(visual, &workspace, &root);
        for (directory, child) in [
            ("workspace-tree-row:shared", "shared/deep"),
            ("workspace-tree-row:shared/deep", "shared/deep/page.md"),
            ("workspace-tree-row:editor", "editor/nested"),
            ("workspace-tree-row:editor/nested", "editor/nested/page.md"),
        ] {
            click(visual, directory);
            settle(visual, &workspace, |this| has_row(this, child));
        }
        click(visual, "workspace-tree-row:shared");
        settle(visual, &workspace, |this| !has_row(this, "shared/deep"));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.rescan_workspace(window, cx));
        });
        settle(visual, &workspace, |this| !this.workspace_refreshing);
        switch_docs(visual, &workspace);
        click(visual, "workspace-tree-row:docs");
        settle(visual, &workspace, |this| has_row(this, "docs/page.md"));

        open(visual, &workspace, &other);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(this.expanded.is_empty() && this.docs_expanded.is_empty());
        });
        open(visual, &workspace, &root);
        settle(visual, &workspace, |this| has_row(this, "docs/page.md"));

        let (reopened, visual) = open_window(&mut cx, &directory)?;
        open(visual, &reopened, &root);
        settle(visual, &reopened, |this| {
            has_row(this, "editor/nested/page.md")
        });
        visual.update(|_, cx| {
            let this = reopened.read(cx);
            assert!(!has_row(this, "shared/deep"));
            assert!(!has_row(this, "docs/page.md"));
        });
        click(visual, "workspace-tree-row:shared");
        settle(visual, &reopened, |this| {
            has_row(this, "shared/deep/page.md")
        });

        switch_docs(visual, &reopened);
        visual.update(|_, cx| {
            let this = reopened.read(cx);
            assert!(has_row(this, "docs/page.md"));
            assert!(!has_row(this, "editor/nested"));
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_tree_creates_nested_paths_and_reveals_the_result() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::create_dir(root.join("base"))?;
        for index in 0..1024 {
            fs::create_dir(root.join(format!("base/folder-{index:04}")))?;
            fs::write(root.join(format!("base/file-{index:04}.txt")), "")?;
        }

        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1024.), px(650.)));
        let visual = &mut visual;
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        let listed =
            |this: &Workspace, path: &Path| this.rows.iter().any(|row| row.entry.path == path);
        let assert_visible = |visual: &mut VisualTestContext, selector: &'static str| {
            let row = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"));
            let viewport = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .tree_scroll
                    .0
                    .borrow()
                    .base_handle
                    .bounds()
            });
            let sticky_bottom = visual
                .debug_bounds("workspace-tree-sticky-row:base")
                .expect("the parent directory should be pinned")
                .bottom();
            assert!(row.top() >= sticky_bottom && row.bottom() <= viewport.bottom());
            row
        };
        settle(visual, &workspace, |this| listed(this, Path::new("base")));
        for (name, directory, selector) in [
            (
                "zz-new/子目录.d",
                true,
                "workspace-tree-row:base/zz-new/子目录.d",
            ),
            ("zz-初稿.txt", false, "workspace-tree-row:base/zz-初稿.txt"),
        ] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.begin_tree_edit("base".into(), directory, None, window, cx);
                });
            });
            visual.simulate_input(name);
            visual.simulate_keystrokes("enter");
            let path = Path::new("base").join(name);
            settle(visual, &workspace, |this| {
                this.tree_keyboard_path == path && (directory || this.tabs.active() == Some(&path))
            });
            assert_visible(visual, selector);
            assert_eq!(root.join(&path).is_dir(), directory);
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert_eq!(this.tree_focus.is_focused(window), directory);
                if !directory {
                    assert!(
                        this.active_file()
                            .unwrap()
                            .editor
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window)
                    );
                }
            });
        }

        let file = Path::new("base/zz-初稿.txt");
        let before = assert_visible(visual, "workspace-tree-row:base/zz-初稿.txt");
        let begin_rename = |visual: &mut VisualTestContext, path: &Path| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(path.to_owned(), window, cx);
                    this.tree_key_action(TreeAction::Rename, window, cx);
                });
            });
            settle(visual, &workspace, |this| this.tree_edit.is_some());
        };
        begin_rename(visual, file);
        assert_eq!(visual.debug_bounds("workspace-tree-edit").unwrap(), before);
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            let input = this.tree_edit.as_ref().unwrap().input.read(cx);
            assert!(input.focus_handle(cx).is_focused(window));
            assert_eq!(input.selected_range(), 0.."zz-初稿".len());
        });
        visual.simulate_input("bad/name");
        visual.simulate_keystrokes("enter");
        draw_tree_frame(visual, Duration::ZERO);
        visual.update(|_, cx| {
            let edit = workspace.read(cx).tree_edit.as_ref().unwrap();
            assert_eq!(edit.input.read(cx).value().as_ref(), "bad/name.txt");
            assert_eq!(
                edit.error.as_ref().unwrap().message.as_ref(),
                t!("workspace.tree_invalid_name").as_ref()
            );
        });
        assert!(visual.debug_bounds("tree-edit-error").is_some());
        assert_eq!(visual.debug_bounds("workspace-tree-edit").unwrap(), before);
        let select_all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        visual.simulate_keystrokes(select_all);
        visual.simulate_input("file-0000.txt");
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            !this.tree_busy && this.tree_edit.as_ref().unwrap().error.is_some()
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let edit = this.tree_edit.as_ref().unwrap();
            assert_eq!(
                edit.error.as_ref().unwrap().message.as_ref(),
                t!("workspace.tree_destination_exists").as_ref()
            );
            assert_eq!(edit.input.read(cx).value().as_ref(), "file-0000.txt");
        });
        assert!(root.join(file).is_file());

        visual.simulate_keystrokes(select_all);
        visual.simulate_input("aaaa-终稿.txt");
        visual.simulate_keystrokes("enter");
        let renamed = Path::new("base/aaaa-终稿.txt");
        settle(visual, &workspace, |this| {
            this.tree_keyboard_path == renamed && listed(this, renamed)
        });
        let renamed_row = assert_visible(visual, "workspace-tree-row:base/aaaa-终稿.txt");
        assert!(root.join(renamed).is_file());
        assert!(!root.join(file).exists());

        begin_rename(visual, renamed);
        visual.simulate_input("cancelled");
        visual.simulate_click(
            point(renamed_row.right() + px(20.), renamed_row.center().y),
            Modifiers::default(),
        );
        settle(visual, &workspace, |this| this.tree_edit.is_none());
        assert!(root.join(renamed).is_file());
        assert!(!root.join("base/cancelled.txt").exists());

        begin_rename(visual, Path::new("base/zz-new/子目录.d"));
        visual.update(|_, cx| {
            let input = workspace
                .read(cx)
                .tree_edit
                .as_ref()
                .unwrap()
                .input
                .read(cx);
            assert_eq!(input.selected_range(), 0.."子目录.d".len());
        });
        visual.simulate_input("new-dir");
        visual.simulate_keystrokes("enter");
        let renamed_dir = Path::new("base/zz-new/new-dir");
        settle(visual, &workspace, |this| {
            this.tree_keyboard_path == renamed_dir && listed(this, renamed_dir)
        });
        assert_visible(visual, "workspace-tree-row:base/zz-new/new-dir");
        assert!(root.join(renamed_dir).is_dir());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_lazy_tree_loads_one_layer_and_reveals_active_tab() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q", "--"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        fs::write(root.join(".visible"), "")?;
        fs::create_dir_all(root.join("ignored/deep"))?;
        fs::create_dir_all(root.join("ignored/deep/unopened"))?;
        fs::write(root.join("ignored/deep/unopened/untouched.txt"), "")?;
        fs::write(root.join("ignored/deep/z-target.txt"), "target")?;
        for index in 0..60 {
            fs::write(root.join(format!("ignored/deep/file-{index:02}.txt")), "")?;
        }
        let large_fixture = env::var_os("STROLL_TEST_LARGE_IGNORED_TREE").is_some();
        if large_fixture {
            fs::create_dir(root.join("ignored/bulk"))?;
            for dir in 0..2_000 {
                let parent = root.join(format!("ignored/bulk/dir-{dir:04}"));
                fs::create_dir(&parent)?;
                for file in 0..50 {
                    fs::write(parent.join(format!("file-{file:02}.txt")), "")?;
                }
            }
        }

        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1024.), px(650.)));
        let visual = &mut visual;
        let location = test_repository_location(root);
        let remote = location.to_string_lossy().starts_with("ssh://");
        let start = std::time::Instant::now();
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: location,
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new(".visible"))
        });
        assert!(visual.debug_bounds("workspace-tree-row:.visible").is_some());
        let first_frame = start.elapsed();
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let repo = this
                .repository_snapshot
                .as_ref()
                .or(this.repository.as_ref())
                .unwrap();
            assert_eq!(
                repo.children.keys().cloned().collect::<Vec<_>>(),
                [PathBuf::new()]
            );
            assert!(
                this.rows
                    .iter()
                    .any(|row| row.entry.path == Path::new("ignored") && row.dimmed)
            );
            assert!(
                this.rows
                    .iter()
                    .any(|row| row.entry.path == Path::new(".visible") && !row.dimmed)
            );
        });
        if large_fixture {
            settle(visual, &workspace, |this| this.repository_watch_active);
            let watch_ready = start.elapsed();
            settle(visual, &workspace, |this| {
                !this.workspace_refreshing && this.tree_status.files.contains_key(".visible")
            });
            eprintln!(
                "workspace SSH={remote}, 100000 bulk files, first frame {:.1} ms, watch ready {:.1} ms, first refresh/status {:.1} ms",
                first_frame.as_secs_f64() * 1_000.,
                watch_ready.as_secs_f64() * 1_000.,
                start.elapsed().as_secs_f64() * 1_000.
            );
        }

        let ignored = visual.debug_bounds("workspace-tree-row:ignored").unwrap();
        visual.simulate_click(ignored.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("ignored/deep"))
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.repository_snapshot.as_ref().unwrap().children.len(), 2);
            assert!(
                this.rows
                    .iter()
                    .any(|row| row.entry.path == Path::new("ignored/deep") && !row.dimmed)
            );
        });
        visual.simulate_click(ignored.center(), Modifiers::default());

        let target = Path::new("ignored/deep/z-target.txt");
        let dotfile = Path::new(".visible");
        // Restoring a tab must discover its ancestor directories even when they
        // were collapsed and the target was never reached by expanding the tree.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(target.to_owned(), false, window, cx)
            })
        });
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| row.entry.path == target)
        });
        settle(visual, &workspace, |_| true);
        let target_bounds = visual
            .debug_bounds("workspace-tree-row:ignored/deep/z-target.txt")
            .unwrap();
        assert!(target_bounds.bottom() <= px(650.));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let repo = this.repository_snapshot.as_ref().unwrap();
                assert!(repo.children.contains_key(Path::new("ignored/deep")));
                assert!(
                    !repo
                        .children
                        .contains_key(Path::new("ignored/deep/unopened"))
                );
                assert!(!repo.children.contains_key(Path::new("ignored/bulk")));
                this.open_file(dotfile.to_owned(), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(dotfile)
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.expanded.clear();
                this.rebuild_tree();
                this.activate_tab(target, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(target)
        });
        settle(visual, &workspace, |_| true);
        assert!(
            visual
                .debug_bounds("workspace-tree-row:ignored/deep/z-target.txt")
                .is_some()
        );
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(
                this.active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn workspace_tree_drop_inserts_relative_paths_at_the_editor_caret() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let (root, workspace, mut visual) = watched_tree(&fixture, WorkspaceView::Editor)?;
        let path = Path::new("a/nested/deep.md");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(path.to_owned(), true, window, cx)
            });
        });
        settle(&mut visual, &workspace, |this| {
            this.tabs.active() == Some(path) && this.active_file().is_some()
        });
        let editor = visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                editor.set_cursor_position(gpui_component::input::Position::new(0, 2), window, cx);
            });
            editor
        });

        let modifiers = Modifiers::default();
        for (row, expected) in [
            ("workspace-tree-row:row-00.md", "# ../../row-00.mdNested\n"),
            ("workspace-tree-row:a", "# ..Nested\n"),
        ] {
            let source = visual.debug_bounds(row).unwrap().center();
            let target = visual.debug_bounds("workspace-editor").unwrap().center();
            visual.simulate_mouse_move(source, None, modifiers);
            visual.simulate_mouse_down(source, MouseButton::Left, modifiers);
            visual.simulate_mouse_move(
                source + point(px(30.), px(0.)),
                MouseButton::Left,
                modifiers,
            );
            settle(&mut visual, &workspace, |_| true);
            visual.simulate_mouse_move(target, MouseButton::Left, modifiers);
            visual.simulate_mouse_up(target, MouseButton::Left, modifiers);
            settle(&mut visual, &workspace, |_| true);
            visual.update(|window, cx| {
                assert_eq!(workspace.read(cx).tabs.active(), Some(path));
                assert!(workspace.read(cx).active_file().unwrap().is_dirty());
                let editor = editor.read(cx);
                assert_eq!(editor.text().to_string(), expected);
                assert!(editor.focus_handle(cx).is_focused(window));
            });
            visual.simulate_keystrokes("ctrl-z");
            settle(&mut visual, &workspace, |_| true);
            visual.update(|_, cx| assert_eq!(editor.read(cx).text().to_string(), "# Nested\n"));
        }
        assert_eq!(fs::read_to_string(root.join(path))?, "# Nested\n");
        assert!(root.join("row-00.md").is_file());
        assert!(root.join("a").is_dir());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn workspace_tree_drag_moves_drafts_and_imports_external_entries() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::create_dir(root.join("target"))?;
        fs::write(root.join("source.txt"), "on disk")?;
        let folder = fixture.path().join("folder from desktop");
        fs::create_dir(&folder)?;
        fs::write(folder.join("data.bin"), [0, 255])?;
        let local_file = fixture.path().join("clipboard source.txt");
        fs::write(&local_file, "from desktop")?;

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1024.), px(700.)));
        let open_root = test_repository_location(root.clone());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: open_root,
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(&mut visual, &workspace, |this| this.repository_watch_active);

        let source = visual
            .debug_bounds("workspace-tree-row:source.txt")
            .unwrap()
            .center();
        let target = visual
            .debug_bounds("workspace-tree-row:target")
            .unwrap()
            .center();
        visual.simulate_click(source, Modifiers::default());
        settle(&mut visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("source.txt"))
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert!(this.tree_focus.is_focused(window));
                let editor = this.active_file().unwrap().editor.clone();
                editor.update(cx, |editor, cx| editor.set_value("unsaved", window, cx));
                this.editor_changed(editor, window, cx);
            })
        });

        let modifiers = Modifiers::default();
        visual.simulate_mouse_move(source, None, modifiers);
        visual.simulate_mouse_down(source, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            source + point(px(30.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        settle(&mut visual, &workspace, |_| true);
        visual.simulate_mouse_move(target, MouseButton::Left, modifiers);
        visual.simulate_mouse_up(target, MouseButton::Left, modifiers);
        settle(&mut visual, &workspace, |this| {
            !this.tree_busy && this.tabs.active() == Some(Path::new("target/source.txt"))
        });
        assert!(!root.join("source.txt").exists());
        assert_eq!(
            fs::read_to_string(root.join("target/source.txt"))?,
            "on disk"
        );
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.active_file().unwrap().committed.to_string(), "unsaved");
        });

        let remote = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_ref()
                .unwrap()
                .ssh
                .is_some()
        });
        if remote {
            if !visual.update(|_, cx| workspace.read(cx).expanded.contains(Path::new("target"))) {
                visual.simulate_click(target, modifiers);
            }
            settle(&mut visual, &workspace, |this| {
                this.rows
                    .iter()
                    .any(|row| row.entry.path == Path::new("target/source.txt"))
            });
            let moved = visual
                .debug_bounds("workspace-tree-row:target/source.txt")
                .unwrap()
                .center();
            visual.simulate_click(moved, modifiers);
            settle(&mut visual, &workspace, |_| true);
            visual.simulate_keystrokes("ctrl-c");
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(PathBuf::new(), window, cx);
                })
            });
            settle(&mut visual, &workspace, |_| true);
            visual.simulate_keystrokes("ctrl-v");
            settle(&mut visual, &workspace, |_| {
                root.join("source.txt").is_file()
            });
            assert_eq!(fs::read_to_string(root.join("source.txt"))?, "on disk");
        }

        let target = visual
            .debug_bounds("workspace-tree-row:target")
            .unwrap()
            .center();
        let submit = |visual: &mut VisualTestContext, position| {
            visual.update(|window, cx| {
                window
                    .dispatch_event(
                        PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                        cx,
                    )
                    .file_drop_accepted
            })
        };
        visual.simulate_event(FileDropEvent::Entered {
            position: target,
            paths: ExternalPaths([folder.clone(), local_file.clone()].into_iter().collect()),
        });
        assert!(submit(&mut visual, target));
        settle(&mut visual, &workspace, |_| {
            root.join("target/clipboard source.txt").is_file()
        });
        assert_eq!(
            fs::read(root.join("target/folder from desktop/data.bin"))?,
            [0, 255]
        );
        assert_eq!(
            fs::read_to_string(root.join("target/clipboard source.txt"))?,
            "from desktop"
        );
        assert!(folder.is_dir());
        assert!(local_file.is_file());

        let staged = Rc::new(RefCell::new(None));
        let receive = staged.clone();
        let offer = ExternalFileOffer::new(false, move |directory| {
            *receive.borrow_mut() = Some(directory.clone());
            let path = directory.join("promised.txt");
            Task::ready(
                fs::write(&path, "promised content")
                    .map(|_| vec![path])
                    .map_err(Into::into),
            )
        });
        visual.simulate_event(FileDropEvent::Offered {
            position: target,
            offer,
        });
        assert!(staged.borrow().is_none());
        assert!(submit(&mut visual, target));
        settle(&mut visual, &workspace, |this| {
            !this.tree_busy && root.join("target/promised.txt").is_file()
        });
        assert_eq!(
            fs::read_to_string(root.join("target/promised.txt"))?,
            "promised content"
        );
        assert!(!staged.borrow().as_ref().unwrap().exists());

        let rejected =
            ExternalFileOffer::new(false, |_| panic!("The editor cannot receive this offer"));
        let editor = visual.debug_bounds("workspace-editor").unwrap().center();
        visual.simulate_event(FileDropEvent::Offered {
            position: target,
            offer: rejected,
        });
        assert!(!submit(&mut visual, editor));

        let failed =
            ExternalFileOffer::try_new(false, |_| anyhow::bail!("The source failed to start"));
        visual.simulate_event(FileDropEvent::Offered {
            position: target,
            offer: failed,
        });
        assert!(!submit(&mut visual, target));
        settle(&mut visual, &workspace, |this| !this.tree_busy);

        let cancelled = ExternalFileOffer::new(false, |_| panic!("A cancelled drag offered files"));
        visual.simulate_event(FileDropEvent::Offered {
            position: target,
            offer: cancelled,
        });
        visual.simulate_event(FileDropEvent::Exited);

        if !remote {
            let expected = root.join("target").canonicalize()?;
            let direct = ExternalFileOffer::new(true, move |directory| {
                assert_eq!(directory, expected);
                Task::ready(
                    fs::write(directory.join("extracted.txt"), "extracted")
                        .map(|_| Vec::new())
                        .map_err(Into::into),
                )
            });
            visual.simulate_event(FileDropEvent::Offered {
                position: target,
                offer: direct,
            });
            assert!(submit(&mut visual, target));
            settle(&mut visual, &workspace, |this| {
                !this.tree_busy && root.join("target/extracted.txt").is_file()
            });
        }

        visual.update(|_, cx| {
            assert_eq!(
                workspace.read(cx).tabs.paths(),
                [PathBuf::from("target/source.txt")]
            );
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn editor_file_tree_navigates_with_arrow_keys() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        let nested = root.join("folder/nested");
        fs::create_dir_all(&nested)?;
        for index in 0..40 {
            fs::write(nested.join(format!("{index:02}.txt")), "child\n")?;
        }
        fs::write(root.join("folder/z.txt"), "sibling\n")?;
        fs::write(root.join("notes.txt"), "open file\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(500.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some("notes.txt".into()),
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.active_file().is_some());
        visual.simulate_keystrokes("down");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert!(!this.tree_focus.is_focused(window));
                assert!(this.tree_keyboard_path.as_os_str().is_empty());
                this.focus_tree(PathBuf::new(), window, cx);
            });
        });
        settle(visual, &workspace, |_| true);

        let key = |visual: &mut VisualTestContext, keys: &str, selected: &str| {
            visual.simulate_keystrokes(keys);
            settle(visual, &workspace, |_| true);
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert!(this.tree_focus.is_focused(window));
                assert_eq!(this.tree_keyboard_path, Path::new(selected), "{keys}");
                assert_eq!(this.tabs.active(), Some(Path::new("notes.txt")));
            });
        };
        let expanded = |visual: &mut VisualTestContext, path: &str| {
            visual.update(|_, cx| workspace.read(cx).expanded.contains(Path::new(path)))
        };

        key(visual, "up up left", "folder");
        key(visual, "right", "folder");
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("folder/nested"))
        });
        key(visual, "right", "folder/nested");
        key(visual, "left", "folder");
        assert!(expanded(visual, "folder"));
        key(visual, "right right", "folder/nested");
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("folder/nested/00.txt"))
        });
        key(visual, "right right", "folder/nested/00.txt");
        key(visual, "left", "folder/nested");
        assert!(expanded(visual, "folder/nested"));
        key(visual, "right", "folder/nested/00.txt");

        let down = vec!["down"; 39].join(" ");
        key(visual, &down, "folder/nested/39.txt");
        let row = visual
            .debug_bounds("workspace-tree-row:folder/nested/39.txt")
            .unwrap();
        let viewport = visual.update(|_, cx| {
            workspace
                .read(cx)
                .tree_scroll
                .0
                .borrow()
                .base_handle
                .bounds()
        });
        assert!(row.top() >= viewport.top() && row.bottom() <= viewport.bottom());

        key(visual, "down", "folder/z.txt");
        key(visual, "up left", "folder/nested");
        assert!(expanded(visual, "folder/nested"));
        key(visual, "left", "folder/nested");
        assert!(!expanded(visual, "folder/nested"));
        key(visual, "down down down", "notes.txt");

        let sibling = Path::new("folder/z.txt");
        visual.simulate_keystrokes("up space down");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(sibling)
        });
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(this.tabs.is_preview(sibling));
            assert_eq!(this.tree_keyboard_path, Path::new("notes.txt"));
            assert!(this.tree_focus.is_focused(window));
        });

        let open = if cfg!(target_os = "macos") {
            "cmd-down"
        } else {
            "enter"
        };
        visual.simulate_keystrokes("up");
        visual.simulate_keystrokes(open);
        settle(visual, &workspace, |this| !this.tabs.is_preview(sibling));
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.tabs.active(), Some(sibling));
            assert!(
                this.active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn file_tree_shortcuts_and_context_menu_hints() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join("original.txt"), "original\n")?;
        let child = Path::new("nested").join("child.txt");
        fs::create_dir(root.join("nested"))?;
        fs::write(root.join(&child), "child\n")?;
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1024.), px(700.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some("original.txt".into()),
                    },
                    window,
                    cx,
                )
            });
        });
        settle(visual, &workspace, |this| {
            this.repository_watch_active && this.active_file().is_some()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.set_file_wrap(Path::new("original.txt"), Some(false), window, cx);
            });
        });
        let original = visual
            .debug_bounds("workspace-tree-row:original.txt")
            .unwrap()
            .center();
        visual.simulate_mouse_down(original, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(original, MouseButton::Right, Modifiers::default());
        settle(visual, &workspace, |_| true);
        let shortcuts = if cfg!(target_os = "macos") {
            ["kbd:cmd-c", "kbd:cmd-x", "kbd:enter", "kbd:cmd-backspace"]
        } else {
            ["kbd:ctrl-c", "kbd:ctrl-x", "kbd:f2", "kbd:delete"]
        };
        for shortcut in shortcuts.into_iter().chain([COPY_RELATIVE_PATH_HINT]) {
            assert!(
                visual.debug_bounds(shortcut).is_some(),
                "file context menu must paint {shortcut}"
            );
        }
        visual.simulate_keystrokes("escape");
        let directory = visual
            .debug_bounds("workspace-tree-row:nested")
            .unwrap()
            .center();
        visual.simulate_click(directory, Modifiers::default());
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| row.entry.path == child)
        });
        visual.simulate_keystrokes(COPY_RELATIVE_PATH_KEY);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some("nested".into()),
        );
        visual.simulate_keystrokes("down");
        visual.simulate_keystrokes(COPY_RELATIVE_PATH_KEY);
        let copied_child = paths::display(&child);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some(copied_child.clone()),
        );

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.focus_tree("original.txt".into(), window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "enter"
        } else {
            "f2"
        });
        settle(visual, &workspace, |this| this.tree_edit.is_some());
        visual.simulate_keystrokes(COPY_RELATIVE_PATH_KEY);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some(copied_child),
        );
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        visual.simulate_input("keyboard.tt");
        visual.simulate_keystrokes("left space");
        visual.simulate_input("x");
        visual.simulate_keystrokes("left backspace");
        // File tree shortcuts must not intercept editing in the rename input.
        visual.simulate_keystrokes("f2");
        assert!(visual.update(|_, cx| workspace.read(cx).tree_edit.is_some()));
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("keyboard.txt"))
        });
        assert!(root.join("keyboard.txt").is_file());
        assert!(!root.join("original.txt").exists());
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let saved = this
                .store
                .session(this.repository.as_ref().unwrap())
                .unwrap();
            assert_eq!(
                saved.file_wraps,
                [(PathBuf::from("keyboard.txt"), false)].into()
            );
            assert!(!this.active_file().unwrap().wrap);
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.focus_tree("keyboard.txt".into(), window, cx)
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-backspace"
        } else {
            "delete"
        });
        settle(visual, &workspace, |this| !this.tree_busy);
        assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
        assert!(
            root.join("keyboard.txt").is_file(),
            "delete requires confirmation"
        );
        visual.update(|window, cx| window.close_dialog(cx));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn workspace_file_tree_watcher_and_inline_edit() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join(".gitignore"), "ignored/\n*.log\n")?;
        fs::write(root.join(".visible"), "dotfile\n")?;
        fs::write(root.join(".ignored.log"), "ignored dotfile\n")?;
        fs::write(root.join("original.txt"), "initial\n")?;
        let platform = gpui_platform::current_platform(true);
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            platform.text_system(),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        let visual = &mut visual;
        visual.simulate_resize(size(px(1024.), px(700.)));
        let open_root = test_repository_location(root.clone());
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: open_root,
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.repository_watch_active);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file("original.txt".into(), false, window, cx)
            });
        });
        settle(visual, &workspace, |this| {
            this.files.contains_key(Path::new("original.txt"))
        });

        fs::create_dir(root.join("ignored"))?;
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("ignored") && row.dimmed)
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            for name in [".gitignore", ".visible"] {
                assert!(
                    this.rows
                        .iter()
                        .any(|row| { row.entry.path == Path::new(name) && !row.dimmed })
                );
            }
            assert!(
                this.rows
                    .iter()
                    .any(|row| { row.entry.path == Path::new(".ignored.log") && row.dimmed })
            );
        });
        let ignored = visual.debug_bounds("workspace-tree-row:ignored").unwrap();
        visual.simulate_click(ignored.center(), Modifiers::default());
        fs::write(root.join("ignored/notes.txt"), "ignored file\n")?;
        settle(visual, &workspace, |this| {
            this.rows.iter().any(|row| {
                row.entry.path == Path::new("ignored/notes.txt") && row.entry.ignored && !row.dimmed
            })
        });
        let notes = visual
            .debug_bounds("workspace-tree-row:ignored/notes.txt")
            .unwrap();
        visual.simulate_click(notes.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.active_file()
                .is_some_and(|file| file.saved == "ignored file\n")
        });
        fs::write(root.join("ignored/notes.txt"), "updated ignored file\n")?;
        settle(visual, &workspace, |this| {
            this.active_file()
                .is_some_and(|file| file.saved == "updated ignored file\n")
        });
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new(".ignored.log") && !row.dimmed)
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file("original.txt".into(), false, window, cx)
            });
        });
        settle(visual, &workspace, |this| {
            this.active_file()
                .is_some_and(|file| file.path == Path::new("original.txt"))
        });
        let revision = visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                this.saving.insert(PathBuf::from("original.txt"));
                this.active_file().unwrap().sync_revision
            })
        });
        fs::create_dir(root.join("empty"))?;
        fs::write(root.join("external.tmp"), "external edit\n")?;
        fs::rename(root.join("external.tmp"), root.join("original.txt"))?;
        settle(visual, &workspace, |this| {
            this.active_file()
                .is_some_and(|file| file.sync_revision >= revision + 2)
        });
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                assert_ne!(this.active_file().unwrap().saved, "external edit\n");
                this.saving.remove(Path::new("original.txt"));
            });
        });
        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("empty"))
                && this
                    .active_file()
                    .is_some_and(|file| file.saved == "external edit\n")
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.active_file().unwrap().editor.clone();
                editor.update(cx, |editor, cx| {
                    editor.set_value("my unsaved draft\n", window, cx)
                });
                this.editor_changed(editor, window, cx);
            });
        });

        settle(visual, &workspace, |_| true);
        let original = visual
            .debug_bounds("workspace-tree-row:original.txt")
            .unwrap();
        visual.simulate_mouse_move(original.center(), None, Modifiers::default());
        visual.simulate_mouse_down(original.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(original.center(), MouseButton::Right, Modifiers::default());
        settle(visual, &workspace, |_| true);
        for shortcut in if cfg!(target_os = "macos") {
            ["kbd:cmd-c", "kbd:cmd-x", "kbd:enter", "kbd:cmd-backspace"]
        } else {
            ["kbd:ctrl-c", "kbd:ctrl-x", "kbd:f2", "kbd:delete"]
        } {
            assert!(
                visual.debug_bounds(shortcut).is_some(),
                "file context menu must paint {shortcut}"
            );
        }
        visual.simulate_keystrokes("down down down enter");
        assert!(
            visual.did_prompt_for_new_path(),
            "Save As must open the platform save dialog"
        );
        let copy = fixture.path().join("copy.txt");
        visual.simulate_new_path_selection(|_| Some(copy.clone()));
        settle(visual, &workspace, |this| {
            assert_eq!(this.tabs.active(), Some(Path::new("original.txt")));
            copy.is_file()
        });
        assert_eq!(fs::read_to_string(copy)?, "my unsaved draft\n");
        assert_eq!(
            fs::read_to_string(root.join("original.txt"))?,
            "external edit\n"
        );

        fs::rename(root.join("original.txt"), root.join("renamed.txt"))?;
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("renamed.txt"))
                && this
                    .active_file()
                    .is_some_and(|file| file.committed == "my unsaved draft\n")
                && this
                    .repository
                    .as_ref()
                    .is_some_and(|repo| this.store.has_draft(repo, Path::new("renamed.txt")))
        });
        fs::remove_file(root.join("renamed.txt"))?;
        settle(visual, &workspace, |this| {
            this.active_file().is_some_and(|file| file.missing)
        });
        fs::write(root.join("renamed.txt"), "new external edit\n")?;
        settle(visual, &workspace, |this| {
            this.active_file().is_some_and(|file| {
                !file.missing && file.document.conflict && file.committed == "my unsaved draft\n"
            })
        });

        let folder = visual
            .debug_bounds("workspace-tree-row:empty")
            .expect("empty folder is visible");
        visual.simulate_mouse_down(folder.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(folder.center(), MouseButton::Right, Modifiers::default());
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("down enter");
        settle(visual, &workspace, |this| this.tree_edit.is_some());
        visual.simulate_input("created.txt");
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("empty/created.txt"))
        });
        assert!(root.join("empty/created.txt").is_file());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn docs_tree_title_toggle_and_hover_markdown_titles() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?.join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(
            root.join("plan-a.md"),
            "---\ntitle: 认证架构方案\n---\n# 忽略的副标题\n",
        )?;
        fs::write(
            root.join("plan-b.md"),
            "# Very Long Markdown Document Title For Horizontal Scroll Verification\n",
        )?;
        fs::write(
            root.join("untitled.md"),
            "Plain paragraph without any heading.\n",
        )?;
        fs::write(root.join("notes.txt"), "plain text\n")?;

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Workspace::with_config(
                    store.clone(),
                    config.clone(),
                    WorkspaceView::Editor,
                    window,
                    cx,
                )
            });
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(560.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                let previous = this.config.clone();
                let mut updated = previous.current().clone();
                updated.appearance.file_tree_horizontal_scroll = true;
                this.config.save(updated).unwrap();
                this.apply_config(&previous, window, cx);
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });

        settle(visual, &workspace, |this| {
            this.rows
                .iter()
                .any(|row| row.entry.path == Path::new("plan-a.md"))
        });
        // Toggle button is only rendered in Docs view.
        assert!(visual.debug_bounds("toggle-docs-tree-titles").is_none());

        let hover_delay = visual
            .update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
        let plan_a = visual.debug_bounds("workspace-tree-row:plan-a.md").unwrap();
        visual.simulate_mouse_move(plan_a.center(), None, Modifiers::default());
        visual
            .executor()
            .advance_clock(hover_delay + Duration::from_millis(32));
        settle(visual, &workspace, |this| {
            this.markdown_titles.get(Path::new("plan-a.md")) == Some(Some(&"认证架构方案".into()))
        });
        assert!(visual.debug_bounds("hover-info").is_some());
        assert!(
            visual
                .debug_bounds("hover-info-title:认证架构方案")
                .is_some()
        );

        // Hovering an open, dirty markdown file uses its live editor buffer immediately.
        let plan_b = visual.debug_bounds("workspace-tree-row:plan-b.md").unwrap();
        visual.simulate_click(plan_b.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("plan-b.md"))
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.active_file().unwrap().editor.clone();
                editor.update(cx, |editor, cx| {
                    editor.set_value("# Live Draft Heading\n", window, cx);
                });
                this.editor_changed(editor, window, cx);
            });
        });
        let plan_b = visual.debug_bounds("workspace-tree-row:plan-b.md").unwrap();
        visual.simulate_mouse_move(point(px(600.), px(300.)), None, Modifiers::default());
        settle(visual, &workspace, |_| true);
        visual.simulate_mouse_move(plan_b.center(), None, Modifiers::default());
        visual
            .executor()
            .advance_clock(hover_delay + Duration::from_millis(32));
        settle(visual, &workspace, |_| true);
        assert!(
            visual
                .debug_bounds("hover-info-title:Live Draft Heading")
                .is_some()
        );

        // Switch to Docs view and verify toggle button, fallback, horizontal scroll width, and persistence.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.switch_view(WorkspaceView::Docs, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.view == WorkspaceView::Docs && this.docs_tree_complete
        });
        let toggle = visual
            .debug_bounds("toggle-docs-tree-titles")
            .expect("docs tree title toggle button");
        let max_x_filenames = visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.session.panels.docs_tree_titles);
            this.tree_horizontal.handle.max_offset().x
        });

        visual.simulate_click(toggle.center(), Modifiers::default());
        settle(visual, &workspace, |this| {
            this.session.panels.docs_tree_titles
                && this
                    .markdown_titles
                    .cache
                    .contains_key(Path::new("plan-a.md"))
                && this
                    .markdown_titles
                    .cache
                    .contains_key(Path::new("plan-b.md"))
                && this
                    .markdown_titles
                    .cache
                    .contains_key(Path::new("untitled.md"))
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(this.session.panels.docs_tree_titles);
            assert_eq!(
                this.markdown_titles.get(Path::new("plan-a.md")),
                Some(Some(&"认证架构方案".into()))
            );
            assert_eq!(
                this.markdown_titles.get(Path::new("untitled.md")),
                Some(None)
            );
            assert!(this.tree_horizontal.handle.max_offset().x > max_x_filenames);
        });
        assert!(
            visual
                .debug_bounds("workspace-tree-row:untitled.md")
                .is_some()
        );

        let docs_plan_a = visual.debug_bounds("workspace-tree-row:plan-a.md").unwrap();
        visual.simulate_mouse_move(docs_plan_a.center(), None, Modifiers::default());
        visual
            .executor()
            .advance_clock(hover_delay + Duration::from_millis(32));
        settle(visual, &workspace, |_| true);
        assert!(
            visual
                .debug_bounds("hover-info-title:认证架构方案")
                .is_some()
        );

        // Verify persistence of docs_tree_titles across reopen.
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.flush_session(cx).unwrap();
            });
        });
        let repo = Repository::open(&root)?;
        assert!(store.session(&repo)?.panels.docs_tree_titles);
        let mut reopened = None;
        let (_, reopened_visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Workspace::with_config(
                    store.clone(),
                    config.clone(),
                    WorkspaceView::Docs,
                    window,
                    cx,
                )
            });
            reopened = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let reopened = reopened.unwrap();
        reopened_visual.simulate_resize(size(px(900.), px(560.)));
        reopened_visual.update(|window, cx| {
            reopened.update(cx, |this, cx| {
                this.open_repository(Location { root, file: None }, window, cx);
            });
        });
        settle(reopened_visual, &reopened, |this| this.docs_tree_complete);
        reopened_visual.update(|_, cx| {
            assert!(reopened.read(cx).session.panels.docs_tree_titles);
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn delete_active_tab_file_keeps_tree_focus_and_position_and_supports_enter_esc_tab_cancel()
    -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("a"))?;
        fs::create_dir_all(root.join("z"))?;
        fs::write(root.join("a/1.txt"), "one\n")?;
        fs::write(root.join("a/2.txt"), "two\n")?;
        fs::write(root.join("a/3.txt"), "three\n")?;
        fs::write(root.join("z/other.txt"), "other\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(640.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.repository_watch_active);

        // Open z/other.txt first (background tab) then open & collapse back/focus a/2.txt.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(PathBuf::from("z/other.txt"), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("z/other.txt"))
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.expanded.remove(Path::new("z"));
                this.open_file(PathBuf::from("a/2.txt"), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("a/2.txt")) && tree_row(this, "a/2.txt").is_some()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.focus_tree(PathBuf::from("a/2.txt"), window, cx);
            });
        });
        settle(visual, &workspace, |_| true);

        // Escape cancels delete dialog without removing the file.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_key_action(TreeAction::Delete, window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        visual.simulate_keystrokes("escape");
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| assert!(!window.has_active_dialog(cx)));
        assert!(root.join("a/2.txt").is_file());

        // Tab to Cancel + Enter must cancel rather than confirm delete.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_key_action(TreeAction::Delete, window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("tab enter");
        settle(visual, &workspace, |_| true);
        assert!(root.join("a/2.txt").is_file());

        // Direct Enter confirms delete; tree must not jump to z/other.txt and must focus next sibling a/3.txt.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_key_action(TreeAction::Delete, window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            !this.tree_busy
                && !root.join("a/2.txt").exists()
                && this.tabs.active() == Some(Path::new("z/other.txt"))
                && tree_row(this, "a/2.txt").is_none()
        });
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.tree_keyboard_path, Path::new("a/3.txt"));
            assert!(!this.expanded.contains(Path::new("z")));
            assert!(this.tree_focus.is_focused(window));
        });

        // Reveal in file tree (used by tab context menu) jumps to z/other.txt and expands z.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.reveal_in_file_tree(
                    PathBuf::from("z/other.txt"),
                    false,
                    false,
                    true,
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            this.expanded.contains(Path::new("z"))
                && this.tree_keyboard_path == Path::new("z/other.txt")
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn clipboard_image_paste_names_saves_and_reveals_the_file() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("images"))?;
        fs::write(root.join("images/readme.txt"), "")?;
        fs::write(root.join("images/clipboard.png"), b"existing")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(|cx| {
            gpui_component::init(cx);
            clipboard_images::init(cx);
        });
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([24, 48, 72, 255]))
            .write_to(&mut png, image::ImageFormat::Png)?;
        let image = Image::from_bytes(ImageFormat::Png, png.into_inner());
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        let select_all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        visual.simulate_resize(size(px(1000.), px(640.)));
        visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.activate_window();
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            this.repository_watch_active && tree_row(this, "images").is_some()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert!(this.tree_paste_available(cx));
                this.focus_tree("images".into(), window, cx);
            });
        });
        visual.simulate_keystrokes(paste);
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        visual.simulate_keystrokes("escape");
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| assert!(!window.has_active_dialog(cx)));
        assert_eq!(fs::read_dir(root.join("images"))?.count(), 2);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_action(
                    TreeAction::PasteEntry,
                    Some(Entry {
                        path: "images/readme.txt".into(),
                        directory: false,
                        symlink: false,
                        ignored: false,
                    }),
                    window,
                    cx,
                );
            });
            cx.write_to_clipboard(ClipboardItem::new_string("replacement".into()));
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| !this.tree_busy);
        assert!(visual.debug_bounds("clipboard-image-error").is_some());
        assert_eq!(fs::read(root.join("images/clipboard.png"))?, b"existing");

        visual.simulate_keystrokes(select_all);
        visual.simulate_input("../outside.png");
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |_| true);
        assert!(visual.debug_bounds("clipboard-image-error").is_some());
        assert!(!root.join("outside.png").exists());
        visual.simulate_keystrokes(select_all);
        visual.simulate_input("截图");
        let button = visual
            .debug_bounds("clipboard-image-save")
            .unwrap()
            .center();
        visual.simulate_click(button, Modifiers::default());
        settle(visual, &workspace, |this| {
            !this.tree_busy && this.tree_keyboard_path == Path::new("images/截图.png")
        });
        visual.update(|window, cx| assert!(!window.has_active_dialog(cx)));
        assert_eq!(fs::read(root.join("images/截图.png"))?, image.bytes);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file("images/readme.txt".into(), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| this.active_file().is_some());
        let editor = visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| editor.focus(window, cx));
            window.clear_notifications(cx);
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            editor
        });
        draw_tree_frame(visual, Duration::from_millis(350));
        visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
        visual.simulate_keystrokes(paste);
        visual.update(|window, cx| {
            assert_eq!(editor.read(cx).text().to_string(), "");
            assert_eq!(window.notifications(cx).len(), 1);
            window.clear_notifications(cx);
            let mut item = ClipboardItem::new_image(&image);
            item.entries
                .extend(ClipboardItem::new_string("text".into()).entries);
            cx.write_to_clipboard(item);
        });
        draw_tree_frame(visual, Duration::from_millis(350));
        visual.simulate_keystrokes(paste);
        visual.update(|window, cx| {
            assert_eq!(editor.read(cx).text().to_string(), "text");
            assert!(window.notifications(cx).is_empty());
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn same_dir_copy_and_cross_dir_conflict_dialogs_with_draft_cleanup_and_paste_fallback()
    -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(root.join("dst"))?;
        fs::write(root.join("src/dup.txt"), "new-copy\n")?;
        fs::write(root.join("dst/dup.txt"), "old-content\n")?;
        fs::write(root.join("dst/other.txt"), "other\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(640.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.repository_watch_active);

        // Make dst/dup.txt open with an unsaved draft.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(PathBuf::from("dst/dup.txt"), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("dst/dup.txt"))
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.active_file().unwrap().editor.clone();
                editor.update(cx, |editor, cx| {
                    editor.set_value("unsaved draft\n", window, cx)
                });
                this.editor_changed(editor, window, cx);
                assert!(this.tab_is_dirty(Path::new("dst/dup.txt")));
            });
        });

        // Expand src and select src/dup.txt; Ctrl+C then Paste onto file row src/dup.txt (parent = src).
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.reveal_in_file_tree(
                    PathBuf::from("src/dup.txt"),
                    false,
                    false,
                    true,
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| {
            tree_row(this, "src/dup.txt").is_some()
        });
        visual.simulate_keystrokes("ctrl-c");
        settle(visual, &workspace, |this| this.tree_clipboard.is_some());

        // Trigger PasteEntry on file row src/dup.txt (same dir copy must open rename dialog, NO auto-naming).
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_action(
                    TreeAction::PasteEntry,
                    Some(Entry {
                        path: PathBuf::from("src/dup.txt"),
                        directory: false,
                        symlink: false,
                        ignored: false,
                    }),
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.tree_busy);
        // Check dialog is open with rename input.
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        assert!(visual.debug_bounds("tree-conflict-rename-input").is_some());
        visual.simulate_input("dup-copy");
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            !this.tree_busy && root.join("src/dup-copy.txt").is_file()
        });
        assert_eq!(
            fs::read_to_string(root.join("src/dup-copy.txt"))?,
            "new-copy\n"
        );
        assert!(!root.join("src/dup copy.txt").exists());

        // Cross-directory conflict: copy src/dup.txt and paste onto file row dst/other.txt (parent = dst).
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_action(
                    TreeAction::PasteEntry,
                    Some(Entry {
                        path: PathBuf::from("dst/other.txt"),
                        directory: false,
                        symlink: false,
                        ignored: false,
                    }),
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |_| true);
        visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        // Escape cancels and resets tree_busy.
        visual.simulate_keystrokes("escape");
        settle(visual, &workspace, |this| !this.tree_busy);
        assert_eq!(
            fs::read_to_string(root.join("dst/dup.txt"))?,
            "old-content\n"
        );

        // Re-paste and press Enter (Replace): overwrites dst/dup.txt and discards dirty draft.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.tree_action(
                    TreeAction::PasteEntry,
                    Some(Entry {
                        path: PathBuf::from("dst/other.txt"),
                        directory: false,
                        symlink: false,
                        ignored: false,
                    }),
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            !this.tree_busy
                && fs::read_to_string(root.join("dst/dup.txt")).ok().as_deref()
                    == Some("new-copy\n")
                && !this.tab_is_dirty(Path::new("dst/dup.txt"))
        });
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.tree_keyboard_path, Path::new("dst/dup.txt"));
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn drop_on_file_row_sticky_header_and_root_area_with_indicator_overlay() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(root.join("00-src"))?;
        fs::create_dir_all(root.join("dir"))?;
        fs::write(root.join("00-src/aaa.txt"), "top\n")?;
        fs::write(root.join("00-src/empty-root.txt"), "root\n")?;
        fs::write(root.join("dir/anchor.txt"), "anchor\n")?;
        for idx in 0..24 {
            fs::write(root.join(format!("dir/item-{idx:02}.txt")), "item\n")?;
        }
        fs::write(root.join("z-bottom.txt"), "bottom\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(520.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.repository_watch_active);

        // Expand 00-src and dir so both 00-src/aaa.txt and dir/anchor.txt are in the top rows.
        let src_center = visual
            .debug_bounds("workspace-tree-row:00-src")
            .unwrap()
            .center();
        visual.simulate_click(src_center, Modifiers::default());
        settle(visual, &workspace, |this| {
            tree_row(this, "00-src/aaa.txt").is_some()
        });
        let dir_center = visual
            .debug_bounds("workspace-tree-row:dir")
            .unwrap()
            .center();
        visual.simulate_click(dir_center, Modifiers::default());
        settle(visual, &workspace, |this| {
            tree_row(this, "dir/anchor.txt").is_some()
        });

        let top_bounds = visual
            .debug_bounds("workspace-tree-row:00-src/aaa.txt")
            .unwrap()
            .center();
        let anchor_bounds = visual
            .debug_bounds("workspace-tree-row:dir/anchor.txt")
            .unwrap()
            .center();
        let modifiers = Modifiers::default();

        // 1. Drag 00-src/aaa.txt over file row dir/anchor.txt -> indicator appears, drop moves to dir/aaa.txt.
        visual.simulate_mouse_move(top_bounds, None, modifiers);
        visual.simulate_mouse_down(top_bounds, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            top_bounds + point(px(30.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        visual.simulate_mouse_move(anchor_bounds, MouseButton::Left, modifiers);
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        assert!(
            visual
                .debug_bounds("workspace-tree-drop-indicator")
                .is_some(),
            "drop indicator should appear when hovering a valid file row"
        );
        visual.simulate_mouse_up(anchor_bounds, MouseButton::Left, modifiers);
        settle(&mut visual, &workspace, |this| {
            !this.tree_busy
                && root.join("dir/aaa.txt").is_file()
                && !root.join("00-src/aaa.txt").exists()
        });
        assert!(
            visual
                .debug_bounds("workspace-tree-row:dir/aaa.txt")
                .is_some()
        );

        // 2. Invalid same-parent drag (dir/anchor.txt over dir/aaa.txt) must NOT show drop indicator.
        let anchor_center = visual
            .debug_bounds("workspace-tree-row:dir/anchor.txt")
            .unwrap()
            .center();
        let dir_top_center = visual
            .debug_bounds("workspace-tree-row:dir/aaa.txt")
            .unwrap()
            .center();
        visual.simulate_mouse_move(anchor_center, None, modifiers);
        visual.simulate_mouse_down(anchor_center, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            anchor_center + point(px(30.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        visual.simulate_mouse_move(dir_top_center, MouseButton::Left, modifiers);
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        assert!(
            visual
                .debug_bounds("workspace-tree-drop-indicator")
                .is_none(),
            "drop indicator must stay hidden for invalid same-parent hover"
        );
        visual.simulate_mouse_up(dir_top_center, MouseButton::Left, modifiers);
        draw_tree_frame(&mut visual, Duration::from_millis(16));

        // 3. Scroll down near end of dir so sticky header `dir` and `z-bottom.txt` are both visible;
        //    drag z-bottom.txt onto sticky header `workspace-tree-sticky-row:dir` -> moves to dir/z-bottom.txt.
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                let target = this.rows.len().saturating_sub(1);
                this.tree_scroll
                    .scroll_to_item(target, ScrollStrategy::Bottom);
            });
        });
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        let sticky_center = visual
            .debug_bounds("workspace-tree-sticky-row:dir")
            .expect("sticky dir header should be pinned")
            .center();
        let bottom_center = visual
            .debug_bounds("workspace-tree-row:z-bottom.txt")
            .expect("z-bottom.txt should be visible below dir")
            .center();
        visual.simulate_mouse_move(bottom_center, None, modifiers);
        visual.simulate_mouse_down(bottom_center, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            bottom_center + point(px(30.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        visual.simulate_mouse_move(sticky_center, MouseButton::Left, modifiers);
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        assert!(
            visual
                .debug_bounds("workspace-tree-drop-indicator")
                .is_some(),
            "drop indicator should appear on sticky dir header"
        );
        visual.simulate_mouse_up(sticky_center, MouseButton::Left, modifiers);
        settle(&mut visual, &workspace, |this| {
            !this.tree_busy
                && root.join("dir/z-bottom.txt").is_file()
                && !root.join("z-bottom.txt").exists()
        });

        // 4. Collapse `dir` to expose empty root area below rows, and drag `00-src/empty-root.txt`
        //    onto empty tree space to move it to the repository root.
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.expanded.remove(Path::new("dir"));
                this.tree_scroll.scroll_to_item(0, ScrollStrategy::Top);
                this.rebuild_tree();
                cx.notify();
            });
        });
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        let empty_root_center = visual
            .debug_bounds("workspace-tree-row:00-src/empty-root.txt")
            .unwrap()
            .center();
        let empty_space = visual
            .debug_bounds("workspace-file-tree-viewport")
            .map(|b| point(b.center().x, b.bottom() - px(24.)))
            .unwrap();
        visual.simulate_mouse_move(empty_root_center, None, modifiers);
        visual.simulate_mouse_down(empty_root_center, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            empty_root_center + point(px(30.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        visual.simulate_mouse_move(empty_space, MouseButton::Left, modifiers);
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        draw_tree_frame(&mut visual, Duration::from_millis(16));
        assert!(
            visual
                .debug_bounds("workspace-tree-drop-indicator")
                .is_some(),
            "drop indicator should appear over empty tree root area"
        );
        visual.simulate_mouse_up(empty_space, MouseButton::Left, modifiers);
        settle(&mut visual, &workspace, |this| {
            !this.tree_busy
                && root.join("empty-root.txt").is_file()
                && !root.join("00-src/empty-root.txt").exists()
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn unsaved_tab_close_dialog_enter_esc_and_lock_safety() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join("dirty.txt"), "saved\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(560.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, &workspace, |this| this.repository_watch_active);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(PathBuf::from("dirty.txt"), false, window, cx);
            });
        });
        settle(visual, &workspace, |this| {
            this.tabs.active() == Some(Path::new("dirty.txt"))
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let editor = this.active_file().unwrap().editor.clone();
                editor.update(cx, |editor, cx| editor.set_value("edited\n", window, cx));
                this.editor_changed(editor, window, cx);
                this.confirm_tab_close(PathBuf::from("dirty.txt"), window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("escape");
        settle(visual, &workspace, |_| true);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.confirming_close);
            assert!(this.tabs.index(Path::new("dirty.txt")).is_some());
        });

        // Locked path during confirm_tab_close must not close on Enter and must clear confirming_close on Esc.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.confirm_tab_close(PathBuf::from("dirty.txt"), window, cx);
                this.saving.insert(PathBuf::from("dirty.txt"));
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |_| true);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(this.tabs.index(Path::new("dirty.txt")).is_some());
            assert!(this.confirming_close);
        });
        visual.simulate_keystrokes("escape");
        settle(visual, &workspace, |_| true);
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(!this.confirming_close);
        });

        // Unlocked confirm_tab_close closes tab on Enter.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.saving.remove(Path::new("dirty.txt"));
                this.confirm_tab_close(PathBuf::from("dirty.txt"), window, cx);
            });
        });
        settle(visual, &workspace, |_| true);
        visual.simulate_keystrokes("enter");
        settle(visual, &workspace, |this| {
            this.tabs.index(Path::new("dirty.txt")).is_none() && !this.confirming_close
        });
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn file_tree_delete_menu_item_paints_danger_icon() -> Result<()> {
        use gpui::{HeadlessAppContext, MouseDownEvent, MouseUpEvent, PlatformInput};
        use gpui_wgpu::WgpuHeadlessRenderer;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join("alpha.txt"), "alpha\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["-C", root.to_str().unwrap(), "add", "."])
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args([
                    "-C",
                    root.to_str().unwrap(),
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@e",
                    "commit",
                    "-qm",
                    "init",
                ])
                .status()?
                .success()
        );

        let color_bytes = |color: gpui::Hsla| -> [u8; 4] {
            let rgba: gpui::Rgba = color.into();
            [
                (rgba.r * 255.).round() as u8,
                (rgba.g * 255.).round() as u8,
                (rgba.b * 255.).round() as u8,
                (rgba.a * 255.).round() as u8,
            ]
        };

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let repo = Repository::open(&root)?;
            let mut cx = HeadlessAppContext::with_platform(
                crate::test_support::text_system(true),
                Arc::new(gpui_kit_assets::AllAssets),
                || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
            );
            let store = Arc::new(Store::new(fixture.path().join(format!("state-{mode:?}")))?);
            let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
            let mut workspace = None;
            let handle = cx.update(|cx| {
                gpui_component::init(cx);
                cx.set_reduce_motion(true);
                cx.open_window(
                    gpui::WindowOptions {
                        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(900.), px(720.)),
                        ))),
                        focus: true,
                        show: true,
                        ..Default::default()
                    },
                    |window, cx| {
                        let view = cx.new(|cx| {
                            Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
                        });
                        view.update(cx, |this, cx| {
                            this.apply_repository(repo, Default::default(), None, None, window, cx);
                        });
                        workspace = Some(view.clone());
                        cx.new(|cx| gpui_component::Root::new(view, window, cx))
                    },
                )
            })?;
            let workspace = workspace.unwrap();
            let bounds = loop {
                cx.run_until_parked();
                let bounds = cx.update_window(handle.into(), |_, window, cx| {
                    super::apply_theme(mode, cx);
                    window.set_scale_factor(1.);
                    window.draw(cx).clear(cx);
                    let this = workspace.read(cx);
                    (!this.rows.is_empty())
                        .then(|| this.tree_scroll.0.borrow().base_handle.bounds())
                })?;
                if let Some(bounds) = bounds.filter(|bounds| bounds.size.height > px(0.)) {
                    break bounds;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "file tree viewport should lay out"
                );
                std::thread::sleep(Duration::from_millis(10));
            };

            let position = point(bounds.left() + px(40.), bounds.top() + px(12.));
            let expected = color_bytes(Palette::for_mode(mode).danger);
            let (left, top) = (position.x.as_f32() as u32, position.y.as_f32() as u32);
            let find_danger = |image: &image::RgbaImage| {
                (top..image.height()).find(|&y| {
                    (left..(left + 48).min(image.width())).any(|x| {
                        let pixel = image.get_pixel(x, y).0;
                        (0..3).all(|channel| pixel[channel].abs_diff(expected[channel]) <= 8)
                    })
                })
            };
            let before = cx.capture_screenshot(handle.into())?;
            assert!(
                find_danger(&before).is_none(),
                "tree pane should not paint {mode:?} danger color before opening menu"
            );

            cx.update_window(handle.into(), |_, window, cx| {
                window.simulate_mouse_move(position, cx);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Right,
                        position,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Right,
                        position,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            })?;
            cx.run_until_parked();
            let _ = cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))?;
            let after = cx.capture_screenshot(handle.into())?;
            assert!(
                find_danger(&after).is_some(),
                "file tree Delete menu item must paint the {mode:?} theme danger icon color"
            );
        }
        Ok(())
    }
}
