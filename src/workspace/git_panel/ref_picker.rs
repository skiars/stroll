use gpui_component::{
    Icon, IndexPath, Selectable, Size as ControlSize, StyleSized as _, ThemeMode,
    list::{List, ListDelegate, ListState as PickerList},
    menu::ContextMenuExt as _,
    popover::Popover,
};

use super::*;
use crate::{
    paths,
    repository::{SubRepoKind, Worktree},
    workspace::{
        hover_info::{BranchHover, Info},
        worktree_marker,
    },
};

const ROW_HEIGHT: Pixels = px(29.);
const RECENT_LIMIT: usize = 32;
const SYNC_ARROW: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M5 8V2M2.7 4.3 5 2l2.3 2.3" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Local,
    Remote,
    Tags,
}

impl Group {
    const ALL: [Self; 3] = [Self::Local, Self::Remote, Self::Tags];

    fn label(self) -> SharedString {
        match self {
            Self::Local => t!("git.local_branches"),
            Self::Remote => t!("git.remote_branches"),
            Self::Tags => t!("git.tags"),
        }
        .into()
    }

    fn icon(self) -> IconName {
        match self {
            Self::Local => IconName::GitBranch,
            Self::Remote => IconName::Cloud,
            Self::Tags => IconName::Tag,
        }
    }
}

struct RefChoice {
    reference: String,
    name: SharedString,
    group: Group,
    current: bool,
    tracking: Option<git::Tracking>,
    oid: Option<String>,
}

pub(super) fn branch_status(
    reference: &str,
    current: bool,
    occupied: bool,
    tracking: Option<&git::Tracking>,
    cx: &App,
) -> Option<Div> {
    let mode = cx.theme().mode;
    let colors = Palette::for_mode(mode);
    let sync = tracking.and_then(|tracking| sync_status(tracking, colors, mode));
    let marker = (current || occupied).then(|| {
        let kind = if current { "current" } else { "worktree" };
        let selector = format!("git-ref-{kind}:{reference}");
        worktree_marker(current, colors).debug_selector(move || selector.clone())
    });
    if sync.is_none() && marker.is_none() {
        return None;
    }
    Some(
        h_flex()
            .gap(px(6.))
            .flex_shrink_0()
            .when_some(sync, |row, status| {
                let selector = format!("git-ref-sync:{reference}");
                row.child(status.debug_selector(move || selector.clone()))
            })
            .children(marker),
    )
}

impl RefChoice {
    fn hover_info(&self, worktree: Option<&Worktree>) -> Info {
        let mut info = Info::new(self.name.clone());
        info.badge = if self.current {
            Some(t!("git.current_worktree").into())
        } else {
            worktree.map(|tree| worktree_label(tree.main).into())
        };
        info.commit(self.oid.as_deref());
        if let Some(tree) = worktree {
            info.row(t!("hover.worktree_path"), paths::display(&tree.root));
        }
        if let Some(tracking) = &self.tracking {
            info.row(
                t!("hover.upstream"),
                branch_name(&tracking.reference).to_owned(),
            );
            if tracking.gone {
                info.row(t!("hover.tracking"), t!("git.upstream_gone"));
            } else {
                info.row(
                    t!("hover.tracking"),
                    format!(
                        "{} · {}",
                        t!("git.ref_ahead", count = tracking.ahead),
                        t!("git.ref_behind", count = tracking.behind),
                    ),
                );
            }
        }
        if self.reference != "HEAD" && self.group != Group::Tags {
            info.branch_to_copy = Some(self.name.clone());
        }
        info
    }

    fn tooltip(&self, worktree: Option<bool>) -> SharedString {
        let mut details = vec![self.name.to_string()];
        if self.current {
            details.push(t!("git.current_worktree").into_owned());
        } else if let Some(main) = worktree {
            details.push(worktree_label(main).into_owned());
        }
        if let Some(tracking) = &self.tracking {
            details.push(
                t!(
                    "git.ref_upstream",
                    upstream = branch_name(&tracking.reference)
                )
                .into_owned(),
            );
            if tracking.gone {
                details.push(t!("git.upstream_gone").into_owned());
            } else {
                if tracking.behind > 0 {
                    details.push(t!("git.ref_behind", count = tracking.behind).into_owned());
                }
                if tracking.ahead > 0 {
                    details.push(t!("git.ref_ahead", count = tracking.ahead).into_owned());
                }
            }
        }
        details.join(" · ").into()
    }
}

fn worktree_label(main: bool) -> Cow<'static, str> {
    if main {
        t!("git.main_worktree")
    } else {
        t!("git.worktree_badge")
    }
}

fn sync_status(tracking: &git::Tracking, colors: Palette, mode: ThemeMode) -> Option<Div> {
    if !tracking.gone && tracking.ahead == 0 && tracking.behind == 0 {
        return None;
    }
    let ahead_color: Hsla = rgb(if mode.is_dark() { 0x93dcc6 } else { 0x146953 }).into();
    let count = |value: usize, down: bool, color: Hsla| {
        h_flex()
            .gap(px(1.))
            .text_color(color)
            .child(
                Icon::default()
                    .data(SYNC_ARROW)
                    .with_size(px(10.))
                    .text_color(color)
                    .when(down, |arrow| arrow.rotate(radians(std::f32::consts::PI))),
            )
            .child(value.to_string())
    };
    Some(
        h_flex()
            .flex_shrink_0()
            .gap(px(4.))
            .text_size(GIT_BADGE_SIZE)
            .when(tracking.gone, |row| {
                row.child(icon(IconName::Unlink2, colors.warning, 11.))
            })
            .when(!tracking.gone && tracking.behind > 0, |row| {
                row.child(count(tracking.behind, true, colors.warning))
            })
            .when(!tracking.gone && tracking.ahead > 0, |row| {
                row.child(count(tracking.ahead, false, ahead_color))
            }),
    )
}

#[derive(Clone, Copy)]
enum Row {
    Ref(usize),
    Toggle {
        group: Group,
        count: usize,
        expanded: bool,
    },
}

struct Section {
    group: Group,
    rows: Vec<Row>,
}

struct RefList {
    panel: WeakEntity<GitPanel>,
    refs: Vec<RefChoice>,
    sections: Vec<Section>,
    query: String,
    selected: String,
    cursor: Option<IndexPath>,
    expanded: [bool; 2],
    worktrees: HashMap<String, Worktree>,
    branch_hover: BranchHover,
}

impl RefList {
    fn rebuild(&mut self) {
        let needle = self.query.to_lowercase();
        let mut sections: Vec<Section> = Vec::new();
        for group in Group::ALL {
            let rows = self
                .refs
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.group == group
                        && (needle.is_empty()
                            || item.name.to_lowercase().contains(&needle)
                            || item.tracking.as_ref().is_some_and(|tracking| {
                                branch_name(&tracking.reference)
                                    .to_lowercase()
                                    .contains(&needle)
                            }))
                })
                .map(|(index, _)| Row::Ref(index))
                .collect::<Vec<_>>();
            if rows.is_empty() {
                continue;
            }
            if let (Some(section), Some(expanded)) = (
                sections.first_mut(),
                self.query.is_empty().then(|| self.is_expanded(group)),
            ) {
                section.rows.push(Row::Toggle {
                    group,
                    count: rows.len(),
                    expanded,
                });
                if expanded {
                    section.rows.extend(rows);
                }
            } else {
                sections.push(Section { group, rows });
            }
        }
        self.sections = sections;
    }

    fn is_expanded(&self, group: Group) -> bool {
        match group {
            Group::Local => true,
            Group::Remote => self.expanded[0],
            Group::Tags => self.expanded[1],
        }
    }

    fn toggle(&mut self, group: Group) {
        match group {
            Group::Remote => self.expanded[0] = !self.expanded[0],
            Group::Tags => self.expanded[1] = !self.expanded[1],
            Group::Local => return,
        }
        self.rebuild();
    }

    fn row(&self, ix: IndexPath) -> Option<Row> {
        self.sections.get(ix.section)?.rows.get(ix.row).copied()
    }

    fn highlighted(&self, ix: Option<IndexPath>) -> Option<&str> {
        match self.row(ix?)? {
            Row::Ref(index) => Some(&self.refs[index].reference),
            Row::Toggle { .. } => None,
        }
    }

    fn position(&self, reference: &str) -> Option<IndexPath> {
        self.sections
            .iter()
            .enumerate()
            .find_map(|(section, group)| {
                group.rows.iter().position(|row| {
                matches!(row, Row::Ref(index) if self.refs[*index].reference == reference)
            }).map(|row| IndexPath::default().section(section).row(row))
            })
    }
}

impl ListDelegate for RefList {
    type Item = RefRow;

    fn sections_count(&self, _: &App) -> usize {
        self.sections.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.sections
            .get(section)
            .map_or(0, |section| section.rows.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Option<impl IntoElement> {
        Some(
            h_flex()
                .h(px(24.))
                .px(px(8.))
                .text_size(GIT_BADGE_SIZE)
                .text_color(Palette::for_mode(cx.theme().mode).muted)
                .child(self.sections.get(section)?.group.label()),
        )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Option<RefRow> {
        let mode = cx.theme().mode;
        let colors = Palette::for_mode(mode);
        let row = match self.row(ix)? {
            Row::Ref(index) => {
                let choice = &self.refs[index];
                let name = choice.reference.clone();
                let worktree = self.worktrees.get(&name);
                let label = choice.tooltip(worktree.map(|tree| tree.main));
                RefRow {
                    id: SharedString::from(format!("git-ref:{name}")).into(),
                    selector: format!("git-ref:{name}"),
                    label: label.clone(),
                    tooltip: Some((choice.hover_info(worktree), self.branch_hover.clone())),
                    expanded: None,
                    committed: name == self.selected,
                    keyboard: false,
                    branch_menu: choice.oid.as_ref().and_then(|oid| {
                        if name.starts_with("refs/heads/") || name.starts_with("refs/remotes/") {
                            Some(RefMenu::Branch(super::management::BranchMenu::new(
                                self.panel.clone(),
                                git::Branch {
                                    label: choice.name.to_string(),
                                    reference: name.clone(),
                                    oid: oid.clone(),
                                    remote: choice.group == Group::Remote,
                                    tracking: choice.tracking.clone(),
                                },
                                choice.current,
                                worktree.cloned(),
                            )))
                        } else if choice.group == Group::Tags {
                            Some(RefMenu::Start {
                                panel: self.panel.clone(),
                                start: super::management::StartPoint::Tag {
                                    reference: name.clone(),
                                    label: choice.name.to_string(),
                                    oid: oid.clone(),
                                },
                                copy_tag: Some(choice.name.clone()),
                            })
                        } else if name == "HEAD" {
                            Some(RefMenu::Start {
                                panel: self.panel.clone(),
                                start: super::management::StartPoint::Commit {
                                    oid: oid.clone(),
                                    short: git::short(oid).to_owned(),
                                    subject: String::new(),
                                },
                                copy_tag: None,
                            })
                        } else {
                            None
                        }
                    }),
                    body: h_flex()
                        .size_full()
                        .gap(px(6.))
                        .child(icon(choice.group.icon(), colors.muted, 13.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(choice.name.clone()),
                        )
                        .when(choice.group == Group::Local, |row| {
                            row.children(branch_status(
                                &name,
                                choice.current,
                                worktree.is_some(),
                                choice.tracking.as_ref(),
                                cx,
                            ))
                        })
                        .into_any_element(),
                }
            }
            Row::Toggle {
                group,
                count,
                expanded,
            } => {
                let id = match group {
                    Group::Remote => "git-ref-remote",
                    Group::Tags => "git-ref-tags",
                    Group::Local => unreachable!(),
                };
                let label = group.label();
                RefRow {
                    id: id.into(),
                    selector: id.into(),
                    label: format!("{label} ({count})").into(),
                    tooltip: None,
                    expanded: Some(expanded),
                    committed: false,
                    keyboard: false,
                    branch_menu: None,
                    body: h_flex()
                        .size_full()
                        .gap(px(6.))
                        .text_size(GIT_BADGE_SIZE)
                        .text_color(colors.muted)
                        .child(icon(
                            if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            colors.muted,
                            12.,
                        ))
                        .child(div().flex_1().child(label))
                        .child(count.to_string())
                        .into_any_element(),
                }
            }
        };
        Some(row)
    }

    fn perform_search(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Task<()> {
        self.query = query.to_owned();
        self.rebuild();
        if !query.is_empty() && !self.sections.is_empty() {
            cx.defer_in(window, |list, window, cx| {
                if list.selected_index().is_none()
                    && !list.delegate().query.is_empty()
                    && !list.delegate().sections.is_empty()
                {
                    list.set_selected_index(Some(IndexPath::default()), window, cx);
                    cx.notify();
                }
            });
        }
        cx.notify();
        Task::ready(())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> impl IntoElement {
        div()
            .px_2()
            .py_2()
            .text_color(Palette::for_mode(cx.theme().mode).muted)
            .child(t!("git.no_matching_refs"))
    }

    fn set_selected_index(
        &mut self,
        cursor: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<PickerList<Self>>,
    ) {
        self.cursor = cursor;
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<PickerList<Self>>) {
        let Some(row) = self.cursor.and_then(|index| self.row(index)) else {
            return;
        };
        match row {
            Row::Toggle { group, .. } => self.toggle(group),
            Row::Ref(index) => {
                let reference = self.refs[index].reference.clone();
                let panel = self.panel.clone();
                window.defer(cx, move |window, cx| {
                    _ = panel.update(cx, |panel, cx| {
                        panel.ref_picker.open = false;
                        panel.ref_picker.trigger.focus(window, cx);
                        if panel
                            .history
                            .as_ref()
                            .is_some_and(|history| history.has_browsable_ref(&reference))
                        {
                            panel.select_branch(reference, window, cx);
                        }
                        cx.notify();
                    });
                });
            }
        }
    }
}

#[derive(Clone)]
enum RefMenu {
    Branch(super::management::BranchMenu),
    Start {
        panel: WeakEntity<GitPanel>,
        start: super::management::StartPoint,
        copy_tag: Option<SharedString>,
    },
}

impl RefMenu {
    fn menu(&self, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        match self {
            Self::Branch(branch) => branch.menu(menu, cx),
            Self::Start {
                panel,
                start,
                copy_tag,
            } => {
                let busy = panel
                    .read_with(cx, |panel, cx| panel.writes_busy(cx))
                    .unwrap_or(true);
                let create = super::management::create_action_color(cx.theme().mode);
                let branch_panel = panel.clone();
                let branch_start = start.clone();
                let tree_panel = panel.clone();
                let tree_start = start.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(t!("git.branch_create_from"))
                            .icon(super::management::menu_icon(
                                IconName::Plus,
                                Some(create),
                                !busy,
                            ))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                _ = branch_panel.update(cx, |panel, cx| {
                                    panel.set_ref_picker_open(false, window, cx);
                                    panel.open_branch_form(
                                        branch_start.clone(),
                                        false,
                                        String::new(),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(t!("git.new_worktree_menu"))
                            .icon(super::management::menu_icon(
                                IconName::FolderGit2,
                                Some(create),
                                !busy,
                            ))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                _ = tree_panel.update(cx, |panel, cx| {
                                    panel.set_ref_picker_open(false, window, cx);
                                    panel.open_worktree_form(tree_start.clone(), window, cx);
                                });
                            }),
                    );
                if let Some(tag) = copy_tag.clone() {
                    let colors = Palette::for_mode(cx.theme().mode);
                    let tag_name = tag.to_string();
                    let oid = start.oid().to_owned();
                    let push_panel = panel.clone();
                    let push_tag = tag_name.clone();
                    let push_oid = oid.clone();
                    let del_panel = panel.clone();
                    let del_tag = tag_name.clone();
                    let del_oid = oid;
                    let del_remote_panel = panel.clone();
                    let del_remote_tag = tag_name;
                    menu = menu
                        .separator()
                        .item(
                            PopupMenuItem::new(t!("git.copy_tag_name"))
                                .icon(IconName::Copy)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        tag.to_string(),
                                    ));
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(t!("git.push_tag_menu"))
                                .icon(super::management::menu_icon(
                                    IconName::Upload,
                                    Some(colors.accent),
                                    !busy,
                                ))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    _ = push_panel.update(cx, |panel, cx| {
                                        panel.set_ref_picker_open(false, window, cx);
                                        panel.open_push_tag_form(
                                            push_tag.clone(),
                                            push_oid.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(t!("git.delete_tag_menu"))
                                .icon(super::management::menu_icon(
                                    IconName::Trash,
                                    Some(colors.danger),
                                    !busy,
                                ))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    _ = del_panel.update(cx, |panel, cx| {
                                        panel.set_ref_picker_open(false, window, cx);
                                        panel.open_delete_tag_confirm(
                                            del_tag.clone(),
                                            del_oid.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(t!("git.delete_remote_tag_menu"))
                                .icon(super::management::menu_icon(
                                    IconName::Cloud,
                                    Some(colors.danger),
                                    !busy,
                                ))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    _ = del_remote_panel.update(cx, |panel, cx| {
                                        panel.set_ref_picker_open(false, window, cx);
                                        panel.open_delete_remote_tag_form(
                                            del_remote_tag.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                }
                menu
            }
        }
    }
}

#[derive(IntoElement)]
struct RefRow {
    id: ElementId,
    selector: String,
    label: SharedString,
    tooltip: Option<(Info, BranchHover)>,
    expanded: Option<bool>,
    committed: bool,
    keyboard: bool,
    body: AnyElement,
    branch_menu: Option<RefMenu>,
}

impl Selectable for RefRow {
    fn selected(mut self, selected: bool) -> Self {
        self.keyboard = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.keyboard
    }
}

impl RenderOnce for RefRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let row = div()
            .id(self.id)
            .debug_selector(move || self.selector.clone())
            .w_full()
            .h(ROW_HEIGHT)
            .px(px(7.))
            .rounded(px(5.))
            .text_size(cx.theme().control_font_size)
            .text_color(colors.ink)
            .aria_label(self.label)
            .cursor_pointer()
            .when(self.committed || self.keyboard, |row| {
                row.bg(colors.accent.alpha(if self.keyboard { 0.18 } else { 0.1 }))
            })
            .when(!self.committed && !self.keyboard, |row| {
                row.hover(|style| style.bg(colors.ink.alpha(0.07)))
            })
            .when(self.committed, |row| row.font_semibold())
            .when_some(self.expanded, |row, expanded| row.aria_expanded(expanded))
            .when_some(self.tooltip, |row, (info, hover)| info.attach(row, hover))
            .child(self.body);
        if let Some(branch) = self.branch_menu {
            row.context_menu(move |menu, _, cx| branch.menu(menu, cx))
                .shared_layer()
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepoGroup {
    Main,
    Submodules,
    Nested,
}

impl RepoGroup {
    fn selector(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Submodules => "submodules",
            Self::Nested => "nested",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Main => t!("git.main_repository"),
            Self::Submodules => t!("git.submodules"),
            Self::Nested => t!("git.nested_repositories"),
        }
        .into()
    }
}

#[derive(Clone)]
struct RepoChoice {
    target: Option<PathBuf>,
    label: SharedString,
    branch: String,
    changed_count: usize,
    group: RepoGroup,
    active: bool,
}

struct RepoSection {
    group: RepoGroup,
    rows: Vec<usize>,
}

struct RepoList {
    panel: WeakEntity<GitPanel>,
    repos: Vec<RepoChoice>,
    sections: Vec<RepoSection>,
    query: String,
    cursor: Option<IndexPath>,
}

impl RepoList {
    fn rebuild(&mut self) {
        let query = self.query.trim().to_lowercase();
        let mut sections = Vec::new();
        for group in [RepoGroup::Main, RepoGroup::Submodules, RepoGroup::Nested] {
            let rows: Vec<usize> = self
                .repos
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.group == group
                        && (query.is_empty()
                            || item.label.to_lowercase().contains(&query)
                            || item.branch.to_lowercase().contains(&query))
                })
                .map(|(ix, _)| ix)
                .collect();
            if !rows.is_empty() {
                sections.push(RepoSection { group, rows });
            }
        }
        self.sections = sections;
    }

    fn item_at(&self, ix: IndexPath) -> Option<&RepoChoice> {
        let &index = self.sections.get(ix.section)?.rows.get(ix.row)?;
        self.repos.get(index)
    }

    fn active_position(&self) -> Option<IndexPath> {
        self.sections
            .iter()
            .enumerate()
            .find_map(|(section, group)| {
                group
                    .rows
                    .iter()
                    .position(|&index| self.repos[index].active)
                    .map(|row| IndexPath::default().section(section).row(row))
            })
    }
}

impl ListDelegate for RepoList {
    type Item = RefRow;

    fn sections_count(&self, _: &App) -> usize {
        self.sections.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.sections
            .get(section)
            .map_or(0, |section| section.rows.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Option<impl IntoElement> {
        let group = self.sections.get(section)?.group;
        Some(
            h_flex()
                .debug_selector(move || format!("git-repo-section:{}", group.selector()))
                .h(px(24.))
                .px(px(8.))
                .text_size(GIT_BADGE_SIZE)
                .text_color(Palette::for_mode(cx.theme().mode).muted)
                .child(group.label()),
        )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Option<RefRow> {
        let colors = Palette::for_mode(cx.theme().mode);
        let choice = self.item_at(ix)?;
        let selector = match &choice.target {
            None => "git-repo-item:main".to_owned(),
            Some(rel) => format!(
                "git-repo-item:{}",
                rel.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/")
            ),
        };
        let icon_name = match choice.group {
            RepoGroup::Main | RepoGroup::Submodules => IconName::FolderGit2,
            RepoGroup::Nested => IconName::Folder,
        };
        let icon_color = if choice.active {
            colors.accent
        } else {
            colors.muted
        };
        Some(RefRow {
            id: SharedString::from(selector.clone()).into(),
            selector,
            label: choice.label.clone(),
            tooltip: None,
            expanded: None,
            committed: choice.active,
            keyboard: false,
            branch_menu: None,
            body: h_flex()
                .size_full()
                .gap(px(6.))
                .child(icon(icon_name, icon_color, 13.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(choice.label.clone()),
                )
                .when(!choice.branch.is_empty(), |row| {
                    row.child(
                        div()
                            .max_w(px(110.))
                            .truncate()
                            .text_size(GIT_BADGE_SIZE)
                            .text_color(colors.muted)
                            .font_family(crate::workspace::ui_code_font(cx))
                            .child(choice.branch.clone()),
                    )
                })
                .when(choice.changed_count > 0, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(4.))
                            .rounded(px(4.))
                            .bg(colors.soft)
                            .text_size(GIT_BADGE_SIZE)
                            .text_color(colors.accent)
                            .child(choice.changed_count.to_string()),
                    )
                })
                .when(choice.active, |row| {
                    row.child(icon(IconName::Check, colors.accent, 13.))
                })
                .into_any_element(),
        })
    }

    fn perform_search(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> Task<()> {
        self.query = query.to_owned();
        self.rebuild();
        if !query.is_empty() && !self.sections.is_empty() {
            cx.defer_in(window, |list, window, cx| {
                if list.selected_index().is_none()
                    && !list.delegate().query.is_empty()
                    && !list.delegate().sections.is_empty()
                {
                    list.set_selected_index(Some(IndexPath::default()), window, cx);
                    cx.notify();
                }
            });
        }
        cx.notify();
        Task::ready(())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<PickerList<Self>>,
    ) -> impl IntoElement {
        div()
            .px_2()
            .py_2()
            .text_color(Palette::for_mode(cx.theme().mode).muted)
            .child(t!("git.no_matching_refs"))
    }

    fn set_selected_index(
        &mut self,
        cursor: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<PickerList<Self>>,
    ) {
        self.cursor = cursor;
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<PickerList<Self>>) {
        let Some(target) = self
            .cursor
            .and_then(|ix| self.item_at(ix))
            .map(|c| c.target.clone())
        else {
            return;
        };
        let panel = self.panel.clone();
        window.defer(cx, move |window, cx| {
            _ = panel.update(cx, |panel, cx| {
                panel.ref_picker.repo_open = false;
                panel.ref_picker.repo_trigger.focus(window, cx);
                panel.select_subrepo(target, window, cx);
                cx.notify();
            });
        });
    }
}

pub(super) struct RefPicker {
    list: Entity<PickerList<RefList>>,
    trigger: FocusHandle,
    open: bool,
    repo_list: Entity<PickerList<RepoList>>,
    repo_trigger: FocusHandle,
    repo_open: bool,
    worktree_task: Task<()>,
    pub(super) recent: Vec<String>,
}

impl RefPicker {
    pub(super) fn new(
        recent: Vec<String>,
        window: &mut Window,
        cx: &mut Context<GitPanel>,
    ) -> Self {
        let panel = cx.weak_entity();
        let repo_panel = panel.clone();
        Self {
            trigger: cx.focus_handle(),
            list: cx.new(|cx| {
                PickerList::new(
                    RefList {
                        panel,
                        refs: Vec::new(),
                        sections: Vec::new(),
                        query: String::new(),
                        selected: String::new(),
                        cursor: None,
                        expanded: [false; 2],
                        worktrees: HashMap::new(),
                        branch_hover: BranchHover::default(),
                    },
                    window,
                    cx,
                )
                .searchable(true)
            }),
            open: false,
            repo_trigger: cx.focus_handle(),
            repo_list: cx.new(|cx| {
                PickerList::new(
                    RepoList {
                        panel: repo_panel,
                        repos: Vec::new(),
                        sections: Vec::new(),
                        query: String::new(),
                        cursor: None,
                    },
                    window,
                    cx,
                )
                .searchable(true)
            }),
            repo_open: false,
            worktree_task: Task::ready(()),
            recent,
        }
    }

    pub(super) fn reset_for_repo(&mut self, window: &mut Window, cx: &mut Context<GitPanel>) {
        self.open = false;
        self.worktree_task = Task::ready(());
        self.list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            delegate.refs.clear();
            delegate.sections.clear();
            delegate.selected.clear();
            delegate.worktrees.clear();
            list.set_selected_index(None, window, cx);
            cx.notify();
        });
    }

    pub(super) fn remember(&mut self, reference: &str) {
        if reference.starts_with("refs/heads/") {
            self.recent.retain(|item| item != reference);
            self.recent.insert(0, reference.to_owned());
            self.recent.truncate(RECENT_LIMIT);
        }
    }

    pub(super) fn update(
        &mut self,
        history: &History,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<GitPanel>,
    ) {
        let checkout = history.checkout.as_deref().unwrap_or("HEAD");
        let mut refs = history
            .branches
            .iter()
            .map(|branch| RefChoice {
                reference: branch.reference.clone(),
                name: branch.label.clone().into(),
                group: if branch.remote {
                    Group::Remote
                } else {
                    Group::Local
                },
                current: branch.reference == checkout,
                tracking: branch.tracking.clone(),
                oid: Some(branch.oid.clone()),
            })
            .collect::<Vec<_>>();
        if !refs.iter().any(|item| item.current) {
            refs.push(RefChoice {
                reference: checkout.to_owned(),
                name: if checkout == "HEAD" {
                    t!("git.detached_head").into()
                } else {
                    branch_name(checkout).to_owned().into()
                },
                group: Group::Local,
                current: true,
                tracking: None,
                oid: history.head.clone(),
            });
        }
        let recent_rank = |reference: &str| {
            self.recent
                .iter()
                .position(|item| item == reference)
                .unwrap_or(RECENT_LIMIT)
        };
        refs.sort_by(|a, b| {
            (!a.current, recent_rank(&a.reference), a.name.as_ref()).cmp(&(
                !b.current,
                recent_rank(&b.reference),
                b.name.as_ref(),
            ))
        });
        let mut tags = history
            .refs
            .iter()
            .flat_map(|(oid, items)| items.iter().map(move |item| (item, oid)))
            .filter(|(item, _)| item.tag)
            .map(|(item, oid)| (&item.label, oid))
            .collect::<Vec<_>>();
        tags.sort_unstable();
        refs.extend(tags.into_iter().map(|(tag, oid)| RefChoice {
            reference: format!("refs/tags/{tag}"),
            name: tag.clone().into(),
            group: Group::Tags,
            current: false,
            tracking: None,
            oid: Some(oid.clone()),
        }));

        self.list.update(cx, |list, cx| {
            let highlight = list
                .delegate()
                .highlighted(list.selected_index())
                .map(str::to_owned);
            let delegate = list.delegate_mut();
            delegate.refs = refs;
            delegate.selected = selected.to_owned();
            delegate.rebuild();
            let ix = highlight
                .as_deref()
                .and_then(|item| delegate.position(item));
            list.set_selected_index(ix, window, cx);
            cx.notify();
        });
    }
}

impl GitPanel {
    pub(super) fn sync_repo_picker(&mut self, cx: &mut Context<Self>) {
        let main_label: SharedString =
            crate::repository::project_name(&self.repository.root, &self.repository.common_dir)
                .into();
        let main_branch = if self.active_subrepo.is_none() && !self.branch.is_empty() {
            branch_name(&self.branch).to_owned()
        } else {
            self.repository.branch.clone()
        };
        let main_changed = if self.active_subrepo.is_none() {
            self.history
                .as_ref()
                .map(|history| history.changes.len())
                .unwrap_or(0)
        } else {
            0
        };
        let mut repos = Vec::with_capacity(1 + self.subrepos.len());
        repos.push(RepoChoice {
            target: None,
            label: main_label,
            branch: main_branch,
            changed_count: main_changed,
            group: RepoGroup::Main,
            active: self.active_subrepo.is_none(),
        });
        for sub in self.subrepos.iter() {
            let active = self.active_subrepo.as_deref() == Some(sub.rel_path.as_path());
            let branch = if active && !self.branch.is_empty() {
                branch_name(&self.branch).to_owned()
            } else {
                sub.branch.clone()
            };
            let changed_count = if active {
                self.history
                    .as_ref()
                    .map(|history| history.changes.len())
                    .unwrap_or(sub.changed_count)
            } else {
                sub.changed_count
            };
            repos.push(RepoChoice {
                target: Some(sub.rel_path.clone()),
                label: sub.display_path().into(),
                branch,
                changed_count,
                group: match sub.kind {
                    SubRepoKind::Submodule => RepoGroup::Submodules,
                    SubRepoKind::Nested => RepoGroup::Nested,
                },
                active,
            });
        }
        self.ref_picker.repo_list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            delegate.repos = repos;
            delegate.rebuild();
            cx.notify();
        });
    }

    pub(super) fn set_repo_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ref_picker.repo_open = open;
        if open {
            self.ref_picker.open = false;
            self.sync_repo_picker(cx);
            let workspace = self.workspace.clone();
            window.defer(cx, move |window, cx| {
                _ = workspace.update(cx, |ws, cx| ws.refresh_subrepositories(window, cx));
            });
            self.ref_picker.repo_list.update(cx, |list, cx| {
                if list.delegate().query.is_empty() {
                    list.delegate_mut().rebuild();
                } else {
                    list.set_query("", window, cx);
                }
                let active = list.delegate().active_position();
                list.set_selected_index(active, window, cx);
                if let Some(ix) = active {
                    list.scroll_to_item(ix, ScrollStrategy::Center, window, cx);
                }
                list.focus(window, cx);
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(super) fn set_ref_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ref_picker.open = open;
        if open {
            self.ref_picker.repo_open = false;
            self.ref_picker.list.update(cx, |list, cx| {
                let delegate = list.delegate_mut();
                delegate.expanded = [
                    self.branch.starts_with("refs/remotes/"),
                    self.branch.starts_with("refs/tags/"),
                ];
                if delegate.query.is_empty() {
                    delegate.rebuild();
                } else {
                    list.set_query("", window, cx);
                }
                list.set_selected_index(None, window, cx);
                list.scroll_to_item(IndexPath::default(), ScrollStrategy::Top, window, cx);
                list.focus(window, cx);
                cx.notify();
            });
            self.refresh_open_ref_worktrees(window, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_open_ref_worktrees(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ref_picker.open {
            return;
        }
        let backend = self.backend.clone();
        let root = self.active_root();
        self.ref_picker.worktree_task = cx.spawn_in(window, async move |panel, cx| {
            let trees = cx
                .background_spawn(async move { backend.worktrees() })
                .await;
            if let Ok(trees) = trees {
                let worktrees = trees
                    .into_iter()
                    .filter_map(|tree| {
                        let reference = tree
                            .occupied_branch()
                            .map(str::to_owned)
                            .or_else(|| (tree.root == root).then(|| "HEAD".to_owned()));
                        reference.map(|reference| (reference, tree))
                    })
                    .collect();
                _ = panel.update(cx, |panel, cx| {
                    panel.ref_picker.list.update(cx, |list, cx| {
                        list.delegate_mut().worktrees = worktrees;
                        cx.notify();
                    });
                });
            }
        });
    }

    fn render_repo_picker_button(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        in_frame: bool,
    ) -> impl IntoElement + use<> {
        let is_subrepo = self.active_subrepo.is_some();
        let label: SharedString = self.active_repo_label().into();
        let changed = self
            .history
            .as_ref()
            .map(|history| history.changes.len())
            .unwrap_or(0);
        let button = quiet_button("git-repo-picker-trigger")
            .debug_selector(|| "git-repo-picker-trigger".into())
            .w_full()
            .when(in_frame, |btn| {
                btn.h(px(26.)).rounded_none().rounded_t(px(5.))
            })
            .when(!in_frame, |btn| {
                btn.input_h(ControlSize::default())
                    .border_1()
                    .border_color(if self.ref_picker.repo_open {
                        colors.accent
                    } else {
                        cx.theme().input
                    })
                    .bg(search_field_background(cx))
            })
            .when(is_subrepo, |btn| btn.bg(colors.accent.opacity(0.10)))
            .px(px(7.))
            .track_focus(&self.ref_picker.repo_trigger)
            .accessibility_label(format!("{}: {label}", t!("git.select_repository")))
            .child(
                h_flex()
                    .size_full()
                    .gap(px(6.))
                    .text_size(GIT_TEXT_SIZE)
                    .text_color(colors.ink)
                    .child(icon(
                        IconName::FolderGit2,
                        if is_subrepo {
                            colors.accent
                        } else {
                            colors.muted
                        },
                        13.,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(is_subrepo, |el| el.font_medium())
                            .child(label),
                    )
                    .when(changed > 0, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.))
                                .rounded(px(4.))
                                .bg(colors.soft)
                                .text_size(GIT_BADGE_SIZE)
                                .text_color(colors.muted)
                                .child(changed.to_string()),
                        )
                    })
                    .child(icon(IconName::ChevronDown, colors.muted, 12.)),
            );
        let width = (window.viewport_size().width - px(16.)).clamp(px(0.), px(365.));
        let height = (window.viewport_size().height - px(162.)).clamp(px(70.), px(270.));
        let list = self.ref_picker.repo_list.clone();
        div()
            .id("git-repo-picker-row")
            .w_full()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "down" && this.ref_picker.repo_trigger.is_focused(window)
                {
                    cx.stop_propagation();
                    this.set_repo_picker_open(true, window, cx);
                }
            }))
            .child(
                Popover::new("git-repo-picker")
                    .overlay_closable(false)
                    .dropdown_motion()
                    .scrollable(false)
                    .offset(px(4.))
                    .p_0()
                    .w(width)
                    .open(self.ref_picker.repo_open)
                    .trigger_style(div().w_full().style().clone())
                    .track_focus(&list.focus_handle(cx))
                    .on_open_change(cx.listener(|this, &open, window, cx| {
                        this.set_repo_picker_open(open, window, cx);
                    }))
                    .trigger(button)
                    .content(move |_, _, _| {
                        div()
                            .id("git-repo-picker-content")
                            .debug_selector(|| "git-repo-picker-popup".into())
                            .child(
                                List::new(&list)
                                    .popup_scrollbar()
                                    .paddings(Edges::all(px(4.)))
                                    .max_h(height)
                                    .search_placeholder(t!("git.search_repos")),
                            )
                    }),
            )
    }

    pub(super) fn render_repo_picker_only(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement + use<> {
        self.render_repo_picker_button(window, cx, colors, false)
    }

    pub(super) fn render_ref_picker(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement + use<> {
        let mode = cx.theme().mode;
        let has_subrepos = !self.subrepos.is_empty();
        let list = &self.ref_picker.list;
        let choice = list
            .read(cx)
            .delegate()
            .refs
            .iter()
            .find(|item| item.reference == self.branch);
        let group = choice.map_or(Group::Local, |item| item.group);
        let name = choice.map_or_else(|| t!("git.select_branch").into(), |item| item.name.clone());
        let a11y = choice.map_or_else(
            || t!("git.browse_branches").into(),
            |item| item.tooltip(None),
        );
        let button = quiet_button("git-ref-picker-trigger")
            .w_full()
            .input_h(ControlSize::default())
            .when(!has_subrepos, |btn| {
                btn.border_1()
                    .border_color(if self.ref_picker.open {
                        colors.accent
                    } else {
                        cx.theme().input
                    })
                    .bg(search_field_background(cx))
            })
            .when(has_subrepos, |btn| btn.rounded_none().rounded_b(px(5.)))
            .px(px(7.))
            .track_focus(&self.ref_picker.trigger)
            .accessibility_label(a11y)
            .disabled(self.history.is_none())
            .child(
                h_flex()
                    .size_full()
                    .gap(px(6.))
                    .text_size(cx.theme().control_font_size)
                    .text_color(colors.ink)
                    .child(icon(group.icon(), colors.accent, 13.))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(
                        choice
                            .and_then(|item| item.tracking.as_ref())
                            .and_then(|tracking| sync_status(tracking, colors, mode)),
                    )
                    .child(icon(IconName::ChevronDown, colors.muted, 12.)),
            );
        let width = (window.viewport_size().width - px(16.)).clamp(px(0.), px(365.));
        let height = (window.viewport_size().height - px(162.)).clamp(px(70.), px(270.));
        let enabled = self.history.is_some();
        let ref_picker = div()
            .id("git-branch-picker")
            .debug_selector(|| "git-branch-picker".into())
            .w_full()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if enabled
                    && event.keystroke.key == "down"
                    && this.ref_picker.trigger.is_focused(window)
                {
                    cx.stop_propagation();
                    this.set_ref_picker_open(true, window, cx);
                }
            }))
            .child(if enabled {
                let branch_hover = list.read(cx).delegate().branch_hover.clone();
                let list = list.clone();
                Popover::new("git-ref-picker")
                    .overlay_closable(false)
                    .dropdown_motion()
                    .scrollable(false)
                    .offset(px(4.))
                    .p_0()
                    .w(width)
                    .open(self.ref_picker.open)
                    .trigger_style(div().w_full().style().clone())
                    .track_focus(&list.focus_handle(cx))
                    .on_open_change(cx.listener(|this, &open, window, cx| {
                        this.set_ref_picker_open(open, window, cx);
                    }))
                    .trigger(button)
                    .content(move |_, _, cx| {
                        let menu = div()
                            .id("git-ref-picker-content")
                            .debug_selector(|| "git-ref-picker-popup".into())
                            .child(
                                List::new(&list)
                                    .popup_scrollbar()
                                    .paddings(Edges::all(px(4.)))
                                    .max_h(height)
                                    .search_placeholder(t!("git.search_branches")),
                            );
                        branch_hover.dismiss_menu_on_outside(menu, cx.weak_entity())
                    })
                    .into_any_element()
            } else {
                button.into_any_element()
            });
        if !has_subrepos {
            return ref_picker.into_any_element();
        }
        v_flex()
            .w_full()
            .rounded(px(6.))
            .border_1()
            .border_color(if self.ref_picker.open || self.ref_picker.repo_open {
                colors.accent
            } else {
                cx.theme().input
            })
            .bg(search_field_background(cx))
            .overflow_hidden()
            .child(self.render_repo_picker_button(window, cx, colors, true))
            .child(div().w_full().h(px(1.)).bg(colors.border))
            .child(ref_picker)
            .into_any_element()
    }
}
