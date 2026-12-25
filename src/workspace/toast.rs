//! Window-local messages and their transient presentation.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Placement, Selectable as _, Sizable as _, StyledExt,
    WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    notification::{Notification, NotificationDelivery, NotificationType},
    popover::Popover,
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit_assets::{AllAssets, IconName};
use rust_i18n::t;

use super::{
    Palette, TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_ICON_SIZE, Workspace, action_button,
    compact_icon_button, icon, icon_button,
};

pub(super) const PLACEMENT: Anchor = Anchor::BottomRight;
const HISTORY_LIMIT: usize = 100;
const SHORT_RETENTION: Duration = Duration::from_secs(10);
const LONG_RETENTION: Duration = Duration::from_secs(60);
const REPEAT_INTERVAL: Duration = Duration::from_secs(5);
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct WindowMessages(HashMap<WindowId, WeakEntity<Messages>>);

impl Global for WindowMessages {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileOperation {
    Open,
    OpenDocument,
    Save,
}

#[derive(Clone, PartialEq, Eq)]
struct FileFailure {
    operation: FileOperation,
    root: Option<PathBuf>,
    path: PathBuf,
    cause: FailureCause,
}

#[derive(Clone, PartialEq, Eq)]
enum FailureCause {
    Io(ErrorKind, Option<i32>),
    Other(SharedString),
}

#[derive(Clone)]
pub(super) struct MessageAction {
    id: &'static str,
    label: SharedString,
    secondary: bool,
    run: Rc<dyn Fn(u64, &mut Window, &mut App)>,
}

impl MessageAction {
    pub(super) fn new(
        id: &'static str,
        label: impl Into<SharedString>,
        secondary: bool,
        run: impl Fn(u64, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            secondary,
            run: Rc::new(run),
        }
    }

    fn button(&self, message: u64, panel: bool) -> gpui_component::button::Button {
        let run = self.run.clone();
        let id = self.id;
        action_button((id, message))
            .debug_selector(move || {
                if panel {
                    format!("{id}-in-messages")
                } else {
                    id.to_owned()
                }
            })
            .small()
            .map(|button| {
                if self.secondary {
                    button.secondary()
                } else {
                    button.ghost()
                }
            })
            .label(self.label.clone())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                run(message, window, cx);
            })
    }
}

#[derive(Clone)]
pub(super) struct Message {
    kind: NotificationType,
    title: Option<SharedString>,
    text: SharedString,
    detail: Option<SharedString>,
    toast_preview: Option<SharedString>,
    file_failure: Option<FileFailure>,
    key: Option<SharedString>,
    actions: Vec<MessageAction>,
    occlude_background: bool,
    show_toast: bool,
    without_history: bool,
}

impl Message {
    pub(super) fn new(kind: NotificationType, text: impl Into<SharedString>) -> Self {
        Self {
            kind,
            title: None,
            text: text.into(),
            detail: None,
            toast_preview: None,
            file_failure: None,
            key: None,
            actions: Vec::new(),
            occlude_background: true,
            show_toast: true,
            without_history: false,
        }
    }

    pub(super) fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub(super) fn toast_preview(mut self, preview: impl Into<SharedString>) -> Self {
        self.toast_preview = Some(preview.into());
        self
    }

    #[cfg(test)]
    pub(in crate::workspace) fn text(&self) -> &str {
        self.text.as_ref()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn detail_text(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn toast_preview_text(&self) -> Option<&str> {
        self.toast_preview.as_deref()
    }

    pub(super) fn center_only(mut self) -> Self {
        self.show_toast = false;
        self
    }

    /// Requests a window toast without a Messages entry for informational feedback.
    pub(super) fn without_history(mut self) -> Self {
        self.without_history = true;
        self
    }

    fn skips_history(&self) -> bool {
        self.without_history
            && self.show_toast
            && matches!(
                self.kind,
                NotificationType::Info | NotificationType::Success
            )
    }

    pub(super) fn key(mut self, key: SharedString) -> Self {
        self.key = Some(key);
        self
    }

    pub(super) fn actions(mut self, actions: Vec<MessageAction>) -> Self {
        self.actions = actions;
        self
    }

    pub(super) fn occlude_background(mut self, occlude: bool) -> Self {
        self.occlude_background = occlude;
        self
    }

    fn stack_retention(&self) -> Duration {
        match self.kind {
            NotificationType::Info | NotificationType::Success if self.actions.is_empty() => {
                SHORT_RETENTION
            }
            _ => LONG_RETENTION,
        }
    }

    fn notification(&self, id: Option<u64>) -> Notification {
        let actions = self.actions.clone();
        let mut note = Notification::new();
        if let Some(id) = id {
            note = note.id1::<Message>(id);
            if !self.skips_history() {
                note = note.stack_retention(self.stack_retention());
            }
        } else if self.skips_history()
            && let Some(key) = &self.key
        {
            note = note.id1::<TransientMessage>(key.clone());
        }
        let (title, text) = self.toast_preview.as_ref().map_or_else(
            || (self.title.clone(), self.text.clone()),
            |preview| (Some(self.text.clone()), preview.clone()),
        );
        note.when_some(title, Notification::title)
            .with_type(self.kind)
            .message(text)
            .occlude_background(self.occlude_background)
            .when(!actions.is_empty(), |note| {
                note.content(move |_, _, _| {
                    action_row(&actions, id.unwrap_or_default(), false).into_any_element()
                })
            })
    }
}

fn action_row(actions: &[MessageAction], id: u64, panel: bool) -> Div {
    h_flex()
        .mt_2()
        .gap_2()
        .justify_end()
        .children(actions.iter().map(|action| action.button(id, panel)))
}

struct Entry {
    id: u64,
    message: Message,
    unread: bool,
    repeats: usize,
    last_seen: Instant,
}

struct DocumentLoading;
struct TransientMessage;

#[derive(Default)]
pub(super) struct Messages {
    entries: VecDeque<Entry>,
    next_id: u64,
    open: bool,
    do_not_disturb: bool,
    document_loading: bool,
    copied: Option<u64>,
    copy_feedback: Option<Task<()>>,
    #[cfg(test)]
    last_posted: Option<(NotificationType, SharedString)>,
}

impl Messages {
    pub(super) fn attach(
        do_not_disturb: bool,
        window: &Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let id = window.window_handle().window_id();
        let messages = cx.new(|cx| {
            let entity_id = cx.entity_id();
            cx.on_release(move |_, cx| {
                let messages = &mut cx.global_mut::<WindowMessages>().0;
                if messages
                    .get(&id)
                    .is_some_and(|entry| entry.entity_id() == entity_id)
                {
                    messages.remove(&id);
                }
            })
            .detach();
            Self {
                do_not_disturb,
                ..Self::default()
            }
        });
        cx.default_global::<WindowMessages>()
            .0
            .insert(id, messages.downgrade());
        cx.observe(&messages, |_, _, cx| cx.notify()).detach();
        messages
    }

    fn for_window(window: &Window, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<WindowMessages>()?
            .0
            .get(&window.window_handle().window_id())?
            .upgrade()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn latest(&self) -> Option<(NotificationType, &str)> {
        self.entries
            .back()
            .map(|entry| (entry.message.kind, entry.message.text.as_ref()))
    }

    #[cfg(test)]
    pub(in crate::workspace) fn latest_posted(&self) -> Option<(NotificationType, &str)> {
        self.last_posted
            .as_ref()
            .map(|(kind, text)| (*kind, text.as_ref()))
    }

    fn copy_message(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.iter().find(|entry| entry.id == id) else {
            return;
        };
        let message = &entry.message;
        let text = match message
            .detail
            .as_deref()
            .filter(|detail| !detail.is_empty())
        {
            Some(detail) => format!("{}\n\n{detail}", message.text),
            None => message.text.to_string(),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(id);
        let timer = cx.background_executor().timer(COPY_FEEDBACK_DURATION);
        self.copy_feedback = Some(cx.spawn(async move |this, cx| {
            timer.await;
            _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn record(&mut self, message: Message, now: Instant) -> Option<(u64, bool)> {
        if let Some(failure) = &message.file_failure
            && let Some(index) = self.entries.iter().rposition(|entry| {
                entry.message.file_failure.as_ref() == Some(failure)
                    && now.duration_since(entry.last_seen) < REPEAT_INTERVAL
            })
        {
            let mut entry = self.entries.remove(index).unwrap();
            entry.unread = !self.open;
            entry.repeats += 1;
            entry.last_seen = now;
            entry.message.detail = message.detail;
            self.entries.push_back(entry);
            return None;
        }
        if message.file_failure.is_none()
            && message.actions.is_empty()
            && message.key.is_none()
            && let Some(index) = self.entries.iter().rposition(|entry| {
                entry.message.file_failure.is_none()
                    && entry.message.actions.is_empty()
                    && entry.message.key.is_none()
                    && std::mem::discriminant(&entry.message.kind)
                        == std::mem::discriminant(&message.kind)
                    && entry.message.title == message.title
                    && entry.message.text == message.text
                    && entry.message.detail == message.detail
                    && now.duration_since(entry.last_seen) < REPEAT_INTERVAL
            })
        {
            let mut entry = self.entries.remove(index).unwrap();
            entry.unread = !self.open;
            entry.repeats += 1;
            entry.last_seen = now;
            self.entries.push_back(entry);
            return None;
        }

        let id = self.allocate_id();
        let show = self.should_show_toast(&message);
        if self.entries.len() == HISTORY_LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            id,
            message,
            unread: !self.open,
            repeats: 1,
            last_seen: now,
        });
        Some((id, show))
    }

    fn allocate_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn should_show_toast(&self, message: &Message) -> bool {
        message.show_toast && !self.open && !self.do_not_disturb
    }

    fn unread_dot_color(&self, colors: Palette, cx: &App) -> Option<Hsla> {
        let mut color = None;
        for entry in self.entries.iter().filter(|entry| entry.unread) {
            match entry.message.kind {
                NotificationType::Warning | NotificationType::Error => return Some(colors.danger),
                NotificationType::Info | NotificationType::Success => {
                    color = Some(cx.theme().success);
                }
            }
        }
        color
    }

    pub(super) fn set_do_not_disturb(
        entity: &Entity<Self>,
        enabled: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        entity.update(cx, |messages, cx| {
            messages.do_not_disturb = enabled;
            cx.notify();
        });
        if enabled {
            window.clear_notifications(cx);
        }
    }
}

pub(crate) fn info(window: &mut Window, cx: &mut App, text: impl Into<SharedString>) {
    post(Message::new(NotificationType::Info, text), window, cx);
}

pub(super) fn summary(text: &str, limit: usize) -> String {
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut chars = first
        .chars()
        .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
        .filter(|ch| !ch.is_control());
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.pop();
        result.truncate(result.trim_end().len());
        result.push('…');
    }
    result
}

pub(super) fn transient_info(window: &mut Window, cx: &mut App, text: impl Into<SharedString>) {
    post(
        Message::new(NotificationType::Info, text)
            .occlude_background(false)
            .without_history(),
        window,
        cx,
    );
}

pub(crate) fn copied(subject: impl AsRef<str>, window: &mut Window, cx: &mut App) {
    let preview = summary(subject.as_ref(), 48);
    let text = if preview.is_empty() {
        t!("messages.copied").into_owned()
    } else {
        format!("{} · {preview}", t!("messages.copied"))
    };
    post(
        Message::new(NotificationType::Info, text)
            .key("copied".into())
            .occlude_background(false)
            .without_history(),
        window,
        cx,
    );
}

pub(super) fn link_failed(target: impl AsRef<str>, window: &mut Window, cx: &mut App) {
    let raw = target.as_ref().trim();
    let preview = summary(raw, 48);
    let text = if preview.is_empty() {
        t!("workspace.link_failed").into_owned()
    } else {
        format!("{} · {preview}", t!("workspace.link_failed"))
    };
    let mut message = Message::new(NotificationType::Warning, text);
    if !raw.is_empty() && raw != preview {
        message = message.detail(raw.to_owned());
    }
    post(message, window, cx);
}

pub(super) fn path_and_line_copied(path: &str, window: &mut Window, cx: &mut App) {
    let mut message = Message::new(NotificationType::Success, path.to_owned())
        .key("path-and-line-copied".into())
        .occlude_background(false)
        .without_history();
    message.title = Some(t!("editor.path_and_line_copied").into_owned().into());
    post(message, window, cx);
}

pub(crate) fn copied_status(
    key: &'static str,
    text: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    post(
        Message::new(NotificationType::Success, text)
            .key(key.into())
            .occlude_background(false)
            .without_history(),
        window,
        cx,
    );
}

pub(super) fn warning(window: &mut Window, cx: &mut App, text: impl Into<SharedString>) {
    post(Message::new(NotificationType::Warning, text), window, cx);
}

pub(crate) fn error(window: &mut Window, cx: &mut App, text: impl Into<SharedString>) {
    post(Message::new(NotificationType::Error, text), window, cx);
}

pub(super) fn set_document_loading(loading: bool, window: &mut Window, cx: &mut App) {
    let Some(entity) = Messages::for_window(window, cx) else {
        return;
    };
    if entity.read(cx).document_loading == loading {
        return;
    }
    let show_toast = entity.update(cx, |messages, cx| {
        messages.document_loading = loading;
        cx.notify();
        !messages.open && !messages.do_not_disturb
    });
    if !loading {
        window.remove_notification::<DocumentLoading>(cx);
    } else if show_toast {
        window.push_notification(
            Notification::new()
                .id::<DocumentLoading>()
                .placement(PLACEMENT)
                .delivery(NotificationDelivery::InApp)
                .autohide(false)
                .content(|_, _, cx| {
                    document_loading_row(cx.theme().info)
                        .debug_selector(|| "document-loading-toast".into())
                        .into_any_element()
                }),
            cx,
        );
    }
}

fn document_loading_row(color: Hsla) -> Div {
    h_flex()
        .items_center()
        .gap_2()
        .text_sm()
        .child(Spinner::new().small().color(color))
        .child(t!("workspace.opening_doc"))
}

pub(super) fn file_failure(
    workspace: &Workspace,
    operation: FileOperation,
    path: &Path,
    error: anyhow::Error,
    window: &mut Window,
    cx: &mut App,
) {
    let name = workspace.display_file_name(path);
    let io_error = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>());
    let text = match (operation, io_error.map(io::Error::kind)) {
        (FileOperation::Save, Some(ErrorKind::PermissionDenied)) => {
            t!("messages.save_permission_denied", name = name)
        }
        (FileOperation::Save, _) => t!("messages.save_failed", name = name),
        (_, Some(ErrorKind::NotFound)) => t!("messages.file_missing", name = name),
        _ => t!("messages.open_failed", name = name),
    };
    let kind = match operation {
        FileOperation::OpenDocument => NotificationType::Warning,
        _ => NotificationType::Error,
    };
    let detail: SharedString = format!("{error:#}").into();
    let cause = io_error.map_or_else(
        || FailureCause::Other(detail.clone()),
        |error| FailureCause::Io(error.kind(), error.raw_os_error()),
    );
    let root = workspace.repository.as_ref().map(|repo| repo.root.clone());
    let display_path = match &root {
        Some(root) if !path.is_absolute() => crate::paths::display(&root.join(path)),
        _ => workspace.display_file_path(path),
    };
    let mut message = Message::new(kind, text).detail(format!("{display_path}\n{detail}"));
    message.file_failure = Some(FileFailure {
        operation,
        root,
        path: path.to_owned(),
        cause,
    });
    post(message, window, cx);
}

pub(super) fn post(message: Message, window: &mut Window, cx: &mut App) {
    let entity = Messages::for_window(window, cx);
    if message.skips_history() {
        #[cfg(test)]
        if let Some(entity) = entity.as_ref() {
            let kind = message.kind;
            let text = message.text.clone();
            entity.update(cx, |messages, _| {
                messages.last_posted = Some((kind, text));
            });
        }
        if entity
            .as_ref()
            .is_some_and(|entity| !entity.read(cx).should_show_toast(&message))
        {
            return;
        }
        let id = entity
            .filter(|_| !message.actions.is_empty())
            .map(|entity| entity.update(cx, |messages, _| messages.allocate_id()));
        window.push_notification(
            message
                .notification(id)
                .delivery(NotificationDelivery::InApp)
                .placement(PLACEMENT),
            cx,
        );
        return;
    }
    let Some(entity) = entity else {
        if message.show_toast {
            window.push_notification(message.notification(None).placement(PLACEMENT), cx);
        }
        return;
    };
    let now = cx.background_executor().now();
    let recorded = entity.update(cx, |messages, cx| {
        #[cfg(test)]
        {
            messages.last_posted = Some((message.kind, message.text.clone()));
        }
        let recorded = messages.record(message.clone(), now);
        cx.notify();
        recorded
    });
    if let Some((id, true)) = recorded {
        window.push_notification(message.notification(Some(id)).placement(PLACEMENT), cx);
    }
}

pub(super) fn remove(id: u64, window: &mut Window, cx: &mut App) {
    if let Some(entity) = Messages::for_window(window, cx) {
        entity.update(cx, |messages, cx| {
            messages.entries.retain(|entry| entry.id != id);
            cx.notify();
        });
    }
    window.remove_notification1::<Message>(id, cx);
}

pub(super) fn remove_key(key: &SharedString, window: &mut Window, cx: &mut App) {
    if let Some(entity) = Messages::for_window(window, cx)
        && let Some(id) = entity
            .read(cx)
            .entries
            .iter()
            .find(|entry| entry.message.key.as_ref() == Some(key))
            .map(|entry| entry.id)
    {
        remove(id, window, cx);
    }
}

impl Workspace {
    pub(super) fn messages_button(&self, cx: &Context<Self>, colors: Palette) -> impl IntoElement {
        let messages = self.messages.read(cx);
        let dot_color = messages.unread_dot_color(colors, cx);
        let unread = dot_color.is_some();
        let color = if unread {
            colors.accent
        } else {
            colors.topbar_action_icon
        };
        let label = match (messages.do_not_disturb, unread) {
            (true, true) => t!("messages.muted_unread"),
            (true, false) => t!("messages.muted"),
            (false, true) => t!("messages.unread"),
            (false, false) => t!("messages.title"),
        };
        let workspace = cx.weak_entity();
        let owner = workspace.clone();
        Popover::new("workspace-messages")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .dropdown_motion()
            .scrollable(false)
            .p_0()
            .open(messages.open)
            .on_open_change(cx.listener(|this, &open, window, cx| {
                this.messages.update(cx, |messages, cx| {
                    messages.open = open;
                    if open {
                        for entry in &mut messages.entries {
                            entry.unread = false;
                        }
                    }
                    cx.notify();
                });
                if open {
                    window.clear_notifications(cx);
                }
            }))
            .trigger(
                icon_button(
                    "open-messages",
                    messages_bell_icon(messages.do_not_disturb, unread).text_color(color),
                    label,
                )
                .icon_size(px(15.))
                .debug_selector(|| "open-messages".into())
                .tooltip_placement(Placement::Bottom)
                .selected(messages.open)
                .when_some(dot_color, |trigger, dot_color| {
                    trigger.child(
                        div()
                            .absolute()
                            // The BellDot badge is centered at (18, 5) in
                            // the centered bell's 24-unit viewBox.
                            .top(px(7.125))
                            .right(px(7.75))
                            .size(px(5.))
                            .rounded_full()
                            .bg(dot_color)
                            .debug_selector(|| "messages-unread-dot".into()),
                    )
                }),
            )
            .content(move |_, window, cx| {
                workspace
                    .read_with(cx, |workspace, cx| {
                        workspace.messages_panel(window, cx, colors, owner.clone())
                    })
                    .map(IntoElement::into_any_element)
                    .unwrap_or_else(|_| div().into_any_element())
            })
    }

    fn messages_panel(
        &self,
        window: &Window,
        cx: &App,
        colors: Palette,
        owner: WeakEntity<Workspace>,
    ) -> Div {
        let messages = self.messages.read(cx);
        let workspace = self.messages.clone();
        let width = px(420.).min((window.viewport_size().width - px(24.)).max(px(1.)));
        v_flex()
            .debug_selector(|| "messages-panel".into())
            .w(width)
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(div().text_sm().font_semibold().child(t!("messages.title")))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .debug_selector(|| "messages-do-not-disturb".into())
                                    .child(
                                        Switch::new("messages-do-not-disturb")
                                            .small()
                                            .label(t!("messages.do_not_disturb").into_owned())
                                            .checked(messages.do_not_disturb)
                                            .on_click(move |&checked, window, cx| {
                                                _ = owner.update(cx, |workspace, cx| {
                                                    let mut config =
                                                        workspace.config.current().clone();
                                                    config.notifications.do_not_disturb = checked;
                                                    if let Err(error) = workspace
                                                        .commit_settings(config, window, cx)
                                                    {
                                                        workspace.show_error(error, window, cx);
                                                    }
                                                });
                                            }),
                                    ),
                            )
                            .child(
                                message_danger_button(
                                    compact_icon_button(
                                        "clear-messages",
                                        IconName::Trash,
                                        t!("messages.clear"),
                                    ),
                                    colors,
                                    cx,
                                )
                                .when(!messages.entries.is_empty(), |button| {
                                    button.cursor_pointer()
                                })
                                .debug_selector(|| "clear-messages".into())
                                .disabled(messages.entries.is_empty())
                                .on_click(move |_, _, cx| {
                                    workspace.update(cx, |messages, cx| {
                                        messages.entries.clear();
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
            .when(
                messages.entries.is_empty() && !messages.document_loading,
                |panel| {
                    panel.child(
                        div()
                            .p_4()
                            .text_sm()
                            .text_color(colors.muted)
                            .child(t!("messages.empty")),
                    )
                },
            )
            .when(
                !messages.entries.is_empty() || messages.document_loading,
                |panel| {
                    panel.child(
                        v_flex()
                            .id("messages-list")
                            .max_h(window.viewport_size().height * 0.55)
                            .overflow_y_scroll()
                            .when(messages.document_loading, |list| {
                                list.child(
                                    document_loading_row(cx.theme().info)
                                        .debug_selector(|| "document-loading-message".into())
                                        .px_3()
                                        .py_2()
                                        .border_b_1()
                                        .border_color(colors.border),
                                )
                            })
                            .children(
                                messages
                                    .entries
                                    .iter()
                                    .rev()
                                    .map(|entry| message_row(entry, &self.messages, cx, colors)),
                            ),
                    )
                },
            )
    }
}

fn messages_bell_icon(muted: bool, unread: bool) -> Icon {
    let name = if muted {
        IconName::BellOff
    } else {
        IconName::Bell
    };
    if !unread {
        return Icon::new(name);
    }
    static BELL: OnceLock<Icon> = OnceLock::new();
    static MUTED: OnceLock<Icon> = OnceLock::new();
    let cached = if muted { &MUTED } else { &BELL };
    cached
        .get_or_init(|| {
            let Ok(Some(asset)) = AllAssets.load(name.path().as_ref()) else {
                return Icon::new(name);
            };
            let Ok(bell) = std::str::from_utf8(&asset) else {
                return Icon::new(name);
            };
            Icon::default().data(masked_bell_svg(bell).as_bytes())
        })
        .clone()
}

fn masked_bell_svg(bell: &str) -> String {
    // Cut through the bell so the title bar's current surface shows in the gap.
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<mask id="unread" maskUnits="userSpaceOnUse" x="0" y="0" width="24" height="24">
<rect width="24" height="24" fill="white"/>
<circle cx="18" cy="5" r="5.5" fill="black"/>
</mask><g mask="url(#unread)">{bell}</g></svg>"#
    )
}

fn message_danger_button(button: Button, colors: Palette, cx: &App) -> Button {
    button.text_color(colors.muted).custom(
        ButtonCustomVariant::new(cx)
            .foreground(colors.danger)
            .hover(colors.danger.opacity(0.12))
            .active(colors.danger.opacity(0.20)),
    )
}

fn message_row(entry: &Entry, messages: &Entity<Messages>, cx: &App, colors: Palette) -> Div {
    let id = entry.id;
    let copied = messages.read(cx).copied == Some(id);
    let messages = messages.downgrade();
    let (copy_icon, copy_icon_size, copy_label) = if copied {
        (IconName::Check, px(12.), t!("messages.copied"))
    } else {
        (IconName::Copy, px(10.), t!("messages.copy"))
    };
    let (name, color) = match entry.message.kind {
        NotificationType::Info => (IconName::Info, cx.theme().info),
        NotificationType::Success => (IconName::CircleCheck, cx.theme().success),
        NotificationType::Warning => (IconName::TriangleAlert, cx.theme().warning),
        NotificationType::Error => (IconName::CircleX, cx.theme().danger),
    };
    h_flex()
        .debug_selector(|| "message-row".into())
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(colors.border)
        .child(icon(name, color, 16.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .items_start()
                        .gap_1()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .when_some(entry.message.title.clone(), |col, title| {
                                    col.child(div().text_sm().font_medium().child(title))
                                })
                                .child(div().text_sm().child(entry.message.text.clone())),
                        )
                        .child(
                            icon_button(("copy-message", id), copy_icon, copy_label)
                                .size(TAB_CLOSE_BUTTON_SIZE)
                                .icon_size(copy_icon_size)
                                .flex_shrink_0()
                                .debug_selector(move || format!("copy-message:{id}"))
                                .on_click(move |_, _, cx| {
                                    _ = messages.update(cx, |messages, cx| {
                                        messages.copy_message(id, cx);
                                    });
                                }),
                        )
                        .child(
                            message_danger_button(
                                icon_button(
                                    ("remove-message", id),
                                    IconName::X,
                                    t!("messages.remove"),
                                ),
                                colors,
                                cx,
                            )
                            .size(TAB_CLOSE_BUTTON_SIZE)
                            .icon_size(TAB_CLOSE_ICON_SIZE)
                            .flex_shrink_0()
                            .cursor_pointer()
                            .debug_selector(move || format!("remove-message:{id}"))
                            .on_click(move |_, window, cx| remove(id, window, cx)),
                        ),
                )
                .when(entry.repeats > 1, |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(colors.muted)
                            .child(t!("messages.repeated", count = entry.repeats)),
                    )
                })
                .when_some(entry.message.detail.clone(), |row, detail| {
                    row.child(
                        div()
                            .debug_selector(move || format!("message-detail:{id}"))
                            .text_xs()
                            .text_color(colors.muted)
                            .child(detail),
                    )
                })
                .when(!entry.message.actions.is_empty(), |row| {
                    row.child(action_row(&entry.message.actions, id, true))
                }),
        )
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use gpui::{
        Context, Render, TestAppContext, TestDispatcher, VisualTestContext, Window, div, px, size,
    };
    use gpui_component::{Root, notification::Notification};

    const FAILED_PATH: &str = "notes.txt";

    #[::core::prelude::v1::test]
    fn unread_badge_cuts_through_both_bell_icons() -> anyhow::Result<()> {
        let renderer = gpui::SvgRenderer::new(std::sync::Arc::new(AllAssets));
        for bell in [IconName::Bell, IconName::BellOff] {
            let asset = AllAssets.load(bell.path().as_ref())?.unwrap();
            let regular = renderer.render_single_frame(&asset, 1.)?;
            let cutout = renderer.render_single_frame(
                masked_bell_svg(std::str::from_utf8(&asset)?).as_bytes(),
                1.,
            )?;
            let width = regular.size(0).width.0 as usize;
            let height = regular.size(0).height.0 as usize;
            assert_eq!(cutout.size(0), regular.size(0));
            let regular = regular.as_bytes(0).unwrap();
            let cutout = cutout.as_bytes(0).unwrap();
            let mut removed_stroke = false;
            for (i, (before, after)) in regular
                .chunks_exact(4)
                .zip(cutout.chunks_exact(4))
                .enumerate()
            {
                let x = ((i % width) as f32 + 0.5) * 24. / width as f32;
                let y = ((i / width) as f32 + 0.5) * 24. / height as f32;
                if (x - 18.).hypot(y - 5.) < 4.5 {
                    assert_eq!(after[3], 0, "{bell:?} at ({x}, {y})");
                    removed_stroke |= before[3] > 0;
                }
            }
            assert!(removed_stroke, "{bell:?} must overlap the badge");
        }
        Ok(())
    }

    fn failed_save(path: &str) -> Message {
        let mut message = Message::new(NotificationType::Error, "Save failed");
        message.file_failure = Some(FileFailure {
            operation: FileOperation::Save,
            root: None,
            path: path.into(),
            cause: FailureCause::Io(ErrorKind::PermissionDenied, None),
        });
        message
    }

    #[::core::prelude::v1::test]
    fn repeated_file_errors_keep_the_original_toast_and_distinct_history() {
        let now = Instant::now();
        let mut messages = Messages::default();
        assert_eq!(
            messages.record(failed_save(FAILED_PATH), now),
            Some((1, true))
        );
        assert_eq!(messages.record(failed_save(FAILED_PATH), now), None);
        assert_eq!(
            messages.record(failed_save("other.txt"), now),
            Some((2, true))
        );
        assert_eq!(
            messages.record(failed_save("third.txt"), now),
            Some((3, true))
        );
        assert_eq!(messages.entries[0].repeats, 2);
        assert_eq!(messages.record(failed_save(FAILED_PATH), now), None);
        assert_eq!(messages.entries.back().unwrap().repeats, 3);
        assert_eq!(
            messages.record(failed_save(FAILED_PATH), now + REPEAT_INTERVAL),
            Some((4, true)),
        );
    }

    #[::core::prelude::v1::test]
    fn history_bypass_applies_only_to_informational_toasts() {
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|_| Probe);
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(600.), px(400.)));
        let messages = visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            let messages = cx.new(|_| Messages::default());
            cx.default_global::<WindowMessages>()
                .0
                .insert(window.window_handle().window_id(), messages.downgrade());
            for kind in [NotificationType::Info, NotificationType::Success] {
                post(
                    Message::new(kind, "Only a toast").without_history(),
                    window,
                    cx,
                );
            }
            assert_eq!(window.notifications(cx).len(), 2);
            assert!(messages.read(cx).entries.is_empty());
            Messages::set_do_not_disturb(&messages, true, window, cx);
            messages
        });
        draw_frames(visual);
        visual.update(|window, cx| {
            post(
                Message::new(NotificationType::Info, "Muted toast").without_history(),
                window,
                cx,
            );
            post(
                Message::new(NotificationType::Info, "Default info"),
                window,
                cx,
            );
            post(
                Message::new(NotificationType::Success, "Default success"),
                window,
                cx,
            );
            post(
                Message::new(NotificationType::Warning, "Warning").without_history(),
                window,
                cx,
            );
            post(
                Message::new(NotificationType::Error, "Error").without_history(),
                window,
                cx,
            );
            post(
                Message::new(NotificationType::Info, "Center only")
                    .without_history()
                    .center_only(),
                window,
                cx,
            );
            assert!(window.notifications(cx).is_empty());
            let entries = &messages.read(cx).entries;
            assert!(entries.iter().all(|entry| entry.unread));
            assert_eq!(
                entries
                    .iter()
                    .map(|entry| entry.message.text.as_ref())
                    .collect::<Vec<_>>(),
                [
                    "Default info",
                    "Default success",
                    "Warning",
                    "Error",
                    "Center only"
                ],
            );
            Messages::set_do_not_disturb(&messages, false, window, cx);
            messages.update(cx, |messages, _| messages.open = true);
            post(
                Message::new(NotificationType::Success, "Panel open").without_history(),
                window,
                cx,
            );
            assert!(window.notifications(cx).is_empty());
            assert_eq!(messages.read(cx).entries.len(), 5);
        });
    }

    #[::core::prelude::v1::test]
    fn document_progress_waits_without_moving_the_reader_and_leaves_no_history()
    -> anyhow::Result<()> {
        use crate::{
            config::ConfigFile,
            docs::PreparedDocument,
            repository::{Repository, Store},
            session::WorktreeSession,
        };
        use std::{fs, process::Command, sync::Arc};

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(root.join("README.md"), "# Original\n\nRead this first.\n")?;
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let repository = Repository::open(&root)?;
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Workspace::with_config(store, config, super::super::WorkspaceView::Docs, window, cx)
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1120.), px(760.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                let session = WorktreeSession {
                    document: Some("README.md".into()),
                    ..Default::default()
                };
                this.apply_repository(repository, session, None, None, window, cx);
            });
        });
        draw_frames(visual);

        let start = |visual: &mut VisualTestContext, path: &'static str| {
            let (send, receive) = futures_channel::oneshot::channel::<PreparedDocument>();
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let prepared = cx.background_spawn(async move { Ok(receive.await?) });
                    let from = this.document_history_location(cx);
                    this.open_doc_request(
                        path.into(),
                        None,
                        None,
                        Some(prepared),
                        Some(super::super::DocumentNavigation::Record(from)),
                        window,
                        cx,
                    );
                });
            });
            visual.run_until_parked();
            send
        };
        let paint = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let fast = start(visual, "fast.md");
        visual.executor().advance_clock(Duration::from_millis(199));
        paint(visual);
        assert!(visual.debug_bounds("document-loading-toast").is_none());
        assert!(fast.send(PreparedDocument::new("# Fast\n".into())?).is_ok());
        draw_frames(visual);
        assert!(visual.debug_bounds("document-loading-toast").is_none());

        let (reader, before) = visual.update(|_, cx| {
            let reader = workspace.read(cx).doc.clone().unwrap();
            assert_eq!(reader.read(cx).path, Path::new("fast.md"));
            let bounds = reader.read(cx).block_bounds(0, cx);
            (reader, bounds)
        });
        let slow = start(visual, "slow.md");
        visual.executor().advance_clock(Duration::from_millis(199));
        paint(visual);
        assert!(visual.debug_bounds("document-loading-toast").is_none());
        visual.executor().advance_clock(Duration::from_millis(1));
        paint(visual);
        assert!(visual.debug_bounds("document-loading-toast").is_some());
        visual.update(|_, cx| {
            assert_eq!(reader.read(cx).block_bounds(0, cx), before);
        });
        assert!(visual.debug_bounds("messages-unread-dot").is_none());

        let bell = visual.debug_bounds("open-messages").unwrap().center();
        visual.simulate_click(bell, Modifiers::default());
        draw_frames(visual);
        assert!(visual.debug_bounds("document-loading-message").is_some());
        assert!(slow.send(PreparedDocument::new("# Slow\n".into())?).is_ok());
        draw_frames(visual);
        assert!(visual.debug_bounds("document-loading-toast").is_none());
        assert!(visual.debug_bounds("document-loading-message").is_none());
        visual.update(|_, cx| assert!(workspace.read(cx).messages.read(cx).entries.is_empty()));

        let canceled = start(visual, "canceled.md");
        visual.executor().advance_clock(Duration::from_millis(200));
        paint(visual);
        assert!(visual.debug_bounds("document-loading-message").is_some());
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.navigate_document("slow.md".into(), None, window, cx);
            });
        });
        draw_frames(visual);
        assert!(
            canceled
                .send(PreparedDocument::new("# Canceled\n".into())?)
                .is_err()
        );
        assert!(visual.debug_bounds("document-loading-message").is_none());
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn messages_bell_hides_toasts_and_keeps_actions_and_muted_messages() -> anyhow::Result<()> {
        use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers};
        use std::{cell::Cell, sync::Arc};

        let fixture = tempfile::tempdir()?;
        let config_path = fixture.path().join("config.toml");
        let config = crate::config::ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(crate::repository::Store::new(fixture.path().join("state"))?);
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let mut state = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::with_config(
                    store,
                    config,
                    super::super::WorkspaceView::Editor,
                    window,
                    cx,
                )
            });
            state = Some(workspace.read(cx).messages.clone());
            Root::new(workspace, window, cx)
        });
        let state = state.unwrap();
        visual.simulate_resize(size(px(940.), px(580.)));
        visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.activate_window();
            post(failed_save(FAILED_PATH), window, cx);
            post(failed_save(FAILED_PATH), window, cx);
        });
        draw_frames(visual);
        let close = visual.debug_bounds("notification-close").unwrap().center();
        visual.simulate_click(close, Modifiers::default());
        draw_frames(visual);
        visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));

        let ran = Rc::new(Cell::new(false));
        let ran_action = ran.clone();
        visual.update(|window, cx| {
            post(
                Message::new(NotificationType::Info, "Install tools")
                    .detail("/project/tools\nCheck the toolchain.")
                    .actions(vec![MessageAction::new(
                        "test-install",
                        "Install",
                        true,
                        move |_, _, _| ran_action.set(true),
                    )]),
                window,
                cx,
            );
            assert_eq!(window.notifications(cx).len(), 1);
        });
        let assert_dot_color = |visual: &mut VisualTestContext, expected: fn(&App) -> Hsla| {
            draw_frames(visual);
            let dot = visual.debug_bounds("messages-unread-dot").unwrap().center();
            visual.update(|window, cx| {
                let scale = window.scale_factor();
                let center = point(dot.x.scale(scale), dot.y.scale(scale));
                assert!(window.painted_quads().iter().any(|quad| {
                    quad.bounds.contains(&center) && quad.background == expected(cx).into()
                }));
            });
        };
        let red = |cx: &App| Palette::for_mode(cx.theme().mode).danger;
        let green = |cx: &App| cx.theme().success;
        assert_dot_color(visual, red);
        let bell = visual.debug_bounds("open-messages").unwrap().center();
        let dot = visual.debug_bounds("messages-unread-dot").unwrap().center();
        assert!((dot.x - bell.x - px(3.75)).abs() <= px(0.5));
        assert!((dot.y - bell.y + px(4.375)).abs() <= px(0.5));
        visual.simulate_click(dot, Modifiers::default());
        draw_frames(visual);
        assert!(visual.debug_bounds("messages-panel").is_some());
        assert!(visual.debug_bounds("messages-unread-dot").is_none());
        assert!(visual.debug_bounds("notification-message").is_none());
        visual.update(|_, cx| {
            let messages = state.read(cx);
            assert_eq!(messages.entries.len(), 2);
            assert_eq!(messages.entries[0].repeats, 2);
        });
        let copy = visual.debug_bounds("copy-message:2").unwrap();
        let remove = visual.debug_bounds("remove-message:2").unwrap();
        let detail = visual.debug_bounds("message-detail:2").unwrap();
        assert_eq!(
            copy.size,
            size(TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_BUTTON_SIZE)
        );
        assert_eq!(copy.size, remove.size);
        assert_eq!(copy.top(), remove.top());
        assert!(detail.top() >= remove.bottom());
        assert_eq!(detail.right(), remove.right());

        for position in [
            remove.center(),
            visual.debug_bounds("clear-messages").unwrap().center(),
        ] {
            visual.simulate_mouse_move(position, None, Modifiers::default());
            draw_frames(visual);
            visual.update(|window, cx| {
                let danger: Background = Palette::for_mode(cx.theme().mode)
                    .danger
                    .opacity(0.12)
                    .into();
                let scale = window.scale_factor();
                let position = point(position.x.scale(scale), position.y.scale(scale));
                assert!(
                    window.painted_quads().iter().any(|quad| {
                        quad.bounds.contains(&position) && quad.background == danger
                    })
                );
            });
        }

        visual.simulate_keystrokes("tab tab tab");
        draw_frames(visual);
        let keystroke = Keystroke::parse("enter").unwrap();
        visual.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        visual.simulate_event(KeyUpEvent { keystroke });
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("Install tools\n\n/project/tools\nCheck the toolchain."),
        );
        visual.update(|_, cx| assert_eq!(state.read(cx).copied, Some(2)));
        visual.executor().advance_clock(COPY_FEEDBACK_DURATION);
        draw_frames(visual);
        visual.update(|_, cx| assert_eq!(state.read(cx).copied, None));

        let plain_copy = visual.debug_bounds("copy-message:1").unwrap().center();
        visual.simulate_click(plain_copy, Modifiers::default());
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("Save failed"),
        );
        let action = visual
            .debug_bounds("test-install-in-messages")
            .unwrap()
            .center();
        visual.simulate_click(action, Modifiers::default());
        assert!(ran.get());
        let mute = visual
            .debug_bounds("messages-do-not-disturb")
            .unwrap()
            .center();
        visual.simulate_click(mute, Modifiers::default());
        draw_frames(visual);
        assert!(
            crate::config::ConfigFile::load(Some(config_path))
                .current()
                .notifications
                .do_not_disturb
        );
        visual.simulate_keystrokes("escape");
        draw_frames(visual);
        assert!(visual.debug_bounds("messages-panel").is_none());
        visual.update(|window, cx| {
            warning(window, cx, "A warning while muted");
            info(window, cx, "An informational message while muted");
            assert!(window.notifications(cx).is_empty());
            assert_eq!(state.read(cx).entries.len(), 4);
        });
        assert_dot_color(visual, red);
        visual.update(|window, cx| super::remove(3, window, cx));
        assert_dot_color(visual, green);
        visual.update(|window, cx| {
            super::remove(4, window, cx);
            post(
                Message::new(NotificationType::Success, "Success"),
                window,
                cx,
            );
        });
        assert_dot_color(visual, green);
        visual.update(|window, cx| super::remove(5, window, cx));
        draw_frames(visual);
        assert!(visual.debug_bounds("messages-unread-dot").is_none());
        visual.simulate_click(bell, Modifiers::default());
        draw_frames(visual);
        let clear = visual.debug_bounds("clear-messages").unwrap().center();
        visual.simulate_click(clear, Modifiers::default());
        visual.update(|_, cx| assert!(state.read(cx).entries.is_empty()));
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn recent_toasts_follow_the_latest_arrival_and_keep_separate_retention() {
        let toast = |id, kind| Message::new(kind, "Message").notification(Some(id));
        with_toast(toast(1, NotificationType::Info), |visual| {
            let count = |visual: &mut VisualTestContext| {
                visual.update(|window, cx| window.notifications(cx).len())
            };
            let advance = |visual: &mut VisualTestContext, seconds| {
                visual
                    .executor()
                    .advance_clock(Duration::from_secs(seconds));
                draw_frames(visual);
            };
            let push = |visual: &mut VisualTestContext, note: Notification| {
                visual.update(|window, cx| window.push_notification(note.placement(PLACEMENT), cx));
            };
            visual.update(|window, _| window.activate_window());
            push(visual, toast(2, NotificationType::Warning));
            advance(visual, 3);
            push(visual, toast(3, NotificationType::Error));
            push(
                visual,
                Message::new(NotificationType::Info, "Install tools")
                    .actions(vec![MessageAction::new(
                        "install",
                        "Install",
                        true,
                        |_, _, _| {},
                    )])
                    .notification(Some(4)),
            );
            advance(visual, 3);
            assert_eq!(count(visual), 4, "latest arrivals extend the whole stack");
            let position = visual
                .debug_bounds("notification-message")
                .unwrap()
                .center();
            visual.simulate_mouse_move(position, None, gpui::Modifiers::default());
            draw_frames(visual);
            advance(visual, 3);
            assert_eq!(count(visual), 4, "hover pauses the stack countdown");
            visual.simulate_mouse_move(
                gpui::point(px(2.), px(2.)),
                None,
                gpui::Modifiers::default(),
            );
            draw_frames(visual);
            advance(visual, 3);
            assert_eq!(count(visual), 0, "the whole stack fades out");
            push(visual, toast(5, NotificationType::Success));
            assert_eq!(
                count(visual),
                4,
                "the expired info stays out, and the action returns"
            );
            advance(visual, 60);
            push(visual, toast(6, NotificationType::Warning));
            assert_eq!(
                count(visual),
                1,
                "the older warnings, errors, and actions expired"
            );
        });
    }

    fn sample_toast_quad(visual: &mut VisualTestContext, color: Hsla) -> Option<(f32, f32)> {
        visual.update(|window, _| {
            window.painted_quads().into_iter().find_map(|quad| {
                let fill = quad.background.as_solid()?;
                (fill.h == color.h && fill.s == color.s && fill.l == color.l)
                    .then(|| (quad.bounds.top().0, fill.a))
            })
        })
    }

    fn tick_toast(visual: &mut VisualTestContext, milliseconds: u64) {
        visual
            .executor()
            .advance_clock(Duration::from_millis(milliseconds));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    #[::core::prelude::v1::test]
    fn persistent_toast_stays_visible_during_the_shared_idle_fade() {
        let warning = gpui::rgb(0xec1938).into();
        let progress = gpui::rgb(0x16b862).into();
        let note = Message::new(NotificationType::Warning, "Message")
            .notification(Some(1))
            .content(move |_, _, _| div().size(px(12.)).bg(warning).into_any_element());
        with_toast(note, |visual| {
            visual.update(|window, cx| {
                window.activate_window();
                window.push_notification(
                    Notification::new()
                        .placement(PLACEMENT)
                        .autohide(false)
                        .content(move |_, _, _| {
                            div().size(px(12.)).bg(progress).into_any_element()
                        }),
                    cx,
                );
            });
            draw_frames(visual);
            tick_toast(visual, 4520);
            let before = sample_toast_quad(visual, progress).unwrap();
            tick_toast(visual, 90);
            assert_eq!(sample_toast_quad(visual, progress), Some(before));
            assert!((sample_toast_quad(visual, warning).unwrap().1 - 0.75).abs() < 0.01);
            tick_toast(visual, 90);
            assert_eq!(sample_toast_quad(visual, progress).unwrap().1, 1.);
            assert!(sample_toast_quad(visual, warning).is_none_or(|(_, alpha)| alpha == 0.));
        });
    }

    #[::core::prelude::v1::test]
    fn stack_exit_translates_together_and_recovers_from_its_current_opacity() {
        fn card(id: u64, color: gpui::Hsla) -> Notification {
            Message::new(NotificationType::Warning, "Message")
                .notification(Some(id))
                .placement(PLACEMENT)
                .content(move |_, _, _| div().size(px(12.)).bg(color).into_any_element())
        }

        let sample = sample_toast_quad;
        let tick = tick_toast;
        let red = gpui::rgb(0xec1938).into();
        let green = gpui::rgb(0x16b862).into();
        with_toast(card(1, red), |visual| {
            visual.update(|window, cx| {
                window.activate_window();
                window.push_notification(card(2, green), cx);
            });
            draw_frames(visual);
            tick(visual, 4520);
            let before_red = sample(visual, red).expect("rear card at start of exit");
            let before_green = sample(visual, green).expect("front card at start of exit");
            tick(visual, 90);
            let fading_red = sample(visual, red).expect("rear card during exit");
            let fading_green = sample(visual, green).expect("front card during exit");
            let travel = fading_green.0 - before_green.0;
            assert!(travel > 0. && travel < 6., "travel was {travel}");
            assert!((fading_red.0 - before_red.0 - travel).abs() <= 1.);
            assert!((fading_red.1 - fading_green.1).abs() < 0.01);
            assert!((fading_green.1 - 0.75).abs() < 0.01);

            visual.update(|window, cx| {
                window.push_notification(card(3, gpui::rgb(0x2675d9).into()), cx);
            });
            tick(visual, 0);
            let recovering = sample(visual, green).expect("interrupted front card");
            assert!((recovering.1 - fading_green.1).abs() < 0.01);
            draw_frames(visual);
            assert_eq!(sample(visual, green).unwrap().1, 1.);
            tick(visual, 4520);
            assert!(sample(visual, green).is_some());
            tick(visual, 179);
            assert!(sample(visual, green).is_some_and(|(_, alpha)| alpha > 0.));
            tick(visual, 1);
            let finished = sample(visual, green);
            assert!(
                finished.is_none_or(|(_, alpha)| alpha == 0.),
                "{finished:?}"
            );
        });
    }

    fn draw_frames(visual: &mut VisualTestContext) {
        for _ in 0..12 {
            visual.executor().advance_clock(Duration::from_millis(40));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    struct Probe;

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div()
        }
    }

    /// Show one notification in a window of its own, then inspect the toast.
    fn with_toast(notification: Notification, check: impl FnOnce(&mut VisualTestContext)) {
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Probe);
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(600.), px(400.)));
        visual.update(|window, cx| {
            window.push_notification(notification.placement(PLACEMENT), cx);
        });
        for _ in 0..6 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        check(visual);
    }

    /// The icon shares its top edge with the first line of the message.
    ///
    /// A fixed offset from the card padded the icon down the line box, which
    /// reads as a low icon next to a title.
    #[::core::prelude::v1::test]
    fn the_icon_sits_on_the_first_line_of_a_titled_toast() {
        with_toast(
            Notification::warning("The file changed on disk.").title("File changed on disk"),
            |visual| {
                let icon = visual.debug_bounds("notification-icon").expect("icon");
                let title = visual.debug_bounds("notification-title").expect("title");
                assert_eq!(icon.top(), title.top(), "the icon follows the title");
            },
        );
    }

    #[::core::prelude::v1::test]
    fn the_icon_sits_on_the_first_line_of_a_plain_toast() {
        with_toast(
            Notification::error("A message long enough to wrap onto a second line."),
            |visual| {
                let icon = visual.debug_bounds("notification-icon").expect("icon");
                let message = visual
                    .debug_bounds("notification-message")
                    .expect("message");
                assert_eq!(icon.top(), message.top(), "the icon follows the message");
            },
        );
    }
    #[::core::prelude::v1::test]
    fn only_explicit_toast_closure_calls_user_dismiss() {
        use gpui::Modifiers;
        use std::{cell::Cell, rc::Rc, time::Duration};

        struct TestToast;
        let dismissals = Rc::new(Cell::new(0));
        let notification = || {
            let dismissals = dismissals.clone();
            Notification::info("Install the language server")
                .id::<TestToast>()
                .on_user_dismiss(move |_, _| dismissals.set(dismissals.get() + 1))
        };
        with_toast(notification(), |visual| {
            visual.update(|window, cx| {
                window.activate_window();
                window.remove_notification::<TestToast>(cx);
            });
            visual.executor().advance_clock(Duration::from_secs(6));
            visual.run_until_parked();
            assert_eq!(dismissals.get(), 0);
            visual.update(|window, cx| {
                window.push_notification(notification().placement(PLACEMENT), cx)
            });
            visual.executor().advance_clock(Duration::from_secs(6));
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
            assert_eq!(dismissals.get(), 0);
            visual.update(|window, cx| {
                window.push_notification(notification().placement(PLACEMENT).autohide(false), cx)
            });
            for _ in 0..8 {
                visual.executor().advance_clock(Duration::from_millis(40));
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
            }
            let position = visual.debug_bounds("notification-close").unwrap().center();
            visual.simulate_click(position, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(dismissals.get(), 1);
        });
    }
}
