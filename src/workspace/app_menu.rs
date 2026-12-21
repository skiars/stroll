use std::{borrow::Cow, path::PathBuf};

#[cfg(not(target_os = "macos"))]
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::GlobalState;
#[cfg(not(target_os = "macos"))]
use gpui_component::{
    Icon, Selectable as _, Sizable as _,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::paths;

use super::{
    CloseTab, FindInDocument, FindReferences, FormatDocument, GoToLine, OpenLocator,
    OpenRepository, SaveFile, SwitchWorkspaceView, ToggleAgentPanel, ToggleInlayHints,
    ToggleLineNumbers, ToggleRenderWhitespace, ToggleSettings, ToggleTerminal, ToggleWrap,
    Workspace, WorkspaceView, app_coordinator::AppCoordinator, toast, ui_scale::AdjustUiScale,
    untitled,
};
#[cfg(not(target_os = "macos"))]
use super::{Palette, icon_button, quiet_button, titlebar_actions, topbar_segments};

#[cfg(not(target_os = "macos"))]
pub(super) const APP_MENU_TRIGGER_WIDTH: Pixels = px(28.);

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

pub(super) const RECENT_FILE_LIMIT: usize = 20;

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
        let path = action.0.clone();
        let origin = cx
            .active_window()
            .or_else(|| AppCoordinator::active_workspace_and_window(cx).map(|(handle, _)| handle));
        cx.defer(move |cx| {
            if let Err(error) = AppCoordinator::open_local_files(
                vec![path.clone()],
                None,
                true,
                None,
                None,
                false,
                cx,
            ) {
                let message = format!("{}: {error:#}", paths::display(&path));
                if let Some(handle) = origin
                    && handle
                        .update(cx, |_, window, cx| {
                            toast::error(window, cx, message.clone())
                        })
                        .is_ok()
                {
                    return;
                }
                eprintln!("{message}");
            }
        });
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
    can_open_terminal: bool,
    can_toggle_agent: bool,
    agent_panel_open: bool,
    standalone: bool,
    in_editor: bool,
    has_active_file: bool,
    has_go_to_line_target: bool,
    can_save: bool,
    can_save_as: bool,
    can_open_containing_repo: bool,
    active_view: Option<WorkspaceView>,
    inlay_hints: bool,
    line_numbers: bool,
    render_whitespace: bool,
}

impl ActiveMenuContext {
    fn from_workspace(ws: &Workspace) -> Self {
        let in_editor = ws.view == WorkspaceView::Editor;
        let has_active_file = in_editor && ws.active_file().is_some();
        let has_go_to_line_target =
            has_active_file || (in_editor && ws.active_large_file().is_some());
        let active_real_standalone = ws
            .standalone_state
            .standalone
            .then(|| ws.standalone_active_path())
            .flatten()
            .is_some_and(|path| !untitled::is_untitled(path) && path.is_absolute());
        let can_save = if ws.view == WorkspaceView::Git {
            true
        } else {
            ws.active_file().is_some_and(|file| {
                !ws.saving.contains(&file.path)
                    && !ws.formatting_for_save.contains(&file.path)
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
        let editor_cfg = &ws.config.current().editor;
        Self {
            has_window: true,
            has_repository: ws.repository.is_some(),
            can_open_terminal: ws.can_open_terminal(),
            can_toggle_agent: !ws.standalone_state.standalone && ws.repository.is_some(),
            agent_panel_open: ws.agent_panel_open(),
            standalone: ws.standalone_state.standalone,
            in_editor,
            has_active_file,
            has_go_to_line_target,
            can_save,
            can_save_as,
            can_open_containing_repo: active_real_standalone,
            active_view: Some(ws.view),
            inlay_hints: editor_cfg.inlay_hints,
            line_numbers: editor_cfg.line_numbers,
            render_whitespace: editor_cfg.render_whitespace
                != crate::config::RenderWhitespace::None,
        }
    }

    fn capture(cx: &App) -> Self {
        let Some((_, ws)) = AppCoordinator::active_workspace_and_window(cx) else {
            return Self {
                has_window: false,
                has_repository: false,
                can_open_terminal: false,
                can_toggle_agent: false,
                agent_panel_open: false,
                standalone: false,
                in_editor: false,
                has_active_file: false,
                has_go_to_line_target: false,
                can_save: false,
                can_save_as: false,
                can_open_containing_repo: false,
                active_view: None,
                inlay_hints: false,
                line_numbers: true,
                render_whitespace: false,
            };
        };
        Self::from_workspace(ws.read(cx))
    }
}

pub fn build_app_menus(cx: &App) -> Vec<Menu> {
    build_app_menus_for_context(ActiveMenuContext::capture(cx), cx)
}

#[cfg(test)]
pub(in crate::workspace) fn build_app_menus_for_workspace(ws: &Workspace, cx: &App) -> Vec<Menu> {
    build_app_menus_for_context(ActiveMenuContext::from_workspace(ws), cx)
}

pub(crate) const INLAY_HINTS_ICON_PATH: &str = "icons/inlay-hints.svg";
pub(crate) const INLAY_HINTS_ICON_SVG: &[u8] = include_bytes!("icons/inlay-hints.svg");

/// Application asset source extending `gpui_kit_assets::AllAssets` with custom menu icons.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == INLAY_HINTS_ICON_PATH {
            return Ok(Some(Cow::Borrowed(INLAY_HINTS_ICON_SVG)));
        }
        gpui_kit_assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit_assets::AllAssets.list(path)?;
        if (path.is_empty() || path == "icons" || path == "icons/")
            && !items
                .iter()
                .any(|item| item.as_ref() == INLAY_HINTS_ICON_PATH)
        {
            items.push(INLAY_HINTS_ICON_PATH.into());
        }
        Ok(items)
    }
}

fn menu_icon(icon: IconName, sf_symbol: &'static str) -> MenuIcon {
    MenuIcon::new(icon.path(), sf_symbol)
}

fn build_app_menus_for_context(ctx: ActiveMenuContext, cx: &App) -> Vec<Menu> {
    let mut menus = Vec::new();

    #[cfg(target_os = "macos")]
    menus.push(
        Menu::new("Stroll").items([
            MenuItem::action(t!("menu.settings").into_owned(), ToggleSettings)
                .icon(menu_icon(IconName::Settings, "gearshape")),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(t!("menu.hide_app").into_owned(), HideApp)
                .icon(menu_icon(IconName::EyeOff, "eye.slash")),
            MenuItem::separator(),
            MenuItem::action(t!("menu.quit").into_owned(), QuitApp)
                .icon(menu_icon(IconName::LogOut, "power")),
        ]),
    );

    let recent_menu = build_recent_menu(cx);

    let mut file_items = vec![
        MenuItem::action(t!("menu.new_file").into_owned(), NewFile)
            .icon(menu_icon(IconName::FilePlus, "doc.badge.plus")),
    ];
    if ctx.has_window && !ctx.standalone {
        file_items.push(
            MenuItem::action(
                t!("menu.new_standalone_file").into_owned(),
                NewStandaloneFile,
            )
            .icon(menu_icon(IconName::FileCode, "doc.text")),
        );
    }
    file_items.extend([
        MenuItem::action(t!("menu.new_window").into_owned(), NewWindow)
            .icon(menu_icon(IconName::AppWindow, "macwindow.badge.plus")),
        MenuItem::separator(),
        MenuItem::action(t!("menu.open_repository").into_owned(), OpenRepository)
            .icon(menu_icon(IconName::FolderGit2, "folder")),
        MenuItem::action(t!("menu.open_file").into_owned(), OpenLocalFile)
            .icon(menu_icon(IconName::FolderOpen, "doc")),
        MenuItem::submenu(recent_menu),
        MenuItem::separator(),
        MenuItem::action(t!("menu.save").into_owned(), SaveFile)
            .icon(menu_icon(IconName::Save, "square.and.arrow.down"))
            .disabled(!ctx.can_save),
        MenuItem::action(t!("menu.save_as").into_owned(), SaveFileAs)
            .icon(menu_icon(
                IconName::SaveAll,
                "square.and.arrow.down.on.square",
            ))
            .disabled(!ctx.can_save_as),
    ]);
    if ctx.standalone {
        file_items.push(
            MenuItem::action(
                t!("menu.open_containing_repository").into_owned(),
                OpenContainingRepository,
            )
            .icon(menu_icon(IconName::FolderGit2, "folder"))
            .disabled(!ctx.can_open_containing_repo),
        );
    }
    file_items.extend([
        MenuItem::separator(),
        MenuItem::action(t!("menu.close_tab").into_owned(), CloseTab)
            .icon(menu_icon(IconName::X, "xmark"))
            .disabled(!(ctx.in_editor && ctx.has_window && !ctx.active_view.is_none())),
        MenuItem::action(t!("menu.close_window").into_owned(), CloseWindow)
            .icon(menu_icon(IconName::X, "xmark.square"))
            .disabled(!ctx.has_window),
    ]);
    #[cfg(not(target_os = "macos"))]
    {
        file_items.extend([
            MenuItem::separator(),
            MenuItem::action(t!("menu.settings").into_owned(), ToggleSettings)
                .icon(menu_icon(IconName::Settings, "gearshape")),
            MenuItem::action(t!("menu.quit").into_owned(), QuitApp)
                .icon(menu_icon(IconName::LogOut, "power")),
        ]);
    }
    menus.push(Menu::new(t!("menu.file").into_owned()).items(file_items));

    menus.push(
        Menu::new(t!("menu.edit").into_owned()).items([
            MenuItem::os_action(
                t!("menu.undo").into_owned(),
                gpui_component::input::Undo,
                OsAction::Undo,
            )
            .icon(menu_icon(IconName::Undo2, "arrow.uturn.backward")),
            MenuItem::os_action(
                t!("menu.redo").into_owned(),
                gpui_component::input::Redo,
                OsAction::Redo,
            )
            .icon(menu_icon(IconName::Redo2, "arrow.uturn.forward")),
            MenuItem::separator(),
            MenuItem::os_action(
                t!("menu.cut").into_owned(),
                gpui_component::input::Cut,
                OsAction::Cut,
            )
            .icon(menu_icon(IconName::Scissors, "scissors")),
            MenuItem::os_action(
                t!("menu.copy").into_owned(),
                gpui_component::input::Copy,
                OsAction::Copy,
            )
            .icon(menu_icon(IconName::Copy, "doc.on.doc")),
            MenuItem::os_action(
                t!("menu.paste").into_owned(),
                gpui_component::input::Paste,
                OsAction::Paste,
            )
            .icon(menu_icon(IconName::ClipboardPaste, "doc.on.clipboard")),
            MenuItem::os_action(
                t!("menu.select_all").into_owned(),
                gpui_component::input::SelectAll,
                OsAction::SelectAll,
            )
            .icon(menu_icon(IconName::SquareDashed, "selection.pin.in.out")),
            MenuItem::separator(),
            MenuItem::action(t!("menu.find").into_owned(), FindInDocument)
                .icon(menu_icon(IconName::Search, "magnifyingglass"))
                .disabled(!ctx.has_window),
            MenuItem::action(t!("menu.format_document").into_owned(), FormatDocument)
                .icon(menu_icon(IconName::WandSparkles, "wand.and.stars"))
                .disabled(!ctx.has_active_file),
            MenuItem::action(t!("menu.toggle_wrap").into_owned(), ToggleWrap)
                .icon(menu_icon(IconName::TextWrap, "text.word.spacing"))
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
            .icon(menu_icon(IconName::BookOpen, "book"))
            .checked(ctx.active_view == Some(WorkspaceView::Docs)),
            MenuItem::action(
                t!("menu.view_workspace").into_owned(),
                SwitchWorkspaceView(WorkspaceView::Editor),
            )
            .icon(menu_icon(
                IconName::Code,
                "chevron.left.forwardslash.chevron.right",
            ))
            .checked(ctx.active_view == Some(WorkspaceView::Editor)),
            MenuItem::action(
                t!("menu.view_git").into_owned(),
                SwitchWorkspaceView(WorkspaceView::Git),
            )
            .icon(menu_icon(IconName::GitBranch, "arrow.triangle.branch"))
            .checked(ctx.active_view == Some(WorkspaceView::Git)),
            MenuItem::separator(),
        ]);
    }
    if ctx.can_open_terminal {
        view_items.push(
            MenuItem::action(t!("menu.toggle_terminal").into_owned(), ToggleTerminal)
                .icon(menu_icon(IconName::Terminal, "terminal")),
        );
    }
    if ctx.can_toggle_agent {
        view_items.push(
            MenuItem::action(
                t!("shortcut.command.workspace.toggle_agent").into_owned(),
                ToggleAgentPanel,
            )
            .icon(menu_icon(IconName::Bot, "sparkles"))
            .checked(ctx.agent_panel_open),
        );
    }
    view_items.extend([
        MenuItem::action(t!("menu.select_language").into_owned(), SelectLanguage)
            .icon(menu_icon(IconName::Languages, "globe"))
            .disabled(!ctx.has_active_file),
        MenuItem::separator(),
        MenuItem::action(t!("menu.inlay_hints").into_owned(), ToggleInlayHints)
            .icon(MenuIcon::new(INLAY_HINTS_ICON_PATH, "ellipsis.curlybraces"))
            .checked(ctx.inlay_hints)
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.line_numbers").into_owned(), ToggleLineNumbers)
            .icon(menu_icon(IconName::ListOrdered, "list.number"))
            .checked(ctx.line_numbers)
            .disabled(!ctx.has_window),
        MenuItem::action(
            t!("menu.render_whitespace").into_owned(),
            ToggleRenderWhitespace,
        )
        .icon(menu_icon(IconName::Pilcrow, "paragraphsign"))
        .checked(ctx.render_whitespace)
        .disabled(!ctx.has_window),
        MenuItem::separator(),
        MenuItem::action(t!("menu.zoom_in").into_owned(), AdjustUiScale::Increase)
            .icon(menu_icon(IconName::ZoomIn, "plus.magnifyingglass"))
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.zoom_out").into_owned(), AdjustUiScale::Decrease)
            .icon(menu_icon(IconName::ZoomOut, "minus.magnifyingglass"))
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.reset_zoom").into_owned(), AdjustUiScale::Reset)
            .icon(menu_icon(IconName::RotateCcw, "arrow.counterclockwise"))
            .disabled(!ctx.has_window),
        MenuItem::separator(),
        MenuItem::action(t!("menu.toggle_theme").into_owned(), CycleTheme)
            .icon(menu_icon(IconName::SunMoon, "circle.lefthalf.filled"))
            .disabled(!ctx.has_window),
    ]);
    menus.push(Menu::new(t!("menu.view").into_owned()).items(view_items));

    menus.push(
        Menu::new(t!("menu.go").into_owned()).items([
            MenuItem::action(t!("menu.go_to_file").into_owned(), OpenLocator)
                .icon(menu_icon(IconName::LocateFixed, "doc.text.magnifyingglass"))
                .disabled(!ctx.has_repository),
            MenuItem::action(t!("menu.go_to_line").into_owned(), GoToLine)
                .icon(menu_icon(IconName::Hash, "number"))
                .disabled(!ctx.has_go_to_line_target),
            MenuItem::separator(),
            MenuItem::action(
                t!("menu.back").into_owned(),
                super::source_history::SourceBack,
            )
            .icon(menu_icon(IconName::ArrowLeft, "chevron.left"))
            .disabled(!ctx.has_window),
            MenuItem::action(
                t!("menu.forward").into_owned(),
                super::source_history::SourceForward,
            )
            .icon(menu_icon(IconName::ArrowRight, "chevron.right"))
            .disabled(!ctx.has_window),
            MenuItem::separator(),
            MenuItem::action(
                t!("menu.go_to_definition").into_owned(),
                gpui_component::input::GoToDefinition,
            )
            .icon(menu_icon(IconName::ArrowRightToLine, "arrow.right.to.line"))
            .disabled(!ctx.has_active_file),
            MenuItem::action(t!("menu.find_references").into_owned(), FindReferences)
                .icon(menu_icon(IconName::Search, "magnifyingglass"))
                .disabled(!ctx.has_active_file),
        ]),
    );

    let mut window_items = vec![
        MenuItem::action(t!("menu.minimize").into_owned(), MinimizeWindow)
            .icon(menu_icon(IconName::Minimize2, "minus.square"))
            .disabled(!ctx.has_window),
        MenuItem::action(t!("menu.zoom").into_owned(), ZoomWindow)
            .icon(menu_icon(
                IconName::Maximize2,
                "arrow.up.left.and.arrow.down.right",
            ))
            .disabled(!ctx.has_window),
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
    let recent_icon = menu_icon(IconName::RotateCcwClock, "clock.arrow.circlepath");
    let mut items = Vec::new();
    let Some(store) = AppCoordinator::store(cx) else {
        items.push(
            MenuItem::action(t!("menu.no_recent").into_owned(), ClearRecentItems).disabled(true),
        );
        return Menu::new(t!("menu.open_recent").into_owned())
            .icon(recent_icon)
            .items(items);
    };

    let recent_repos = store.recent_repositories().unwrap_or_default();
    let recent_files = store
        .recent_standalone_files(RECENT_FILE_LIMIT)
        .unwrap_or_default();

    for path in &recent_files {
        items.push(
            MenuItem::action(paths::display(path), OpenRecentFile(path.clone()))
                .icon(menu_icon(IconName::FileText, "doc.text")),
        );
    }

    if !recent_files.is_empty() && !recent_repos.is_empty() {
        items.push(MenuItem::separator());
    }

    for repo in &recent_repos {
        let label = paths::display(&repo.root);
        items.push(
            MenuItem::action(label, OpenRecentRepository(repo.root.clone()))
                .icon(menu_icon(IconName::FolderGit2, "folder")),
        );
    }

    if recent_repos.is_empty() && recent_files.is_empty() {
        items.push(
            MenuItem::action(t!("menu.no_recent").into_owned(), ClearRecentItems).disabled(true),
        );
    } else {
        items.push(MenuItem::separator());
        items.push(
            MenuItem::action(t!("menu.clear_recent").into_owned(), ClearRecentItems)
                .icon(menu_icon(IconName::Trash, "trash")),
        );
    }

    Menu::new(t!("menu.open_recent").into_owned())
        .icon(recent_icon)
        .items(items)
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
    let has_icons = items
        .iter()
        .any(|item| item.icon().and_then(|icon| icon.asset.as_ref()).is_some());
    if has_icons {
        menu = menu.check_side(gpui_component::Side::Right);
    }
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
                icon,
                ..
            } => {
                let icon = icon
                    .as_ref()
                    .and_then(|icon| icon.asset.as_ref())
                    .map(|path| Icon::default().path(path.clone()));
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .when_some(icon, |item, icon| item.icon(icon))
                        .action(action.boxed_clone())
                        .disabled(*disabled)
                        .checked(*checked),
                );
            }
            OwnedMenuItem::Submenu(submenu) => {
                let icon = submenu
                    .icon
                    .as_ref()
                    .and_then(|icon| icon.asset.as_ref())
                    .map(|path| Icon::default().path(path.clone()));
                let sub_items = submenu.items.clone();
                menu = menu.submenu_with_icon(
                    icon,
                    submenu.name.clone(),
                    window,
                    cx,
                    move |sub, window, cx| populate_popup_menu(sub, &sub_items, window, cx),
                );
            }
            OwnedMenuItem::SystemMenu(_) => {}
        }
    }
    menu
}

#[cfg(not(target_os = "macos"))]
pub(super) struct InlineAppMenu {
    menus: Vec<OwnedMenu>,
    active_index: Option<usize>,
    action_context: Option<FocusHandle>,
    popup_menu: Option<Entity<PopupMenu>>,
    _popup_dismiss: Option<Subscription>,
    trigger_focus: FocusHandle,
}

#[cfg(not(target_os = "macos"))]
impl InlineAppMenu {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            menus: Vec::new(),
            active_index: None,
            action_context: None,
            popup_menu: None,
            _popup_dismiss: None,
            trigger_focus: cx.focus_handle(),
        }
    }
}

impl Workspace {
    #[cfg(not(target_os = "macos"))]
    pub(super) fn inline_menu_bar_open(&self) -> bool {
        self.app_menu.active_index.is_some()
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn close_inline_menu_bar(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.app_menu.active_index.take().is_none() {
            return;
        }
        self.app_menu._popup_dismiss = None;
        self.app_menu.popup_menu = None;
        self.app_menu.menus.clear();
        let focus = self.app_menu.action_context.take();
        if restore_focus && let Some(focus) = focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    #[cfg(not(target_os = "macos"))]
    fn open_inline_menu_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_menu_bar_open() {
            return;
        }
        self.repository_ui.menu_open = false;
        self.tab_bar.open_files_list = false;
        self.app_menu.action_context = window.focused(cx).or_else(|| Some(self.focus.clone()));
        let ctx = ActiveMenuContext::from_workspace(self);
        self.app_menu.menus = build_app_menus_for_context(ctx, cx)
            .into_iter()
            .map(Menu::owned)
            .collect();
        self.open_inline_menu_dropdown(0, window, cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn open_inline_menu_dropdown(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.app_menu.menus[index].items.clone();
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
                this.close_inline_menu_bar(false, window, cx);
            },
        );
        let focus_handle = popup_menu.read(cx).focus_handle(cx);
        if !focus_handle.contains_focused(window, cx) {
            focus_handle.focus(window, cx);
        }
        self.app_menu.active_index = Some(index);
        self.app_menu._popup_dismiss = Some(subscription);
        self.app_menu.popup_menu = Some(popup_menu);
        cx.notify();
    }

    #[cfg(all(test, not(target_os = "macos")))]
    pub(super) fn inline_menu_active_index(&self) -> Option<usize> {
        self.app_menu.active_index
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn titlebar_app_menu(&self, cx: &Context<Self>, colors: Palette) -> AnyElement {
        if self.inline_menu_bar_open() {
            self.inline_app_menu_bar(cx, colors).into_any_element()
        } else {
            self.app_menu_trigger(cx).into_any_element()
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn app_menu_trigger(&self, cx: &Context<Self>) -> impl IntoElement {
        titlebar_actions()
            .flex_shrink_0()
            .when(cfg!(target_os = "windows"), |actions| actions.occlude())
            .child(
                icon_button("app-menu-trigger", IconName::Menu, t!("menu.app_menu"))
                    .debug_selector(|| "app-menu-trigger".into())
                    .track_focus(&self.app_menu.trigger_focus)
                    .w(APP_MENU_TRIGGER_WIDTH)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_inline_menu_bar(window, cx);
                    })),
            )
    }

    #[cfg(not(target_os = "macos"))]
    fn inline_app_menu_bar(&self, cx: &Context<Self>, colors: Palette) -> impl IntoElement {
        let active_index = self.app_menu.active_index;
        let popup_menu = self.app_menu.popup_menu.clone();
        let count = self.app_menu.menus.len();

        topbar_segments(colors)
            .id("inline-app-menu-bar")
            .debug_selector(|| "inline-app-menu-bar".into())
            .flex_shrink_0()
            .track_focus(&self.app_menu.trigger_focus)
            .when(cfg!(target_os = "windows"), |bar| bar.occlude())
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let Some(index) = this.app_menu.active_index else {
                    return;
                };
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.close_inline_menu_bar(true, window, cx);
                    }
                    "left" => {
                        cx.stop_propagation();
                        this.open_inline_menu_dropdown((index + count - 1) % count, window, cx);
                    }
                    "right" => {
                        cx.stop_propagation();
                        this.open_inline_menu_dropdown((index + 1) % count, window, cx);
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
                        if hovered
                            && this
                                .app_menu
                                .active_index
                                .is_some_and(|active| active != ix)
                        {
                            this.open_inline_menu_dropdown(ix, window, cx);
                        }
                    }))
                    .child(
                        quiet_button(item_id)
                            .debug_selector(move || format!("app-menu-item:{ix}"))
                            .with_size(px(20.))
                            .h(px(24.))
                            .when(ix == 0, |button| button.min_w(APP_MENU_TRIGGER_WIDTH))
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
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_inline_menu_bar(true, window, cx);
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
