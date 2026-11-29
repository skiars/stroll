#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, process::ExitCode, sync::Arc};

use anyhow::Result;
use gpui::*;
use stroll::config::ConfigFile;
use stroll::instance::{CliCommand, PrimaryOrForwarded, connect_or_listen, parse_cli_args};
use stroll::locale::text;
use stroll::repository::Store;
#[cfg(target_os = "macos")]
use stroll::workspace::HideApp;
use stroll::workspace::{
    CloseRepositoryPicker, CloseSettings, CloseTab, CloseWindow, CompleteRepositoryPath,
    FindInDocument, FindReferences, FormatDocument, MinimizeWindow, NewFile, NewWindow,
    NextRepositoryPath, NextTab, OpenLocalFile, OpenLocalFileStandalone, OpenLocator,
    OpenRepository, PreviousRepositoryPath, PreviousTab, QuitApp, SaveFile, SaveFileAs,
    SelectLanguage, SwitchWorkspaceView, ToggleSettings, ToggleWrap, Workspace, WorkspaceView,
    ZoomWindow, app_coordinator::AppCoordinator, app_menu,
};

fn primary<'a>(mac: &'a str, other: &'a str) -> &'a str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

fn bind_workspace_keys(cx: &mut App) {
    let view_context = Some("!Locator && !RepoPicker && !SettingsPage");
    for (view, control, command) in [
        (WorkspaceView::Docs, "ctrl-1", "cmd-1"),
        (WorkspaceView::Editor, "ctrl-2", "cmd-2"),
        (WorkspaceView::Git, "ctrl-3", "cmd-3"),
    ] {
        let action = SwitchWorkspaceView(view);
        cx.bind_keys([KeyBinding::new(control, action, view_context)]);
        if cfg!(target_os = "macos") {
            cx.bind_keys([KeyBinding::new(
                command,
                action,
                Some("!Terminal && !Locator && !RepoPicker && !SettingsPage"),
            )]);
        }
    }
    cx.bind_keys([
        KeyBinding::new(
            primary("cmd-p", "ctrl-p"),
            OpenLocator,
            Some("!Terminal && !SettingsPage"),
        ),
        KeyBinding::new("escape", gpui_component::input::Escape, Some("Locator")),
        KeyBinding::new(
            "escape",
            gpui_component::input::Escape,
            Some("Locator > Input"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-,"
            } else {
                "ctrl-,"
            },
            ToggleSettings,
            Some("!Locator"),
        ),
        KeyBinding::new("escape", CloseSettings, Some("SettingsPage")),
        KeyBinding::new(
            "f12",
            gpui_component::input::GoToDefinition,
            Some("Input && mode == editor && !Locator"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "alt-escape",
            gpui_component::input::ShowCompletions,
            Some("WorkspaceEditor > (Input && mode == editor && !Locator)"),
        ),
        KeyBinding::new(
            "ctrl-space",
            gpui_component::input::ShowCompletions,
            Some("WorkspaceEditor > (Input && mode == editor && !Locator)"),
        ),
        KeyBinding::new(
            "shift-f12",
            FindReferences,
            Some("WorkspaceEditor > (Input && mode == editor && !Locator)"),
        ),
        KeyBinding::new(
            primary("cmd-o", "ctrl-o"),
            OpenRepository,
            Some("!Terminal && !Locator"),
        ),
        KeyBinding::new("escape", CloseRepositoryPicker, Some("RepoPicker")),
        KeyBinding::new("escape", CloseRepositoryPicker, Some("RepoPicker > Input")),
        KeyBinding::new("down", NextRepositoryPath, Some("RepoPicker > Input")),
        KeyBinding::new(
            "up",
            PreviousRepositoryPath,
            Some("RepoPathSuggestions > Input"),
        ),
        KeyBinding::new(
            "tab",
            CompleteRepositoryPath,
            Some("RepoPathSuggestions > Input"),
        ),
        KeyBinding::new(
            primary("cmd-f", "ctrl-f"),
            FindInDocument,
            Some("Reader && !Locator"),
        ),
        KeyBinding::new(
            primary("cmd-s", "ctrl-s"),
            SaveFile,
            Some("!Terminal && !Locator"),
        ),
        KeyBinding::new(
            "alt-shift-f",
            FormatDocument,
            Some("WorkspaceEditor > (Input && mode == editor && !Locator)"),
        ),
        KeyBinding::new("alt-z", ToggleWrap, Some("!Terminal && !Locator")),
        KeyBinding::new(
            primary("cmd-w", "ctrl-w"),
            CloseTab,
            Some("WorkspaceEditor && !Terminal && !Locator"),
        ),
        KeyBinding::new(
            "ctrl-tab",
            NextTab,
            Some("WorkspaceEditor && !Terminal && !Locator"),
        ),
        KeyBinding::new(
            "ctrl-shift-tab",
            PreviousTab,
            Some("WorkspaceEditor && !Terminal && !Locator"),
        ),
        KeyBinding::new(primary("cmd-n", "ctrl-n"), NewFile, None),
        KeyBinding::new(primary("cmd-shift-n", "ctrl-shift-n"), NewWindow, None),
        KeyBinding::new(
            primary("cmd-shift-o", "ctrl-shift-o"),
            OpenLocalFile,
            Some("!Terminal && !Locator"),
        ),
        KeyBinding::new(
            primary("cmd-alt-o", "ctrl-alt-o"),
            OpenLocalFileStandalone,
            Some("!Terminal && !Locator"),
        ),
        KeyBinding::new(
            primary("cmd-shift-s", "ctrl-shift-s"),
            SaveFileAs,
            Some("!Terminal && !Locator"),
        ),
        KeyBinding::new(primary("cmd-shift-w", "ctrl-shift-w"), CloseWindow, None),
        KeyBinding::new(primary("cmd-q", "ctrl-q"), QuitApp, None),
        KeyBinding::new(
            primary("cmd-alt-l", "ctrl-alt-l"),
            SelectLanguage,
            Some("WorkspaceEditor && !Terminal && !Locator"),
        ),
        KeyBinding::new(primary("cmd-m", "ctrl-m"), MinimizeWindow, None),
        KeyBinding::new("f11", ZoomWindow, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-h", HideApp, None),
    ]);
}

fn launch() -> Result<()> {
    let config = ConfigFile::load_for_desktop();
    let cwd = env::current_dir()?;
    let request = match parse_cli_args(env::args_os().skip(1), &cwd)? {
        CliCommand::Help => {
            println!("{}", text("cli.usage"));
            return Ok(());
        }
        CliCommand::Launch(request) => request,
    };

    let store = Arc::new(Store::from_environment()?);
    let mut server = match connect_or_listen(store.root(), &request)? {
        PrimaryOrForwarded::Forwarded => return Ok(()),
        PrimaryOrForwarded::Primary(server) => server,
    };

    let app = gpui_platform::application().with_assets(gpui_kit_assets::AllAssets);
    let (url_tx, url_rx) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.try_send(urls);
    });
    app.on_reopen(|cx| {
        AppCoordinator::handle_reopen(cx);
    });

    let ipc_rx = server.receiver().clone();
    let initial_request = request;
    app.run(move |cx| {
        gpui_component::init(cx);
        Workspace::bind_terminal_keys(cx);
        Workspace::bind_ui_scale_keys(cx);
        bind_workspace_keys(cx);
        AppCoordinator::init(store.clone(), config.clone(), cx);
        app_menu::init(cx);

        cx.on_window_closed(|cx, id| {
            AppCoordinator::unregister_window_by_id(id, cx);
            if AppCoordinator::should_quit_on_windows_closed(cx) {
                cx.quit();
            }
        })
        .detach();

        cx.spawn(async move |cx| {
            while let Ok(incoming) = ipc_rx.recv().await {
                let req = incoming.request.clone();
                let wait = incoming.respond(Ok(()));
                let _ = cx.update(|cx| {
                    if let Err(error) = AppCoordinator::handle_launch_request(req, wait, cx) {
                        eprintln!("{error:#}");
                    }
                });
            }
        })
        .detach();

        cx.spawn(async move |cx| {
            while let Ok(urls) = url_rx.recv().await {
                let _ = cx.update(|cx| AppCoordinator::handle_open_urls(urls, cx));
            }
        })
        .detach();

        let opened = if initial_request.paths.is_empty()
            && initial_request.ssh.is_none()
            && !initial_request.new_window
        {
            match AppCoordinator::restore_app_session(store, config, initial_request.view, cx) {
                Ok(handles) if !handles.is_empty() => Ok(()),
                Ok(_) => AppCoordinator::handle_launch_request(initial_request, None, cx),
                Err(error) => {
                    eprintln!("Could not restore session: {error:#}");
                    AppCoordinator::handle_launch_request(initial_request, None, cx)
                }
            }
        } else {
            AppCoordinator::handle_launch_request(initial_request, None, cx)
        };

        if let Err(error) = opened {
            eprintln!("{error:#}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
    server.shutdown();
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = launch() {
        eprintln!("{error:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    struct Probe {
        focus: FocusHandle,
        context: &'static str,
        seen: Vec<&'static str>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context(self.context)
                .child(
                    div()
                        .key_context("Input mode=editor")
                        .track_focus(&self.focus),
                )
                .on_action(cx.listener(|this, _: &SaveFile, _, _| this.seen.push("save")))
                .on_action(cx.listener(|this, _: &OpenRepository, _, _| this.seen.push("open")))
                .on_action(cx.listener(|this, _: &CloseTab, _, _| this.seen.push("close")))
                .on_action(cx.listener(|this, _: &OpenLocator, _, _| this.seen.push("locator")))
                .on_action(cx.listener(|this, _: &FindInDocument, _, _| this.seen.push("find")))
                .on_action(cx.listener(|this, action: &SwitchWorkspaceView, _, _| {
                    this.seen.push(match action.0 {
                        WorkspaceView::Docs => "docs",
                        WorkspaceView::Editor => "workspace",
                        WorkspaceView::Git => "git",
                    })
                }))
                .on_action(
                    cx.listener(|this, _: &gpui_component::input::ShowCompletions, _, _| {
                        this.seen.push("complete")
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &gpui_component::input::GoToDefinition, _, _| {
                        this.seen.push("definition")
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &FindReferences, _, _| this.seen.push("references")),
                )
        }
    }

    #[::core::prelude::v1::test]
    fn platform_shortcuts_dispatch_in_their_intended_contexts() {
        let mut cx = TestAppContext::single();
        cx.update(bind_workspace_keys);
        let (probe, visual) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Probe {
                focus,
                context: "WorkspaceEditor",
                seen: Vec::new(),
            }
        });
        visual.simulate_keystrokes(primary(
            "cmd-s cmd-o cmd-w cmd-p",
            "ctrl-s ctrl-o ctrl-w ctrl-p",
        ));
        visual.simulate_keystrokes("ctrl-space f12 shift-f12");
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("alt-escape");
        visual.update(|_, cx| {
            let expected = if cfg!(target_os = "macos") {
                vec![
                    "save",
                    "open",
                    "close",
                    "locator",
                    "complete",
                    "definition",
                    "references",
                    "complete",
                ]
            } else {
                vec![
                    "save",
                    "open",
                    "close",
                    "locator",
                    "complete",
                    "definition",
                    "references",
                ]
            };
            assert_eq!(probe.read(cx).seen, expected);
        });
        for (context, keys, expected) in [
            ("Reader", primary("cmd-f", "ctrl-f"), vec!["find"]),
            (
                "Terminal",
                primary("cmd-s cmd-o cmd-w cmd-p", "ctrl-s ctrl-o ctrl-w ctrl-p"),
                vec![],
            ),
            (
                "Locator",
                primary("cmd-s cmd-o cmd-w", "ctrl-s ctrl-o ctrl-w"),
                vec![],
            ),
        ] {
            visual.update(|window, cx| {
                probe.update(cx, |this, cx| {
                    this.context = context;
                    this.seen.clear();
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            visual.simulate_keystrokes(keys);
            visual.update(|_, cx| assert_eq!(probe.read(cx).seen, expected, "context {context}"));
        }
        #[cfg(target_os = "macos")]
        {
            visual.update(|window, cx| {
                probe.update(cx, |this, cx| {
                    this.context = "WorkspaceEditor";
                    this.seen.clear();
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            visual.simulate_keystrokes("ctrl-s ctrl-o ctrl-w ctrl-p");
            visual.update(|_, cx| assert!(probe.read(cx).seen.is_empty()));
        }
    }
    #[::core::prelude::v1::test]
    fn control_view_shortcuts_work_in_terminal_and_respect_overlays() {
        let mut cx = TestAppContext::single();
        cx.update(bind_workspace_keys);
        let (probe, visual) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Probe {
                focus,
                context: "WorkspaceEditor",
                seen: Vec::new(),
            }
        });
        let command_expected: &[&str] = if cfg!(target_os = "macos") {
            &["docs", "workspace", "git"]
        } else {
            &[]
        };
        for context in [
            "WorkspaceEditor",
            "Reader",
            "Terminal",
            "Locator",
            "RepoPicker",
            "SettingsPage",
        ] {
            visual.update(|window, cx| {
                probe.update(cx, |this, cx| {
                    this.context = context;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            let views = &["docs", "workspace", "git"][..];
            let in_workspace = matches!(context, "WorkspaceEditor" | "Reader");
            for (keys, expected) in [
                (
                    "ctrl-1 ctrl-2 ctrl-3",
                    if in_workspace || context == "Terminal" {
                        views
                    } else {
                        &[]
                    },
                ),
                (
                    "cmd-1 cmd-2 cmd-3",
                    if in_workspace { command_expected } else { &[] },
                ),
            ] {
                visual.simulate_keystrokes(keys);
                visual.update(|_, cx| {
                    probe.update(cx, |this, _| {
                        assert_eq!(
                            std::mem::take(&mut this.seen),
                            expected,
                            "{context}: {keys}",
                        );
                    });
                });
            }
        }
    }
}
