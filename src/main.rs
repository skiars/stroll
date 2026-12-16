#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, process::ExitCode, sync::Arc};

use anyhow::Result;
#[cfg(test)]
use gpui::*;
use stroll::config::ConfigFile;
use stroll::instance::{CliCommand, PrimaryOrForwarded, connect_or_listen, parse_cli_args};
use stroll::locale::text;
use stroll::repository::Store;
#[cfg(test)]
use stroll::workspace::{
    CloseTab, FindInDocument, FindReferences, OpenLocator, OpenRepository, SaveFile,
    SwitchWorkspaceView, WorkspaceView,
};
use stroll::workspace::{Workspace, app_coordinator::AppCoordinator, app_menu};

#[cfg(test)]
fn primary<'a>(mac: &'a str, other: &'a str) -> &'a str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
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
    stroll::process::warm_shell_environment();

    let app = gpui_platform::application().with_assets(gpui_kit_assets::AllAssets);
    let (url_tx, url_rx) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.try_send(urls);
    });
    app.on_reopen(|cx| {
        AppCoordinator::handle_reopen(cx);
    });

    let ipc_rx = server.receiver().clone();
    app.run(move |cx| {
        gpui_component::init(cx);
        Workspace::bind_terminal_keys(cx);
        Workspace::bind_ui_scale_keys(cx);
        AppCoordinator::init(store, config, cx);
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
                    if let Err(error) =
                        AppCoordinator::handle_forwarded_launch_request(req, wait, cx)
                    {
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

        if let Err(error) = AppCoordinator::handle_launch_request(request, None, cx) {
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
    stroll::panic_log::install();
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
        cx.update(Workspace::bind_terminal_keys);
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
        cx.update(Workspace::bind_terminal_keys);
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
