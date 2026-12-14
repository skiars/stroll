use gpui_component::{
    checkbox::Checkbox,
    input::{Input, Textarea},
    menu::{ContextMenuExt as _, DropdownMenu as _},
};

use super::*;
use crate::git::ManagedTag;

#[derive(Clone)]
pub(super) struct CreateTagForm {
    pub(super) oid: String,
    pub(super) short: String,
    pub(super) subject: String,
    pub(super) message: Entity<TextareaState>,
    pub(super) push_after: bool,
    pub(super) remote: Option<String>,
    pub(super) remotes: Vec<String>,
}

#[derive(Clone)]
pub(super) struct PushTagForm {
    pub(super) name: String,
    pub(super) oid: String,
    pub(super) remote: Option<String>,
    pub(super) remotes: Vec<String>,
}

#[derive(Clone)]
pub(super) struct DeleteRemoteTagForm {
    pub(super) name: String,
    pub(super) remote: Option<String>,
    pub(super) remotes: Vec<String>,
}

pub(super) fn default_remote_name(remotes: &[String]) -> Option<String> {
    remotes
        .iter()
        .find(|name| name.as_str() == "origin")
        .or_else(|| remotes.first())
        .cloned()
}

pub(super) fn is_valid_tag_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && is_valid_branch_name(name)
}

fn tag_start_point(tag: &ManagedTag) -> StartPoint {
    StartPoint::Tag {
        reference: format!("refs/tags/{}", tag.name),
        label: tag.name.clone(),
        oid: tag.oid.clone(),
    }
}

fn tag_badge(label: Cow<'static, str>, color: Hsla) -> Div {
    div()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(color.alpha(0.12))
        .text_size(GIT_BADGE_SIZE)
        .text_color(color)
        .child(label)
}

fn remote_picker_row(
    id: &'static str,
    selected: Option<&str>,
    remotes: &[String],
    disabled: bool,
    colors: Palette,
    on_select: impl Fn(String, &mut ManagementDialog, &mut Context<ManagementDialog>) + Clone + 'static,
    cx: &Context<ManagementDialog>,
) -> impl IntoElement {
    let label = selected
        .map(str::to_owned)
        .unwrap_or_else(|| t!("git.remote_required").into_owned());
    if remotes.len() <= 1 {
        return h_flex()
            .gap_2()
            .child(
                div()
                    .text_size(GIT_TEXT_SIZE)
                    .text_color(colors.muted)
                    .child(t!("git.remote")),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(colors.soft)
                    .text_size(GIT_TEXT_SIZE)
                    .child(label),
            )
            .into_any_element();
    }
    let dialog = cx.weak_entity();
    let choices = remotes.to_vec();
    let current = selected.map(str::to_owned);
    let trigger = action_button(id)
        .debug_selector(move || id.into())
        .small()
        .secondary()
        .label(label)
        .dropdown_caret(true)
        .disabled(disabled)
        .dropdown_menu(move |mut menu, _, _| {
            for choice in &choices {
                let dialog = dialog.clone();
                let on_select = on_select.clone();
                let name = choice.clone();
                let checked = current.as_deref() == Some(choice.as_str());
                menu = menu.item(
                    PopupMenuItem::new(choice.clone())
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            _ = dialog.update(cx, |this, cx| {
                                on_select(name.clone(), this, cx);
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        });
    h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .text_size(GIT_TEXT_SIZE)
                .text_color(colors.muted)
                .child(t!("git.remote")),
        )
        .child(trigger)
        .into_any_element()
}

fn build_tag_menu(
    panel: WeakEntity<GitPanel>,
    dialog: WeakEntity<ManagementDialog>,
    busy: bool,
    tag: &ManagedTag,
    remotes: &[String],
    mut menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let mode = cx.theme().mode;
    let colors = Palette::for_mode(mode);
    let create = create_action_color(mode);
    let start = tag_start_point(tag);

    let branch_panel = panel.clone();
    let branch_start = start.clone();
    let tree_panel = panel;
    let tree_start = start;
    menu = menu
        .item(
            PopupMenuItem::new(t!("git.branch_create_from"))
                .icon(menu_icon(IconName::Plus, Some(create), !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = branch_panel.update(cx, |panel, cx| {
                        window.close_all_dialogs(cx);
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
                .icon(menu_icon(IconName::FolderGit2, Some(create), !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = tree_panel.update(cx, |panel, cx| {
                        window.close_all_dialogs(cx);
                        panel.open_worktree_form(tree_start.clone(), window, cx);
                    });
                }),
        )
        .separator();

    let has_remotes = !remotes.is_empty();
    let push_dialog = dialog.clone();
    let push_tag = tag.clone();
    let push_remotes = remotes.to_vec();
    menu = menu.item(
        PopupMenuItem::new(t!("git.push_tag_menu"))
            .icon(menu_icon(
                IconName::Upload,
                Some(colors.accent),
                !busy && has_remotes,
            ))
            .disabled(busy || !has_remotes)
            .on_click(move |_, window, cx| {
                _ = push_dialog.update(cx, |this, cx| {
                    this.open_push_tag_dialog(
                        &push_tag.name,
                        &push_tag.oid,
                        push_remotes.clone(),
                        window,
                        cx,
                    );
                });
            }),
    );

    let del_dialog = dialog.clone();
    let del_tag = tag.clone();
    menu = menu.item(
        PopupMenuItem::new(t!("git.delete_tag_menu"))
            .icon(menu_icon(IconName::Trash, Some(colors.danger), !busy))
            .disabled(busy)
            .on_click(move |_, window, cx| {
                _ = del_dialog.update(cx, |this, cx| {
                    this.open_delete_tag_dialog(&del_tag.name, &del_tag.oid, window, cx);
                });
            }),
    );

    let del_remote_dialog = dialog;
    let del_remote_tag = tag.clone();
    let del_remote_remotes = remotes.to_vec();
    menu = menu.item(
        PopupMenuItem::new(t!("git.delete_remote_tag_menu"))
            .icon(menu_icon(
                IconName::Cloud,
                Some(colors.danger),
                !busy && has_remotes,
            ))
            .disabled(busy || !has_remotes)
            .on_click(move |_, window, cx| {
                _ = del_remote_dialog.update(cx, |this, cx| {
                    this.open_delete_remote_tag_dialog(
                        &del_remote_tag.name,
                        del_remote_remotes.clone(),
                        window,
                        cx,
                    );
                });
            }),
    );

    let copy_name = tag.name.clone();
    menu.separator().item(
        PopupMenuItem::new(t!("git.copy_tag_name"))
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_name.clone()));
            }),
    )
}

impl ManagementDialog {
    pub(super) fn tag_conflict(&self, name: &str) -> bool {
        !name.is_empty()
            && self
                .data
                .as_ref()
                .is_some_and(|data| data.tags().iter().any(|tag| tag.name == name))
    }

    pub(super) fn tag_rows(
        &self,
        list: Stateful<Div>,
        data: &Management,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let query = self.tag_filter.query(cx);
        let tags = data.tags();
        let mut rows = tags
            .iter()
            .enumerate()
            .filter(|(_, tag)| {
                tag.name.to_lowercase().contains(&query)
                    || tag.oid.to_lowercase().contains(&query)
                    || tag
                        .message
                        .as_deref()
                        .is_some_and(|msg| msg.to_lowercase().contains(&query))
            })
            .peekable();
        let no_matches = !query.is_empty() && rows.peek().is_none();
        list.children(rows.map(|(index, tag)| self.tag_row(index, tag, data, colors, cx)))
            .when(tags.is_empty(), |list| {
                list.child(message(t!("git.no_tags"), colors.muted))
            })
            .when(no_matches, |list| {
                list.child(
                    message(t!("git.no_matching_tags"), colors.muted)
                        .debug_selector(|| "git-management-no-matching-tags".into()),
                )
            })
    }

    pub(super) fn open_push_tag_dialog(
        &mut self,
        name: &str,
        oid: &str,
        remotes: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = default_remote_name(&remotes);
        self.open_form(
            Form::PushTag(PushTagForm {
                name: name.to_owned(),
                oid: oid.to_owned(),
                remote,
                remotes,
            }),
            Default::default(),
            window,
            cx,
        );
    }

    pub(super) fn open_delete_tag_dialog(
        &mut self,
        name: &str,
        oid: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_confirmation(
            t!("git.delete_tag_title"),
            t!(
                "git.delete_tag_detail",
                tag = name,
                commit = git::short(oid)
            )
            .into_owned(),
            ManageGit::DeleteTag {
                name: name.to_owned(),
                oid: oid.to_owned(),
            },
            window,
            cx,
        );
    }

    pub(super) fn open_delete_remote_tag_dialog(
        &mut self,
        name: &str,
        remotes: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = default_remote_name(&remotes);
        self.open_form(
            Form::DeleteRemoteTag(DeleteRemoteTagForm {
                name: name.to_owned(),
                remote,
                remotes,
            }),
            Default::default(),
            window,
            cx,
        );
    }

    fn tag_row(
        &self,
        index: usize,
        tag: &ManagedTag,
        data: &Management,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let remotes: Vec<String> = data.remotes.iter().map(|r| r.name.clone()).collect();
        let has_remotes = !remotes.is_empty();
        let subtitle = match tag.message.as_deref() {
            Some(msg) => format!("{}  ·  {}", git::short(&tag.oid), msg),
            None => git::short(&tag.oid).to_owned(),
        };
        let push_name = tag.name.clone();
        let push_oid = tag.oid.clone();
        let push_remotes = remotes.clone();

        let del_name = tag.name.clone();
        let del_oid = tag.oid.clone();

        let menu_tag = tag.clone();
        let menu_remotes = remotes.clone();
        let menu_panel = self.panel.clone();
        let dialog = cx.weak_entity();
        let ctx_tag = tag.clone();
        let ctx_remotes = remotes;
        let ctx_panel = self.panel.clone();
        let ctx_dialog = cx.weak_entity();
        let busy = self.pending || self.loading;

        row(index, &tag.name, subtitle, None, colors)
            .debug_selector(move || format!("git-management-tag:{index}"))
            .child(tag_badge(
                if tag.annotated {
                    t!("git.tag_annotated")
                } else {
                    t!("git.tag_lightweight")
                },
                if tag.annotated {
                    colors.accent
                } else {
                    colors.muted
                },
            ))
            .child(
                icon_button(
                    ("git-tag-push", index),
                    action_icon(
                        IconName::Upload,
                        colors.accent,
                        !self.pending && has_remotes,
                    ),
                    t!("git.push_tag"),
                )
                .debug_selector(move || format!("git-tag-push:{index}"))
                .disabled(self.pending || self.loading || !has_remotes)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_push_tag_dialog(
                        &push_name,
                        &push_oid,
                        push_remotes.clone(),
                        window,
                        cx,
                    );
                })),
            )
            .child(
                remove_button(
                    ("git-tag-delete", index),
                    t!("git.delete_tag"),
                    self.pending || self.loading,
                    colors,
                    cx,
                )
                .debug_selector(move || format!("git-tag-delete:{index}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_delete_tag_dialog(&del_name, &del_oid, window, cx);
                })),
            )
            .child(
                icon_button(("git-tag-menu", index), IconName::Ellipsis, t!("git.tags"))
                    .debug_selector(move || format!("git-tag-menu:{index}"))
                    .disabled(self.pending || self.loading)
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| {
                        build_tag_menu(
                            menu_panel.clone(),
                            dialog.clone(),
                            busy,
                            &menu_tag,
                            &menu_remotes,
                            popup,
                            cx,
                        )
                    }),
            )
            .context_menu(move |popup, _, cx| {
                build_tag_menu(
                    ctx_panel.clone(),
                    ctx_dialog.clone(),
                    busy,
                    &ctx_tag,
                    &ctx_remotes,
                    popup,
                    cx,
                )
            })
            .shared_layer()
    }

    pub(super) fn create_tag_fields(
        &self,
        tag: &CreateTagForm,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let name = self.fields[0].read(cx).value();
        let name = name.trim();
        let invalid = !name.is_empty() && !is_valid_tag_name(name);
        let conflict = self.tag_conflict(name);
        let target_label = if tag.subject.is_empty() {
            tag.short.clone()
        } else {
            format!("{} · {}", tag.short, tag.subject)
        };
        v_flex()
            .gap_2()
            .child(
                v_flex()
                    .gap_1()
                    .child(t!("git.tag_name"))
                    .child(
                        div().debug_selector(|| "git-tag-name".into()).child(
                            Input::new(&self.fields[0])
                                .aria_label(t!("git.tag_name"))
                                .disabled(self.pending || self.loading),
                        ),
                    )
                    .when(conflict, |field| {
                        field.child(message(t!("git.tag_exists"), colors.danger))
                    })
                    .when(invalid, |field| {
                        field.child(message(t!("git.invalid_tag_name"), colors.danger))
                    }),
            )
            .child(message(
                t!("git.branch_starting_from", branch = target_label),
                colors.muted,
            ))
            .child(
                v_flex().gap_1().child(t!("git.tag_message_label")).child(
                    div()
                        .w_full()
                        .debug_selector(|| "git-tag-message".into())
                        .child(
                            Textarea::new(&tag.message)
                                .w_full()
                                .h(px(84.))
                                .aria_label(t!("git.tag_message_label"))
                                .disabled(self.pending || self.loading),
                        ),
                ),
            )
            .when(!tag.remotes.is_empty(), |body| {
                body.child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            Checkbox::new("git-tag-push-after")
                                .debug_selector(|| "git-tag-push-after".into())
                                .small()
                                .label(t!("git.tag_push_after_create").into_owned())
                                .checked(tag.push_after)
                                .disabled(self.pending || self.loading)
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Some(Form::CreateTag(form)) = &mut this.form {
                                        form.push_after = *checked;
                                        this.error = None;
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(tag.push_after, |row| {
                            row.child(remote_picker_row(
                                "git-tag-create-remote",
                                tag.remote.as_deref(),
                                &tag.remotes,
                                self.pending || self.loading,
                                colors,
                                |choice, dialog, _| {
                                    if let Some(Form::CreateTag(form)) = &mut dialog.form {
                                        form.remote = Some(choice);
                                    }
                                },
                                cx,
                            ))
                        }),
                )
            })
    }

    pub(super) fn push_tag_fields(
        &self,
        form: &PushTagForm,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(message(
                t!(
                    "git.push_tag_detail",
                    tag = form.name,
                    commit = git::short(&form.oid)
                ),
                colors.ink,
            ))
            .child(remote_picker_row(
                "git-push-tag-remote",
                form.remote.as_deref(),
                &form.remotes,
                self.pending || self.loading,
                colors,
                |choice, dialog, _| {
                    if let Some(Form::PushTag(form)) = &mut dialog.form {
                        form.remote = Some(choice);
                    }
                },
                cx,
            ))
    }

    pub(super) fn delete_remote_tag_fields(
        &self,
        form: &DeleteRemoteTagForm,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(message(
                t!("git.delete_remote_tag_detail", tag = form.name),
                colors.ink,
            ))
            .child(remote_picker_row(
                "git-delete-remote-tag-remote",
                form.remote.as_deref(),
                &form.remotes,
                self.pending || self.loading,
                colors,
                |choice, dialog, _| {
                    if let Some(Form::DeleteRemoteTag(form)) = &mut dialog.form {
                        form.remote = Some(choice);
                    }
                },
                cx,
            ))
    }
}

impl GitPanel {
    fn remote_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(history) = &self.history {
            for branch in &history.branches {
                if branch.remote
                    && let Some(remote) = branch
                        .reference
                        .strip_prefix("refs/remotes/")
                        .and_then(|rest| rest.split('/').next())
                        .filter(|r| !r.is_empty())
                {
                    if !names.iter().any(|n| n == remote) {
                        names.push(remote.to_owned());
                    }
                }
            }
        }
        names
    }

    pub(in crate::workspace::git_panel) fn open_create_tag_form(
        &self,
        oid: String,
        short: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remotes = self.remote_names();
        let remote = default_remote_name(&remotes);
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("git.tag_message_placeholder"))
                .soft_wrap(true)
        });
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::CreateTag(CreateTagForm {
                    oid,
                    short,
                    subject,
                    message,
                    push_after: false,
                    remote,
                    remotes,
                }),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
    }

    pub(in crate::workspace::git_panel) fn open_push_tag_form(
        &self,
        name: String,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remotes = self.remote_names();
        let remote = default_remote_name(&remotes);
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::PushTag(PushTagForm {
                    name,
                    oid,
                    remote,
                    remotes,
                }),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
    }

    pub(in crate::workspace::git_panel) fn open_delete_tag_confirm(
        &self,
        name: String,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::Confirm(
                    t!("git.delete_tag_title").into(),
                    t!(
                        "git.delete_tag_detail",
                        tag = name,
                        commit = git::short(&oid)
                    )
                    .into(),
                    ManageGit::DeleteTag { name, oid },
                ),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
    }

    pub(in crate::workspace::git_panel) fn open_delete_remote_tag_form(
        &self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remotes = self.remote_names();
        let remote = default_remote_name(&remotes);
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::DeleteRemoteTag(DeleteRemoteTagForm {
                    name,
                    remote,
                    remotes,
                }),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
    }
}
