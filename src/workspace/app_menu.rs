use std::path::PathBuf;

#[cfg(not(target_os = "macos"))]
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::GlobalState;
#[cfg(not(target_os = "macos"))]
use gpui_component::{
    Selectable as _, Sizable as _,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};
#[cfg(not(target_os = "macos"))]
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::paths;

use super::{
    CloseTab, FindInDocument, FindReferences, FormatDocument, OpenLocator, OpenRepository,
    SaveFile, SwitchWorkspaceView, ToggleSettings, ToggleTerminal, ToggleWrap, Workspace,
    WorkspaceView, app_coordinator::AppCoordinator, ui_scale::AdjustUiScale, untitled,
};
#[cfg(not(target_os = "macos"))]
use super::{Palette, icon_button, quiet_button, titlebar_actions, topbar_segments};

actions!(
    workspace,
    [
        NewFile,
        NewStandaloneFile,
        NewWindow,
        OpenLocalFile,
        OpenLocalFileStandalone,
        SaveFileAs,
        CloseWindow,
        QuitApp,
        SelectLanguage,
        OpenContainingRepository,
        ClearRecentItems,
        MinimizeWindow,
        ZoomWindow,
        CycleTheme,
        HideApp
    ]
);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub struct OpenRecentRepository(pub PathBuf);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub struct OpenRecentFile(pub PathBuf);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub struct FocusManagedWindow(pub u64);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &NewFile, cx| {
        let origin = cx.active_window();
        cx.defer(move |cx| {
            if let Some(handle) = origin {
                let _ = handle.update(cx, |root, window, cx| {
                    if let Ok(root) = root.downcast::<gpui_component::Root>()
                        && let Ok(workspace) = root.read(cx).view().clone().downcast::<Workspace>()
                    {
                        workspace.update(cx, |this, cx| this.new_file(&NewFile, window, cx));
                    }
                });
            } else if let Err(error) = AppCoordinator::open_new_file(false, cx) {
                eprintln!("Could not create new file: {error:#}");
            }
        });
    });
    cx.on_action(|_: &NewStandaloneFile, cx| {
        cx.defer(|cx| {
            if let Err(error) = AppCoordinator::open_new_file(true, cx) {
                eprintln!("Could not create standalone file: {error:#}");
            }
        });
    });
    cx.on_action(|_: &NewWindow, cx| {
        if let Err(error) = AppCoordinator::open_repository_window(None, None, true, false, cx) {
            eprintln!("Could not open new window: {error:#}");
        }
    });
    cx.on_action(|_: &OpenRepository, cx| {
        if let Ok(handle) = AppCoordinator::open_repository_window(None, None, true, false, cx) {
            _ = handle.update(cx, |root, window, cx| {
                if let Ok(root) = root.downcast::<gpui_component::Root>()
                    && let Ok(ws) = root.read(cx).view().clone().downcast::<Workspace>()
                {
                    ws.update(cx, |this, cx| {
                        this.choose_repository(&OpenRepository, window, cx)
                    });
                }
            });
        }
    });
    cx.on_action(|_: &OpenLocalFile, cx| {
        Workspace::prompt_and_open_local_files(None, false, cx);
    });
    cx.on_action(|_: &OpenLocalFileStandalone, cx| {
        Workspace::prompt_and_open_local_files(None, true, cx);
    });
    cx.on_action(|action: &OpenRecentRepository, cx| {
        let _ = AppCoordinator::open_repository_window(
            Some(crate::repository::Location {
                root: action.0.clone(),
                file: None,
            }),
            None,
            false,
            false,
            cx,
        );
    });
    cx.on_action(|action: &OpenRecentFile, cx| {
        let _ = AppCoordinator::open_local_files(
            vec![action.0.clone()],
            None,
            true,
            None,
            None,
            false,
            cx,
        );
    });
    cx.on_action(|action: &FocusManagedWindow, cx| {
        AppCoordinator::focus_window(action.0, cx);
    });
    cx.on_action(|_: &ClearRecentItems, cx| {
        if let Some(store) = AppCoordinator::store(cx) {
            let _ = store.clear_recent_repositories();
            let _ = store.clear_recent_standalone_files();
            AppCoordinator::broadcast_recents_changed(cx);
        }
    });
    cx.on_action(|_: &ToggleSettings, cx| {
        AppCoordinator::toggle_settings(None, cx);
    });
    cx.on_action(|_: &QuitApp, cx| {
        AppCoordinator::request_quit(cx);
    });
    #[cfg(target_os = "macos")]
    cx.on_action(|_: &HideApp, cx| {
        cx.hide();
    });
    flush_app_menus(cx);
}

struct ActiveMenuContext {
    has_window: bool,
    has_repository: bool,
    standalone: bool,
    in_editor: bool,
    has_active_file: bool,
    can_save: bool,
    can_save_as: bool,
    can_open_containing_repo: bool,
    active_view: Option<WorkspaceView>,
}

impl ActiveMenuContext {
    fn from_workspace(ws: &Workspace) -> Self {
        let in_editor = ws.view == WorkspaceView::Editor;
        let has_active_file = in_editor && ws.active_file().is_some();
        let active_real_standalone = ws
            .standalone
            .then(|| ws.standalone_active_path())
            .flatten()
            .is_some_and(|path| !untitled::is_untitled(path) && path.is_absolute());
        let can_save = if ws.view == WorkspaceView::Git {
            true
        } else {
            ws.active_file().is_some_and(|file| {
                !ws.saving.contains(&file.path)
                    && file.document.disk_issue.is_none()
                    && (untitled::is_untitled(&file.path)
                        || file.is_dirty()
                        || file.missing
                        || file.document.mixed_newlines)
            })
        };
        let can_save_as = ws
            .active_file()
            .is_some_and(|file| !ws.saving.contains(&file.path));
        Self {
            has_window: true,
            has_repository: ws.repository.is_some(),
            standalone: ws.standalone,
            in_editor,
            has_active_file,
            can_save,
            can_save_as,
            can_open_containing_repo: active_real_standalone,
            active_view: Some(ws.view),
        }
    }

    fn capture(cx: &App) -> Self {
        let Some((_, ws)) = AppCoordinator::active_workspace_and_window(cx) else {
            return Self {
                has_window: false,
                has_repository: false,
                standalone: false,
                in_editor: false,
                has_active_file: false,
                can_save: false,
                can_save_as: false,
                can_open_containing_repo: false,
                active_view: None,
            };
        };
        Self::from_workspace(ws.read(cx))
    }
}

pub fn build_app_menus(cx: &App) -> Vec<Menu> {
    build_app_menus_for_context(ActiveMenuContext::capture(cx), cx)
}

fn build_app_menus_for_context(ctx: ActiveMenuContext, cx: &App) -> Vec<Menu> {
    let mut menus = Vec::new();

    #[cfg(target_os = "macos")]
    menus.push(Menu::new("Stroll").items([
        MenuItem::action(t!("menu.settings").into_owned(), ToggleSettings),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(t!("menu.hide_app").into_owned(), HideApp),
        MenuItem::separator(),
        MenuItem::action(t!("menu.quit").into_owned(), QuitApp),
    ]));

    let recent_menu = build_recent_menu(cx);

    let mut file_items = vec![MenuItem::action(t!("menu.new_file").into_owned(), NewFile)];
    if ctx.has_window && !ctx.standalone {
        file_items.push(MenuItem::action(
            t!("menu.new_standalone_file").into_owned(),
            NewStandaloneFile,
        ));
    }
    file_items.extend([
        MenuItem::action(t!("menu.new_window").into_owned(), NewWindow),
        MenuItem::separator(),
        MenuItem::action(t!("menu.open_repository").into_owned(), OpenRepository),
        MenuItem::action(t!("menu.open_file").into_owned(), OpenLocalFile),
        MenuItem::submenu(recent_menu),
        MenuItem::separator(),
        MenuItem::action(t!("menu.save").into_owned(), SaveFile).disabled(!ctx.can_save),
        MenuItem::action(t!("menu.save_as").into_owned(), SaveFileAs).disabled(!ctx.can_save_as),
    ]);
    if ctx.standalone {
        file_items.push(
            MenuItem::action(
                t!("menu.open_containing_repository").into_owned(),
                OpenContainingRepository,
            )
            .disabled(!ctx.can_open_containing_repo),
        );
    }
    file_items.extend([
        MenuItem::separator(),
        MenuItem::action(t!("menu.close_tab").into_owned(), CloseTab)
            .disabled(!(ctx.in_editor && ctx.has_window && !ctx.active_view.is_none())),
        MenuItem::action(t!("menu.close_window").into_owned(), CloseWindow)
            .disabled(!ctx.has_window),
    ]);
    #[cfg(not(target_os = "macos"))]
    {
        file_items.extend([
            MenuItem::separator(),
            MenuItem::action(t!("menu.settings").into_owned(), ToggleSettings),
            MenuItem::action(t!("menu.quit").into_owned(), QuitApp),
        ]);
    }
    menus.push(Menu::new(t!("menu.file").into_owned()).items(file_items));

    menus.push(
        Menu::new(t!("menu.edit").into_owned()).items([
            MenuItem::os_action(
                t!("menu.undo").into_owned(),
                gpui_component::input::Undo,
                OsAction::Undo,
            ),
            MenuItem::os_action(
                t!("menu.redo").into_owned(),
                gpui_component::input::Redo,
                OsAction::Redo,
            ),
            MenuItem::separator(),
            MenuItem::os_action(
                t!("menu.cut").into_owned(),
                gpui_component::input::Cut,
                OsAction::Cut,
            ),
            MenuItem::os_action(
                t!("menu.copy").into_owned(),
                gpui_component::input::Copy,
                OsAction::Copy,
            ),
            MenuItem::os_action(
                t!("menu.paste").into_owned(),
                gpui_component::input::Paste,
                OsAction::Paste,
            ),
            MenuItem::os_action(
                t!("menu.select_all").into_owned(),
                gpui_component::input::SelectAll,
                OsAction::SelectAll,
            ),
            MenuItem::separator(),
            MenuItem::action(t!("menu.find").into_owned(), FindInDocument)
                .disabled(!ctx.has_window),
            MenuItem::action(t!("menu.format_document").into_owned(), FormatDocument)
                .disabled(!ctx.has_active_file),
            MenuItem::action(t!("menu.toggle_wrap").into_owned(), ToggleWrap)
                .disabled(!ctx.has_window),
        ]),
    );

    let mut view_items = Vec::new();
    if ctx.has_repository {
        view_items.extend([
            MenuItem::action(
                t!("menu.view_docs").into_owned(),
                SwitchWorkspaceView(WorkspaceView::Docs),
            )
            .checked(ctx.active_view == Some(WorkspaceView::Docs)),
            MenuItem::action(
                t!("menu.view_workspace").into_owned(),
                SwitchWorkspaceView(WorkspaceView::Editor),
            )
            .checked(ctx.active_view == Some(WorkspaceView::Editor)),
            MenuItem::action(
                t!("menu.view_git").into_owned(),
                SwitchWorkspaceView(WorkspaceView::Git),
            )
            .checked(ctx.active_view == Some(WorkspaceView::Git)),
            MenuItem::separator(),
            MenuItem::action(t!("menu.toggle_terminal").into_owned(), ToggleTerminal),
        ]);
    }
    view_items.extend([
        MenuItem::action(t!("menu.select_language").into_owned(), SelectLanguage)
            .disabled(!ctx.has_active_file),
        MenuItem::separator(),
        MenuItem::action(t!("menu.zoom_in").into_owned(), AdjustUiScale::Increase)
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.zoom_out").into_owned(), AdjustUiScale::Decrease)
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.reset_zoom").into_owned(), AdjustUiScale::Reset)
            .disabled(!ctx.has_window),
        MenuItem::separator(),
        MenuItem::action(t!("menu.toggle_theme").into_owned(), CycleTheme)
            .disabled(!ctx.has_window),
    ]);
    menus.push(Menu::new(t!("menu.view").into_owned()).items(view_items));

    menus.push(
        Menu::new(t!("menu.go").into_owned()).items([
            MenuItem::action(t!("menu.go_to_file").into_owned(), OpenLocator)
                .disabled(!ctx.has_repository),
            MenuItem::separator(),
            MenuItem::action(
                t!("menu.back").into_owned(),
                super::source_history::SourceBack,
            )
            .disabled(!ctx.has_window),
            MenuItem::action(
                t!("menu.forward").into_owned(),
                super::source_history::SourceForward,
            )
            .disabled(!ctx.has_window),
            MenuItem::separator(),
            MenuItem::action(
                t!("menu.go_to_definition").into_owned(),
                gpui_component::input::GoToDefinition,
            )
            .disabled(!ctx.has_active_file),
            MenuItem::action(t!("menu.find_references").into_owned(), FindReferences)
                .disabled(!ctx.has_active_file),
        ]),
    );

    let mut window_items = vec![
        MenuItem::action(t!("menu.minimize").into_owned(), MinimizeWindow)
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.zoom").into_owned(), ZoomWindow).disabled(!ctx.has_window),
    ];
    let managed = AppCoordinator::managed_windows(cx);
    if !managed.is_empty() {
        window_items.push(MenuItem::separator());
        for (id, _, standalone, title, active) in managed {
            let label = if standalone && title.is_empty() {
                t!("menu.standalone_window").into_owned()
            } else {
                title
            };
            window_items.push(MenuItem::action(label, FocusManagedWindow(id)).checked(active));
        }
    }
    menus.push(Menu::new(t!("menu.window").into_owned()).items(window_items));

    menus
}

fn build_recent_menu(cx: &App) -> Menu {
    let mut items = Vec::new();
    let Some(store) = AppCoordinator::store(cx) else {
        items.push(
            MenuItem::action(t!("menu.no_recent").into_owned(), ClearRecentItems).disabled(true),
        );
        return Menu::new(t!("menu.open_recent").into_owned()).items(items);
    };

    let recent_repos = store.recent_repositories().unwrap_or_default();
    let recent_files = store.recent_standalone_files(8).unwrap_or_default();

    for repo in &recent_repos {
        let label = paths::display(&repo.root);
        items.push(MenuItem::action(
            label,
            OpenRecentRepository(repo.root.clone()),
        ));
    }

    if !recent_repos.is_empty() && !recent_files.is_empty() {
        items.push(MenuItem::separator());
    }

    for path in &recent_files {
        items.push(MenuItem::action(
            paths::display(path),
            OpenRecentFile(path.clone()),
        ));
    }

    if recent_repos.is_empty() && recent_files.is_empty() {
        items.push(
            MenuItem::action(t!("menu.no_recent").into_owned(), ClearRecentItems).disabled(true),
        );
    } else {
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            t!("menu.clear_recent").into_owned(),
            ClearRecentItems,
        ));
    }

    Menu::new(t!("menu.open_recent").into_owned()).items(items)
}

pub fn sync_app_menus(cx: &mut App) {
    cx.defer(|cx| flush_app_menus(cx));
}

fn flush_app_menus(cx: &mut App) {
    let menus = build_app_menus(cx);
    cx.set_menus(menus);
    if let Some(owned) = cx.get_menus()
        && cx.has_global::<GlobalState>()
    {
        GlobalState::global_mut(cx).set_app_menus(owned);
    }
}

#[cfg(not(target_os = "macos"))]
fn populate_popup_menu(
    mut menu: PopupMenu,
    items: &[OwnedMenuItem],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        match item {
            OwnedMenuItem::Separator => {
                menu = menu.separator();
            }
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .action(action.boxed_clone())
                        .disabled(*disabled)
                        .checked(*checked),
                );
            }
            OwnedMenuItem::Submenu(submenu) => {
                let sub_items = submenu.items.clone();
                menu = menu.submenu(submenu.name.clone(), window, cx, move |sub, window, cx| {
                    populate_popup_menu(sub, &sub_items, window, cx)
                });
            }
            OwnedMenuItem::SystemMenu(_) => {}
        }
    }
    menu
}

#[cfg(not(target_os = "macos"))]
pub(super) struct InlineAppMenu {
    pub(super) open: bool,
    menus: Vec<OwnedMenu>,
    active_index: Option<usize>,
    action_context: Option<FocusHandle>,
    popup_menu: Option<Entity<PopupMenu>>,
    _popup_dismiss: Option<Subscription>,
    focus: FocusHandle,
    hovered_item: Option<usize>,
    hovered_trigger: bool,
    suppress_next_trigger_click: bool,
}

#[cfg(not(target_os = "macos"))]
impl InlineAppMenu {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            menus: Vec::new(),
            active_index: None,
            action_context: None,
            popup_menu: None,
            _popup_dismiss: None,
            focus: cx.focus_handle(),
            hovered_item: None,
            hovered_trigger: false,
            suppress_next_trigger_click: false,
        }
    }
}

impl Workspace {
    #[cfg(not(target_os = "macos"))]
    pub(super) fn inline_menu_bar_open(&self) -> bool {
        self.app_menu.open
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn close_inline_menu_bar(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app_menu.open
            && self.app_menu.active_index.is_none()
            && self.app_menu.popup_menu.is_none()
        {
            return;
        }
        self.app_menu.open = false;
        self.app_menu.active_index = None;
        self.app_menu._popup_dismiss = None;
        self.app_menu.popup_menu = None;
        self.app_menu.menus.clear();
        self.app_menu.hovered_item = None;
        let focus = self.app_menu.action_context.take();
        if restore_focus && let Some(focus) = focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    #[cfg(not(target_os = "macos"))]
    fn toggle_inline_menu_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.app_menu.suppress_next_trigger_click) {
            return;
        }
        if self.app_menu.open {
            self.close_inline_menu_bar(true, window, cx);
            return;
        }
        self.repository_ui.menu_open = false;
        self.open_files_list = false;
        self.app_menu.action_context = window.focused(cx).or_else(|| Some(self.focus.clone()));
        let ctx = ActiveMenuContext::from_workspace(self);
        self.app_menu.menus = build_app_menus_for_context(ctx, cx)
            .into_iter()
            .map(Menu::owned)
            .collect();
        self.app_menu.open = true;
        self.app_menu.active_index = None;
        self.app_menu._popup_dismiss = None;
        self.app_menu.popup_menu = None;
        self.app_menu.focus.focus(window, cx);
        cx.notify();
    }

    #[cfg(not(target_os = "macos"))]
    fn open_inline_menu_dropdown(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.app_menu._popup_dismiss = None;
        self.app_menu.popup_menu = None;
        let Some(ix) = index.filter(|&ix| ix < self.app_menu.menus.len()) else {
            self.app_menu.active_index = None;
            self.app_menu.focus.focus(window, cx);
            cx.notify();
            return;
        };

        let items = self.app_menu.menus[ix].items.clone();
        let action_context = self
            .app_menu
            .action_context
            .clone()
            .unwrap_or_else(|| self.focus.clone());
        let popup_menu = PopupMenu::build(window, cx, move |menu, window, cx| {
            let menu = menu.action_context(action_context.clone());
            populate_popup_menu(menu, &items, window, cx)
        });
        let subscription = cx.subscribe_in(
            &popup_menu,
            window,
            |this, _, _: &DismissEvent, window, cx| {
                if this.app_menu.hovered_item.is_some() {
                    this.app_menu.active_index = None;
                    this.app_menu._popup_dismiss = None;
                    this.app_menu.popup_menu = None;
                    cx.notify();
                } else if this.app_menu.hovered_trigger {
                    this.app_menu.suppress_next_trigger_click = true;
                    this.close_inline_menu_bar(true, window, cx);
                } else {
                    this.close_inline_menu_bar(true, window, cx);
                }
            },
        );
        let focus_handle = popup_menu.read(cx).focus_handle(cx);
        if !focus_handle.contains_focused(window, cx) {
            focus_handle.focus(window, cx);
        }
        self.app_menu.active_index = Some(ix);
        self.app_menu._popup_dismiss = Some(subscription);
        self.app_menu.popup_menu = Some(popup_menu);
        cx.notify();
    }

    #[cfg(all(test, not(target_os = "macos")))]
    pub(super) fn inline_menu_active_index(&self) -> Option<usize> {
        self.app_menu.active_index
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn app_menu_dropdown_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let workspace = cx.entity().downgrade();
        titlebar_actions()
            .when(cfg!(target_os = "windows"), |actions| actions.occlude())
            .child(
                icon_button("app-menu-trigger", IconName::Menu, t!("menu.app_menu"))
                    .debug_selector(|| "app-menu-trigger".into())
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, window, cx| {
                        let ws = workspace.upgrade();
                        let ctx = ws
                            .as_ref()
                            .map(|ws| ActiveMenuContext::from_workspace(ws.read(cx)))
                            .unwrap_or_else(|| ActiveMenuContext::capture(cx));
                        let fallback_focus = ws.as_ref().map(|ws| ws.read(cx).focus.clone());
                        if let Some(focus) = window.focused(cx).or(fallback_focus) {
                            menu = menu.action_context(focus);
                        }
                        for top_menu in build_app_menus_for_context(ctx, cx) {
                            let owned = Menu::owned(top_menu);
                            let items = owned.items;
                            menu = menu.submenu(owned.name, window, cx, move |sub, window, cx| {
                                populate_popup_menu(sub, &items, window, cx)
                            });
                        }
                        menu
                    }),
            )
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn app_menu_trigger(&self, cx: &Context<Self>) -> impl IntoElement {
        let open = self.app_menu.open;
        titlebar_actions()
            .id("app-menu-trigger-container")
            .when(cfg!(target_os = "windows"), |actions| actions.occlude())
            .on_hover(cx.listener(|this, &hovered, _, _| {
                this.app_menu.hovered_trigger = hovered;
            }))
            .child(
                icon_button("app-menu-trigger", IconName::Menu, t!("menu.app_menu"))
                    .debug_selector(|| "app-menu-trigger".into())
                    .selected(open)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_inline_menu_bar(window, cx);
                    })),
            )
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn inline_app_menu_bar(
        &self,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let active_index = self.app_menu.active_index;
        let popup_menu = self.app_menu.popup_menu.clone();
        let count = self.app_menu.menus.len();

        topbar_segments(colors)
            .id("inline-app-menu-bar")
            .debug_selector(|| "inline-app-menu-bar".into())
            .flex_shrink_0()
            .when(cfg!(target_os = "windows"), |bar| bar.occlude())
            .track_focus(&self.app_menu.focus)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if this.app_menu.open
                    && this.app_menu.active_index.is_none()
                    && !this.app_menu.hovered_trigger
                {
                    this.close_inline_menu_bar(true, window, cx);
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if !this.app_menu.open {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.close_inline_menu_bar(true, window, cx);
                    }
                    "left" if count > 0 => {
                        cx.stop_propagation();
                        let next = match this.app_menu.active_index {
                            Some(ix) if ix > 0 => ix - 1,
                            _ => count - 1,
                        };
                        this.open_inline_menu_dropdown(Some(next), window, cx);
                    }
                    "right" if count > 0 => {
                        cx.stop_propagation();
                        let next = match this.app_menu.active_index {
                            Some(ix) => (ix + 1) % count,
                            None => 0,
                        };
                        this.open_inline_menu_dropdown(Some(next), window, cx);
                    }
                    _ => {}
                }
            }))
            .children(self.app_menu.menus.iter().enumerate().map(|(ix, menu)| {
                let is_open = active_index == Some(ix);
                let name = menu.name.clone();
                let item_id = SharedString::from(format!("app-menu-item:{ix}"));
                let popup_for_item = is_open.then(|| popup_menu.clone()).flatten();

                div()
                    .id(item_id.clone())
                    .relative()
                    .on_hover(cx.listener(move |this, &hovered, window, cx| {
                        if hovered {
                            this.app_menu.hovered_item = Some(ix);
                            if this.app_menu.open && this.app_menu.active_index != Some(ix) {
                                this.open_inline_menu_dropdown(Some(ix), window, cx);
                            }
                        } else if this.app_menu.hovered_item == Some(ix) {
                            this.app_menu.hovered_item = None;
                        }
                    }))
                    .child(
                        quiet_button(item_id)
                            .debug_selector(move || format!("app-menu-item:{ix}"))
                            .with_size(px(20.))
                            .h(px(24.))
                            .px_2()
                            .rounded(px(6.))
                            .label(name)
                            .selected(is_open)
                            .when(is_open, |button| {
                                button
                                    .bg(colors.nav_selected)
                                    .text_color(colors.accent)
                                    .shadow_xs()
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                let next = if this.app_menu.active_index == Some(ix) {
                                    None
                                } else {
                                    Some(ix)
                                };
                                this.open_inline_menu_dropdown(next, window, cx);
                            })),
                    )
                    .when_some(popup_for_item, |container, popup| {
                        container.child(deferred(
                            anchored()
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(div().occlude().pt_1().child(popup)),
                        ))
                    })
            }))
    }
}
