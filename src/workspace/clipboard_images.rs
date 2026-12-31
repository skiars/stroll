use gpui_base::{Root, RootPlugin, input::Paste};

use super::*;
use crate::repository::files::valid_name;

pub(super) fn init(cx: &mut App) {
    Root::register_plugin(cx, |_, _| ImagePaste);
}

pub(super) fn is_image(entry: &ClipboardEntry) -> bool {
    matches!(entry, ClipboardEntry::Image(image) if !image.bytes.is_empty())
}

pub(super) fn show_paste_hint(window: &mut Window, cx: &mut App) {
    toast::transient_info(window, cx, t!("workspace.clipboard_image_paste_hint"));
}

struct ImagePaste;

impl Render for ImagePaste {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl RootPlugin for ImagePaste {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, _: &mut App) {
        surface
            .interactivity()
            .capture_action(|_: &Paste, window, cx| {
                let Some(item) = cx
                    .read_from_clipboard()
                    .filter(|item| item.entries().iter().any(is_image))
                else {
                    return;
                };
                if let Ok(workspace) = Root::read(window, cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                {
                    let ws = workspace.read(cx);
                    if ws.view == WorkspaceView::Editor && ws.tree.tree_focus.is_focused(window) {
                        workspace.update(cx, |this, cx| this.tree_key_paste(false, window, cx));
                    } else if ws.agent_composer_accepts_image_paste(window, cx) {
                        if let Some(image) = item.entries().iter().find_map(|entry| match entry {
                            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                                Some(image.clone())
                            }
                            _ => None,
                        }) {
                            workspace.update(cx, |this, cx| {
                                this.attach_clipboard_image_to_agent(image, window, cx);
                            });
                        }
                    } else if item.text().is_none() {
                        show_paste_hint(window, cx);
                    } else {
                        return;
                    }
                    cx.stop_propagation();
                } else if item.text().is_none() {
                    show_paste_hint(window, cx);
                    cx.stop_propagation();
                }
            });
    }
}

impl Workspace {
    pub(super) fn prompt_clipboard_image(
        &mut self,
        directory: PathBuf,
        image: Image,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let suggested = format!("clipboard.{}", image.format.extension());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(suggested));
        let workspace = cx.weak_entity();
        let form = cx.new(|cx: &mut Context<SaveImage>| {
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change if this.error.take().is_some() => cx.notify(),
                    _ => {}
                });
            SaveImage {
                workspace,
                repo,
                directory,
                image: Arc::new(image),
                input: input.clone(),
                saving: false,
                error: None,
                _subscription: subscription,
            }
        });

        window.open_dialog(cx, move |dialog, _, cx| {
            let save = form.clone();
            let save_button = form.clone();
            let cancel = form.clone();
            let cancel_button = form.clone();
            let saving = form.read(cx).saving;
            dialog
                .centered()
                .title(t!("workspace.clipboard_image_save"))
                .close_button(false)
                .overlay_closable(false)
                .child(form.clone())
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-clipboard-image")
                                .secondary()
                                .label(t!("common.cancel")),
                            saving,
                            move |window, cx| {
                                if !cancel_button.read(cx).saving {
                                    window.close_dialog(cx);
                                }
                            },
                        ))
                        .child(
                            dialog_action_button(
                                action_button("save-clipboard-image")
                                    .primary()
                                    .loading(saving)
                                    .label(t!("common.save")),
                                saving,
                                move |window, cx| {
                                    save_button.update(cx, |form, cx| form.save(window, cx));
                                },
                            )
                            .debug_selector(|| "clipboard-image-save".into()),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    save.update(cx, |form, cx| form.save(window, cx));
                    false
                })
                .on_cancel(move |_, _, cx| !cancel.read(cx).saving)
        });
        window.on_next_frame(move |window, cx| {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(0.."clipboard".len(), cx);
            });
        });
    }
}

struct SaveImage {
    workspace: WeakEntity<Workspace>,
    repo: Arc<Repository>,
    directory: PathBuf,
    image: Arc<Image>,
    input: Entity<InputState>,
    saving: bool,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl SaveImage {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let result = self.destination(cx).and_then(|destination| {
            let form = cx.weak_entity();
            self.workspace.update(cx, |this, cx| {
                anyhow::ensure!(
                    this.repository
                        .as_ref()
                        .is_some_and(|repo| Arc::ptr_eq(repo, &self.repo)),
                    t!("workspace.tree_entry_changed")
                );
                anyhow::ensure!(
                    this.tree_transfer_available(),
                    t!("workspace.tree_operation_busy")
                );
                this.tree_busy = true;
                cx.notify();
                let repo = self.repo.clone();
                let directory = self.directory.clone();
                let working = repo.clone();
                let target = destination.clone();
                let image = self.image.clone();
                let task = cx.background_spawn(async move {
                    let staged = tempfile::tempdir()?;
                    let source = staged.path().join("image");
                    fs::write(&source, &image.bytes)?;
                    working.import_entry(&source, &target, false, false)?;
                    Ok(())
                });
                cx.spawn_in(window, async move |this, cx| {
                    let result: Result<()> = task.await;
                    _ = this.update_in(cx, |this, window, cx| {
                        let current = this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo));
                        if current {
                            this.tree_busy = false;
                            cx.notify();
                        }
                        match result {
                            Ok(()) => {
                                if form.upgrade().is_some() {
                                    window.close_dialog(cx);
                                }
                                if current {
                                    this.tree.tree_operation_reveal =
                                        Some(repo_sync::TreeOperationReveal::with_options(
                                            &destination,
                                            false,
                                            false,
                                            true,
                                        ));
                                    this.refresh_tree_paths([directory], window, cx);
                                }
                                toast::info(
                                    window,
                                    cx,
                                    t!(
                                        "workspace.clipboard_image_saved",
                                        name = file_name(&destination)
                                    ),
                                );
                            }
                            Err(error) => {
                                let message =
                                    if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                                        error.kind() == std::io::ErrorKind::AlreadyExists
                                    }) {
                                        t!("workspace.tree_destination_exists").into()
                                    } else {
                                        format!("{error:#}").into()
                                    };
                                _ = form.update(cx, |form, cx| {
                                    form.saving = false;
                                    form.error = Some(message);
                                    form.input.read(cx).focus_handle(cx).focus(window, cx);
                                    cx.notify();
                                });
                            }
                        }
                    });
                })
                .detach();
                Ok(())
            })?
        });
        match result {
            Ok(()) => {
                self.saving = true;
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string().into()),
        }
        cx.notify();
    }

    fn destination(&self, cx: &App) -> Result<PathBuf> {
        let name = self.input.read(cx).value();
        anyhow::ensure!(valid_name(&name), t!("workspace.tree_invalid_name"));
        let path = self.directory.join(name.as_ref());
        let format = self.image.format;
        let extension = format.extension();
        let Some(suffix) = path.extension().and_then(|suffix| suffix.to_str()) else {
            return Ok(path.with_extension(extension));
        };
        anyhow::ensure!(
            suffix.eq_ignore_ascii_case(extension)
                || (format == ImageFormat::Jpeg && suffix.eq_ignore_ascii_case("jpeg"))
                || (format == ImageFormat::Tiff && suffix.eq_ignore_ascii_case("tiff")),
            t!("workspace.clipboard_image_extension", extension = extension)
        );
        Ok(path)
    }
}

impl Render for SaveImage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .child(paths::display(&self.repo.root.join(&self.directory))),
            )
            .child(
                Input::new(&self.input)
                    .aria_label(t!("workspace.clipboard_image_filename"))
                    .disabled(self.saving),
            )
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    div()
                        .id("clipboard-image-error")
                        .debug_selector(|| "clipboard-image-error".into())
                        .text_sm()
                        .text_color(Palette::for_mode(cx.theme().mode).danger)
                        .child(error),
                )
            })
    }
}
