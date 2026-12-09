use rust_i18n::t;

use std::{
    cell::RefCell,
    ffi::OsString,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
    time::{Duration, Instant},
};

use gpui::*;
use gpui_component::{
    ActiveTheme, Theme, ThemeMode, animation::ease_in_cubic, menu::ContextMenuExt as _,
};

use super::{
    super::{clipboard_images, file_tabs::TabDrag, toast, tree_transfer::TreeDrag},
    CopyTerminal, FindInTerminal, PasteTerminal,
};
use crate::remote::{RepoPath, SshSession};
use crate::repository::Repository;
use crate::session::TerminalTab;
use crate::terminal::{
    Command, Emulator, Event, ExitStatus, Frame, Link, LinkTarget, MouseAction, Process, PtySize,
    SelectionAction, Title, bounded_scrollback,
};

#[cfg(windows)]
mod directory;
mod find;
mod links;
mod paint;
mod path_drop;

use links::link_modifier;
use paint::Appearance;

#[derive(Clone)]
pub(super) enum Status {
    Starting,
    Running,
    Exited(u32),
    Failed(String),
}

pub(super) enum SessionEvent {
    Exited,
    StatusChanged,
    TitleChanged,
    OpenPath {
        path: PathBuf,
        position: Option<lsp_types::Position>,
    },
}

pub(super) struct Session {
    pub(super) focus: FocusHandle,
    pub(super) label: SharedString,
    pub(super) status: Status,
    root: PathBuf,
    shell: OsString,
    title: Option<Title>,
    last_directory: RefCell<Option<PathBuf>>,
    last_scrollback: RefCell<Arc<str>>,
    #[cfg(windows)]
    directory_report: directory::DirectoryReport,
    ssh: Option<crate::remote::SshSession>,
    process: Option<Process>,
    commands: Sender<Command>,
    pending: Option<(mpsc::Receiver<Command>, async_channel::Sender<Event>)>,
    emulator: Option<Emulator>,
    find: find::Find,
    frame: Frame,
    dirty: bool,
    appearance: Option<Appearance>,
    geometry: Geometry,
    scroll_remainder: f32,
    dragging_selection: bool,
    selection_pointer: Point<Pixels>,
    pressed_link: Option<(Link, Point<Pixels>)>,
    deferred_file_press: Option<(Link, MouseDownEvent)>,
    link_hover: Option<Point<Pixels>>,
    context_link: Option<LinkTarget>,
    right_mouse_reported: bool,
    scroll_drag: Option<Pixels>,
    scrollbar_fade: Fade,
    scrollbar_last_activity: Option<Instant>,
    scrollbar_hovered: bool,
    scrollbar_idle_task: Option<Task<()>>,
    marked: String,
    marked_selection: Range<usize>,
    ime_anchor: Option<Bounds<Pixels>>,
    sync_task: Option<Task<()>>,
    blink: Instant,
    blink_task: Option<Task<()>>,
    selection_task: Option<Task<()>>,
    _task: Task<()>,
}

impl EventEmitter<SessionEvent> for Session {}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Geometry {
    bounds: Bounds<Pixels>,
    cell: Size<Pixels>,
    cols: u16,
    rows: u16,
}

impl Geometry {
    fn origin(self, x: usize, y: usize) -> Point<Pixels> {
        self.bounds.origin + point(self.cell.width * x as f32, self.cell.height * y as f32)
    }

    fn cell_at(self, point: Point<Pixels>) -> (u16, u16) {
        let offset = point - self.bounds.origin;
        let x = (offset.x / self.cell.width).floor() as u16;
        let y = (offset.y / self.cell.height).floor() as u16;
        (x.min(self.cols - 1), y.min(self.rows - 1))
    }

    fn relative(self, point: Point<Pixels>) -> (f32, f32) {
        let offset = point - self.bounds.origin;
        // The bridge uses integral logical cell sizes for input and PTY sizing.
        (
            offset.x.as_f32() / self.cell.width.as_f32() * self.cell.width.as_f32().round(),
            offset.y.as_f32() / self.cell.height.as_f32() * self.cell.height.as_f32().round(),
        )
    }

    fn size(self) -> PtySize {
        PtySize {
            cols: self.cols,
            rows: self.rows,
            cell_width: self.cell.width.as_f32().round().max(1.) as u16,
            cell_height: self.cell.height.as_f32().round().max(1.) as u16,
        }
    }
}

/// A fade-only opacity transition for the terminal's hand-painted scrollbar.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f32,
    target: f32,
    started_at: Instant,
    duration: Duration,
}

impl Fade {
    fn settled(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            target: value,
            started_at: now,
            duration: Duration::ZERO,
        }
    }

    fn sample(&self, now: Instant) -> (f32, bool) {
        if self.from == self.target || self.duration.is_zero() {
            return (self.target, false);
        }
        let linear = now.saturating_duration_since(self.started_at).as_secs_f32()
            / self.duration.as_secs_f32();
        if linear >= 1.0 {
            (self.target, false)
        } else {
            let factor = if self.target > self.from {
                linear
            } else {
                ease_in_cubic(linear)
            };
            (self.from + (self.target - self.from) * factor, true)
        }
    }

    fn set_target(&mut self, target: f32, duration: Duration, now: Instant) -> (f32, bool) {
        if duration.is_zero() {
            *self = Self::settled(target, now);
            return (target, false);
        }
        if self.target != target {
            let current = self.sample(now).0;
            self.from = current;
            self.target = target;
            self.started_at = now;
            self.duration = duration;
        }
        self.sample(now)
    }
}

impl Session {
    pub(super) fn new(
        tab: TerminalTab,
        root: &Path,
        shell: OsString,
        ssh: Option<crate::remote::SshSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TerminalTab {
            directory,
            scrollback,
            ..
        } = tab;
        let root = Self::directory_root(root);
        let directory = if ssh.is_some() {
            directory
        } else {
            directory.map(|path| root.join(path))
        };
        let title_directory = directory.as_deref().map(|path| root.join(path));
        let label = Self::title_label(
            title_directory.as_deref().unwrap_or(&root),
            &Self::shell_label(&shell, ssh.is_some()),
        );
        let (commands, requests) = mpsc::channel();
        let (output, events) = async_channel::bounded(16);
        let task = cx.spawn(async move |view, cx| {
            while let Ok(event) = events.recv().await {
                let mut batch = vec![event];
                for _ in 0..15 {
                    let Ok(event) = events.try_recv() else { break };
                    batch.push(event);
                }
                if view.update(cx, |this, cx| this.output(batch, cx)).is_err() {
                    return;
                }
                // Yield to layout and input during large bursts of PTY output.
                cx.background_executor()
                    .timer(Duration::from_millis(4))
                    .await;
            }
        });
        let focus = cx.focus_handle().tab_index(0).tab_stop(true);
        cx.on_focus(&focus, window, |this, _, cx| {
            this.blink = Instant::now();
            if let Some(emulator) = &mut this.emulator {
                emulator.focus(true);
            }
            cx.notify();
        })
        .detach();
        cx.on_blur(&focus, window, |this, _, cx| {
            if let Some(emulator) = &mut this.emulator {
                emulator.focus(false);
            }
            this.marked.clear();
            this.marked_selection = 0..0;
            this.end_mouse_selection(cx);
            this.scroll_drag = None;
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.end_mouse_selection(cx);
                this.set_link_hover(None, cx);
                this.scroll_drag = None;
            }
        })
        .detach();
        cx.observe_global::<Theme>(|this, cx| {
            if this.update_appearance(cx) {
                cx.notify();
            }
        })
        .detach();
        Self {
            focus,
            label,
            root,
            shell,
            title: None,
            last_directory: RefCell::new(directory),
            last_scrollback: RefCell::new(
                if bounded_scrollback(&scrollback).len() == scrollback.len() {
                    scrollback
                } else {
                    bounded_scrollback(&scrollback).into()
                },
            ),
            #[cfg(windows)]
            directory_report: directory::DirectoryReport::default(),
            ssh,
            commands,
            pending: Some((requests, output)),
            process: None,
            emulator: None,
            find: find::Find::default(),
            status: Status::Starting,
            frame: Frame::default(),
            dirty: true,
            appearance: None,
            geometry: Geometry::default(),
            scroll_remainder: 0.,
            dragging_selection: false,
            selection_pointer: Point::default(),
            pressed_link: None,
            deferred_file_press: None,
            link_hover: None,
            context_link: None,
            right_mouse_reported: false,
            scroll_drag: None,
            scrollbar_fade: Fade::settled(0.0, Instant::now()),
            scrollbar_last_activity: None,
            scrollbar_hovered: false,
            scrollbar_idle_task: None,
            marked: String::new(),
            marked_selection: 0..0,
            ime_anchor: None,
            sync_task: None,
            blink: Instant::now(),
            blink_task: None,
            selection_task: None,
            _task: task,
        }
    }

    pub(super) fn relocate_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        let root = Self::directory_root(root);
        let directory = self.last_directory.get_mut();
        if let Some(relative) = directory
            .as_deref()
            .and_then(|path| path.strip_prefix(&self.root).ok())
        {
            *directory = Some(root.join(relative));
        }
        self.root = root;
        self.refresh_title(cx);
    }

    fn shell_label(shell: &std::ffi::OsStr, remote: bool) -> std::borrow::Cow<'_, str> {
        if remote {
            return "SSH".into();
        }
        let path = Path::new(shell);
        let name = if cfg!(windows) {
            path.file_stem()
        } else {
            path.file_name()
        };
        name.unwrap_or(shell).to_string_lossy()
    }

    fn title_label(directory: &Path, process: &str) -> SharedString {
        let name = directory.file_name().map_or_else(
            || crate::paths::display(directory),
            |name| name.to_string_lossy().into_owned(),
        );
        format!("{} · {process}", name.replace(char::is_control, " ")).into()
    }

    fn refresh_title(&mut self, cx: &mut Context<Self>) {
        let directory = self
            .title
            .as_ref()
            .and_then(|title| title.directory.clone());
        #[cfg(windows)]
        let directory = self.directory_report.path().cloned().or(directory);
        let directory = directory.or_else(|| self.reported_directory()).or_else(|| {
            self.last_directory
                .borrow()
                .as_deref()
                .map(|path| self.root.join(path))
        });
        let process = self
            .title
            .as_ref()
            .map(|title| title.process.as_str().into())
            .unwrap_or_else(|| Self::shell_label(&self.shell, self.ssh.is_some()));
        let label = Self::title_label(directory.as_deref().unwrap_or(&self.root), &process);
        if label != self.label {
            self.label = label;
            cx.emit(SessionEvent::TitleChanged);
            cx.notify();
        }
    }

    fn directory_root(root: &Path) -> PathBuf {
        crate::remote::SshTarget::parse(root)
            .ok()
            .flatten()
            .map_or_else(|| root.to_owned(), |target| target.path)
    }

    pub(super) fn reported_directory(&self) -> Option<PathBuf> {
        #[cfg(windows)]
        if self.ssh.is_none() {
            return self.directory_report.path().cloned();
        }
        self.process.as_ref().and_then(Process::working_directory)
    }

    pub(super) fn local_file_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_owned()
        } else {
            self.reported_directory()
                .as_deref()
                .unwrap_or(&self.root)
                .join(path)
        }
    }

    pub(super) fn snapshot_directory(&self) -> Option<PathBuf> {
        if self.ssh.is_some() {
            if let Some(path) = self.reported_directory() {
                let path = path
                    .strip_prefix(&self.root)
                    .map_or(path.clone(), Path::to_owned);
                self.last_directory.replace(Some(path));
            }
            return self.last_directory.borrow().clone();
        }
        if let Some(path) = self
            .reported_directory()
            .filter(|path| path.is_absolute() && path.to_str().is_some())
        {
            self.last_directory.replace(Some(path));
        }
        self.last_directory.borrow().as_ref().map(|path| {
            path.strip_prefix(&self.root)
                .map_or_else(|_| path.clone(), Path::to_owned)
        })
    }

    pub(super) fn scrollback_snapshot(&self, enabled: bool) -> Arc<str> {
        if !enabled {
            self.last_scrollback.replace(Arc::default());
        } else if let Some(history) = self
            .emulator
            .as_ref()
            .and_then(Emulator::scrollback_snapshot)
        {
            self.last_scrollback.replace(history);
        }
        self.last_scrollback.borrow().clone()
    }

    pub(super) fn terminate(&mut self) -> Option<Process> {
        let mut process = self.process.take()?;
        process.terminate();
        Some(process)
    }

    pub(super) fn composing(&self) -> bool {
        !self.marked.is_empty()
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.emit(SessionEvent::StatusChanged);
        cx.notify();
    }

    fn output(&mut self, events: Vec<Event>, cx: &mut Context<Self>) {
        let mut title_changed = false;
        let mut grid_changed = false;
        for event in events {
            match event {
                Event::Output(bytes) => {
                    #[cfg(windows)]
                    if self.ssh.is_none() {
                        title_changed |= self.directory_report.advance(&bytes);
                    }
                    if let Some(emulator) = &mut self.emulator {
                        emulator.write(&bytes);
                        self.dirty = true;
                        grid_changed = true;
                    }
                    if matches!(self.status, Status::Starting) {
                        self.set_status(Status::Running, cx);
                    }
                }
                Event::Title(title) => {
                    self.title = Some(title);
                    title_changed = true;
                }
                Event::DirectoryChanged => title_changed = true,
                // EOF can return the last command's status, including nonzero codes.
                Event::Exit(ExitStatus::Exited(_)) => cx.emit(SessionEvent::Exited),
                Event::Exit(ExitStatus::Aborted(code)) => {
                    if let Some(emulator) = &mut self.emulator {
                        emulator.finish_sync();
                        self.dirty = true;
                        grid_changed = true;
                    }
                    self.set_status(Status::Exited(code), cx);
                }
                Event::Error(error) => self.set_status(Status::Failed(error), cx),
            }
        }
        if title_changed {
            self.refresh_title(cx);
        }
        if grid_changed {
            self.schedule_find_refresh(cx);
        }
        self.schedule_sync(cx);
        cx.notify();
    }

    fn schedule_sync(&mut self, cx: &Context<Self>) {
        if self.sync_task.is_some() {
            return;
        }
        let Some(deadline) = self.emulator.as_ref().and_then(Emulator::sync_deadline) else {
            return;
        };
        self.sync_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(Instant::now()))
                .await;
            _ = view.update(cx, |this, cx| {
                this.sync_task = None;
                if let Some(emulator) = &mut this.emulator
                    && emulator
                        .sync_deadline()
                        .is_some_and(|deadline| deadline <= Instant::now())
                {
                    emulator.finish_sync();
                    this.dirty = true;
                    this.schedule_find_refresh(cx);
                    cx.notify();
                }
                this.schedule_sync(cx);
            });
        }));
    }

    fn grid_font(window: &Window) -> (Font, Pixels) {
        let style = window.text_style();
        let mut font = style.font();
        font.features = FontFeatures::disable_ligatures();
        (font, style.font_size.to_pixels(window.rem_size()))
    }

    fn update_appearance(&mut self, cx: &App) -> bool {
        let appearance = Appearance::new(cx.theme().mode == ThemeMode::Dark);
        if self.appearance == Some(appearance) {
            return false;
        }
        let Some(emulator) = &mut self.emulator else {
            return false;
        };
        emulator.theme(
            appearance.foreground,
            appearance.background,
            &appearance.ansi,
            appearance.dark,
        );
        self.appearance = Some(appearance);
        self.dirty = true;
        true
    }

    fn layout_grid(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let (font, size) = Self::grid_font(window);
        let text = window.text_system();
        let font_id = text.resolve_font(&font);
        let scale = window.scale_factor();
        let line_height =
            (text.ascent(font_id, size) + text.descent(font_id, size).abs()).max(size);
        let cell = gpui::size(
            text.layout_width(font_id, size, 'W').max(px(1.)),
            px((line_height.as_f32() * scale).ceil() / scale),
        );
        if bounds.size.width < cell.width * 2. || bounds.size.height < cell.height {
            self.pressed_link = None;
            self.deferred_file_press = None;
            self.geometry = Geometry::default();
            return;
        }
        let geometry = Geometry {
            cols: ((bounds.size.width / cell.width).floor() as u16).clamp(2, 500),
            rows: ((bounds.size.height / cell.height).floor() as u16).clamp(1, 300),
            bounds,
            cell,
        };
        let size = geometry.size();
        if let Some((commands, output)) = self.pending.take() {
            let mut emulator = Emulator::new(size, self.commands.clone());
            emulator.restore_scrollback(
                &self.last_scrollback.borrow(),
                &t!("terminal.scrollback_restored"),
                cfg!(windows) && self.ssh.is_none(),
            );
            self.emulator = Some(emulator);
            self.schedule_find_refresh(cx);
            let process = match &self.ssh {
                Some(ssh) => Process::start_remote(
                    ssh.clone(),
                    self.last_directory.borrow().clone(),
                    size,
                    commands,
                    output,
                ),
                None => Process::start_local(
                    self.shell.clone(),
                    &self.root,
                    self.last_directory.borrow().as_deref(),
                    size,
                    commands,
                    output,
                ),
            };
            match process {
                Ok(process) => self.process = Some(process),
                Err(error) => self.set_status(Status::Failed(error.to_string()), cx),
            }
        } else if self.geometry.size() != size
            && let Some(emulator) = &mut self.emulator
        {
            emulator.resize(size, cfg!(windows) && self.ssh.is_none());
            _ = self.commands.send(Command::Resize(size));
            self.dirty = true;
            self.schedule_find_refresh(cx);
        }
        self.geometry = geometry;
        if self.appearance.is_none() {
            self.update_appearance(cx);
        }
        if self.dirty {
            if let Some(emulator) = &mut self.emulator {
                emulator.frame(&mut self.frame);
            }
            self.dirty = false;
        }
    }

    fn ime_bounds(&self) -> Option<Bounds<Pixels>> {
        let cursor = self.frame.cursor?;
        let geometry = self.geometry;
        (cursor.x < usize::from(geometry.cols) && cursor.y < usize::from(geometry.rows))
            .then(|| Bounds::new(geometry.origin(cursor.x, cursor.y), geometry.cell))
    }

    fn focused_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        let key = stroke.key.as_str();
        if self.emulator.is_none() {
            cx.stop_propagation();
            return;
        }
        if self.composing() {
            return;
        }
        // Plain text and IME commits reach EntityInputHandler once, through GPUI.
        if event.prefer_character_input && stroke.key_char.is_some()
            || !mods.control
                && !mods.alt
                && !mods.platform
                && stroke.key_char.is_some()
                && !matches!(key, "enter" | "tab" | "escape" | "backspace" | "delete")
        {
            return;
        }
        self.begin_input(cx);
        if let Some(emulator) = &mut self.emulator {
            emulator.key(
                key,
                modifier_bits(mods),
                stroke.key_char.as_deref().unwrap_or(""),
            );
        }
        cx.stop_propagation();
    }

    fn begin_input(&mut self, cx: &mut Context<Self>) {
        self.end_mouse_selection(cx);
        if let Some(emulator) = &mut self.emulator {
            emulator.scroll_to(usize::MAX);
            emulator.clear_selection();
            self.dirty = true;
        }
        self.blink = Instant::now();
        cx.notify();
    }

    fn selection_text(&self) -> Option<String> {
        self.emulator
            .as_ref()?
            .copy()
            .filter(|text| !text.is_empty())
    }

    fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.selection_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    fn can_paste(&self) -> bool {
        self.emulator.is_some() && matches!(self.status, Status::Starting | Status::Running)
    }

    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_paste()
            && let Some(item) = cx.read_from_clipboard()
        {
            self.paste(item, window, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() || !self.can_paste() {
            return;
        }
        self.begin_input(cx);
        if let Some(emulator) = &mut self.emulator {
            emulator.paste(text);
        }
    }

    fn accepts_worktree_path(&self, repo: &Repository, path: &Path) -> bool {
        self.can_paste()
            && self.root == Self::directory_root(&repo.root)
            && self.ssh.as_ref().map(SshSession::target)
                == repo.ssh.as_ref().map(SshSession::target)
            && (self.ssh.is_none() || !path.is_absolute())
    }

    fn drop_tree_path(&mut self, drag: &TreeDrag, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_worktree_path(&drag.repo, &drag.path, window, cx);
    }

    fn drop_tab_path(&mut self, drag: &TabDrag, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((repo, path)) = drag.terminal_source(cx) {
            self.drop_worktree_path(repo, path, window, cx);
        }
    }

    fn drop_worktree_path(
        &mut self,
        repo: &Repository,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_worktree_path(repo, path) {
            return;
        }
        let directory = self.reported_directory();
        let formatted = if self.ssh.is_some() {
            RepoPath::from_local(path).ok().and_then(|path| {
                path_drop::remote_path(&self.root, path.as_str(), directory.as_deref())
            })
        } else {
            path_drop::local_path(&self.root.join(path), directory.as_deref(), &self.shell)
        };
        if let Some(path) = formatted {
            self.focus.focus(window, cx);
            self.paste_text(&path, cx);
        } else {
            toast::error(window, cx, t!("terminal.path_drop_unavailable"));
        }
    }

    fn show_scrollbar(&mut self, cx: &mut Context<Self>) {
        self.scrollbar_last_activity = Some(Instant::now());
        if self.scrollbar_idle_task.is_none() {
            let idle = cx.theme().scrollbar_motion().idle();
            self.scrollbar_idle_task = Some(cx.spawn(async move |view, cx| {
                loop {
                    let remaining = view
                        .update(cx, |this, _| {
                            this.scrollbar_last_activity
                                .map(|last| idle.saturating_sub(last.elapsed()))
                                .unwrap_or(Duration::ZERO)
                        })
                        .unwrap_or(Duration::ZERO);
                    if remaining.is_zero() {
                        break;
                    }
                    cx.background_executor().timer(remaining).await;
                }
                _ = view.update(cx, |this, cx| {
                    this.scrollbar_idle_task = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn update_scrollbar_opacity(&mut self, window: &mut Window, cx: &mut Context<Self>) -> f32 {
        let motion = cx.theme().scrollbar_motion();
        let now = Instant::now();
        let visible = self.frame.scroll_maximum() != 0
            && (self.scroll_drag.is_some()
                || self.scrollbar_hovered
                || self
                    .scrollbar_last_activity
                    .is_some_and(|last| now.saturating_duration_since(last) < motion.idle()));
        let duration = if cx.reduce_motion() {
            Duration::ZERO
        } else if visible {
            motion.enter()
        } else {
            motion.exit()
        };
        let (opacity, running) =
            self.scrollbar_fade
                .set_target(if visible { 1.0 } else { 0.0 }, duration, now);
        if running {
            window.request_animation_frame();
        }
        opacity
    }

    fn scroll(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.pressed_link = None;
        self.forward_deferred_file_press();
        if let Some(emulator) = &mut self.emulator {
            emulator.scroll(delta);
            self.dirty = true;
            self.show_scrollbar(cx);
        }
    }

    fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.geometry.rows == 0 || event.modifiers.control || event.modifiers.platform {
            return;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(delta) => delta.y * 3.,
            ScrollDelta::Pixels(delta) => delta.y / self.geometry.cell.height,
        };
        self.scroll_remainder -= delta;
        let lines = self.scroll_remainder.trunc() as isize;
        self.scroll_remainder -= lines as f32;
        if lines != 0 {
            self.forward_deferred_file_press();
            let tracking = (event.source == ScrollSource::Pointer
                || self
                    .emulator
                    .as_ref()
                    .is_some_and(Emulator::in_alternate_screen))
                && !event.modifiers.shift
                && (0..lines.unsigned_abs().min(30)).fold(false, |_, _| {
                    self.mouse(
                        MouseAction::Press,
                        if lines < 0 { 4 } else { 5 },
                        event.modifiers,
                        false,
                        event.position,
                    )
                });
            if !tracking
                && (event.modifiers.shift
                    || !self
                        .emulator
                        .as_ref()
                        .is_some_and(|emulator| emulator.alternate_scroll(lines)))
            {
                self.scroll(lines, cx);
            }
        }
        cx.stop_propagation();
    }

    fn mouse(
        &mut self,
        action: MouseAction,
        button: u8,
        mods: Modifiers,
        pressed: bool,
        pos: Point<Pixels>,
    ) -> bool {
        let point = self.geometry.relative(pos);
        self.geometry.rows != 0
            && self.emulator.as_mut().is_some_and(|emulator| {
                emulator.mouse(action, button, modifier_bits(mods), pressed, point)
            })
    }

    fn select(
        &mut self,
        action: SelectionAction,
        pos: Point<Pixels>,
        clicks: usize,
        cx: &mut Context<Self>,
    ) {
        if self.geometry.rows != 0
            && let Some(emulator) = &mut self.emulator
        {
            emulator.select(
                action,
                self.geometry.cell_at(pos),
                self.geometry.relative(pos),
                clicks,
            );
            self.dirty = true;
            cx.notify();
        }
    }

    fn report_mouse_press(&mut self, event: &MouseDownEvent) -> bool {
        !event.modifiers.shift
            && self.mouse(
                MouseAction::Press,
                mouse_button(event.button),
                event.modifiers,
                true,
                event.position,
            )
    }

    fn forward_deferred_file_press(&mut self) {
        if let Some((_, press)) = self.deferred_file_press.take() {
            self.report_mouse_press(&press);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.forward_deferred_file_press();
        let link = (event.button == MouseButton::Left
            && event.click_count == 1
            && link_modifier(event.modifiers, cx))
        .then(|| self.link_at(event.position))
        .flatten();
        if let Some(link) = link
            && self.captures_file_link(link)
        {
            // Wait for the release before deciding who handles the click. A drag still
            // starts with the original press in the terminal application.
            self.deferred_file_press = Some((link.clone(), event.clone()));
            cx.stop_propagation();
            return;
        }
        let link = link.cloned();
        let reported = self.report_mouse_press(event);
        if event.button == MouseButton::Right {
            self.right_mouse_reported = reported;
            if !reported {
                self.context_link = self.link_at(event.position).map(|link| link.target.clone());
                self.set_link_hover(None, cx);
                return;
            }
        }
        if reported {
            cx.stop_propagation();
            return;
        }
        if event.button == MouseButton::Left {
            self.pressed_link = link.map(|link| (link, event.position));
            self.dragging_selection = true;
            self.selection_pointer = event.position;
            self.select(
                SelectionAction::Press,
                event.position,
                event.click_count,
                cx,
            );
        }
        cx.stop_propagation();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, hovered: bool, cx: &mut Context<Self>) {
        if let Some((_, press)) = &self.deferred_file_press {
            if hovered
                && link_modifier(event.modifiers, cx)
                && (event.position - press.position).magnitude() <= 2.
            {
                return;
            }
            self.forward_deferred_file_press();
        }
        if self.dragging_selection && event.dragging() {
            if let Some((_, origin)) = &self.pressed_link {
                if (event.position - *origin).magnitude() <= 2. {
                    return;
                }
                self.pressed_link = None;
            }
            self.selection_pointer = event.position;
            self.select(SelectionAction::Drag, event.position, 0, cx);
        } else if hovered && !event.modifiers.shift {
            self.mouse(
                MouseAction::Move,
                event.pressed_button.map_or(0, mouse_button),
                event.modifiers,
                event.pressed_button.is_some(),
                event.position,
            );
        }
    }

    fn clicked_link(
        &self,
        event: &MouseUpEvent,
        link: &Link,
        origin: Point<Pixels>,
        cx: &App,
    ) -> bool {
        (event.position - origin).magnitude() <= 2.
            && link_modifier(event.modifiers, cx)
            && self.link_at(event.position) == Some(link)
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.button == MouseButton::Left
            && let Some((link, press)) = self.deferred_file_press.take()
        {
            if self.clicked_link(event, &link, press.position, cx) {
                Self::open_link(&link.target, cx);
                return;
            }
            self.report_mouse_press(&press);
        }
        if event.button == MouseButton::Left && self.dragging_selection {
            if let Some((link, origin)) = self.pressed_link.take()
                && self.clicked_link(event, &link, origin, cx)
                && !self.reports_mouse()
            {
                Self::open_link(&link.target, cx);
            }
            self.end_mouse_selection(cx);
            return;
        }
        let report = match event.button {
            MouseButton::Right => std::mem::take(&mut self.right_mouse_reported),
            _ => !event.modifiers.shift,
        };
        if report {
            self.mouse(
                MouseAction::Release,
                mouse_button(event.button),
                event.modifiers,
                false,
                event.position,
            );
        }
    }

    fn end_mouse_selection(&mut self, cx: &mut Context<Self>) {
        self.pressed_link = None;
        self.deferred_file_press = None;
        if self.dragging_selection {
            self.dragging_selection = false;
            self.selection_task = None;
            self.select(SelectionAction::Release, self.selection_pointer, 0, cx);
        }
    }

    fn scrollbar_thumb(&self, track: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
        let max = self.frame.scroll_maximum();
        if max == 0 || track.size.height <= px(0.) {
            return None;
        }
        let height = (track.size.height
            * (self.frame.scroll_visible as f32 / self.frame.scroll_total as f32))
            .clamp(px(16.).min(track.size.height), track.size.height);
        let offset = (track.size.height - height) * (self.frame.scroll_offset as f32 / max as f32);
        Some(Bounds::new(
            point(track.left() + px(3.), track.top() + offset),
            size(px(4.), height),
        ))
    }

    fn scroll_to_pointer(
        &mut self,
        position: Pixels,
        track: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(thumb) = self.scrollbar_thumb(track) {
            let travel = track.size.height - thumb.size.height;
            let offset =
                position - track.top() - self.scroll_drag.unwrap_or(thumb.size.height / 2.);
            if travel > px(0.) {
                let row = (offset / travel).clamp(0., 1.) * self.frame.scroll_maximum() as f32;
                self.scroll_to(row.round() as usize, cx);
            }
        }
    }

    fn scroll_to(&mut self, row: usize, cx: &mut Context<Self>) {
        self.pressed_link = None;
        self.forward_deferred_file_press();
        if let Some(emulator) = &mut self.emulator {
            emulator.scroll_to(row);
            self.dirty = true;
            self.show_scrollbar(cx);
        }
    }
}

impl Render for Session {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scrollbar_opacity = self.update_scrollbar_opacity(window, cx);
        let surface = cx.entity();
        let weak = cx.weak_entity();
        let painting = weak.clone();
        let scrollbar = weak.clone();
        let menu_session = weak.clone();
        let active_scrollbar = self.frame.scroll_maximum() != 0;
        let viewport = div()
            .flex_1()
            .w_full()
            .min_h_0()
            .flex()
            .child(
                div()
                    .id("terminal-input")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .ml(px(4.))
                    .mr(px(2.))
                    .track_focus(&self.focus)
                    .key_context("TerminalInput")
                    .role(Role::Terminal)
                    .aria_label(self.label.clone())
                    .cursor_text()
                    .can_drop({
                        let session = weak.clone();
                        move |value, _, cx| {
                            let source = if let Some(drag) = value.downcast_ref::<TreeDrag>() {
                                Some((drag.repo.as_ref(), drag.path.as_path()))
                            } else {
                                value
                                    .downcast_ref::<TabDrag>()
                                    .and_then(|drag| drag.terminal_source(cx))
                            };
                            source.is_some_and(|(repo, path)| {
                                session
                                    .read_with(cx, |this, _| this.accepts_worktree_path(repo, path))
                                    .unwrap_or(false)
                            })
                        }
                    })
                    .drag_over::<TreeDrag>(|style, _, _, cx| {
                        style.bg(cx.theme().accent.opacity(0.15))
                    })
                    .drag_over::<TabDrag>(|style, _, _, cx| {
                        style.bg(cx.theme().accent.opacity(0.15))
                    })
                    .on_drop(cx.listener(Self::drop_tree_path))
                    .on_drop(cx.listener(Self::drop_tab_path))
                    .on_action(cx.listener(|this, _: &CopyTerminal, _, cx| {
                        this.copy_selection(cx);
                    }))
                    .on_action(cx.listener(|this, _: &PasteTerminal, window, cx| {
                        this.paste_clipboard(window, cx);
                    }))
                    .on_key_down(cx.listener(Self::focused_key))
                    .on_any_mouse_down(cx.listener(Self::mouse_down))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
                    .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
                    .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, event, window, cx| {
                            this.pressed_link = None;
                            this.forward_deferred_file_press();
                            this.mouse_up(event, window, cx);
                        }),
                    )
                    .on_mouse_up_out(MouseButton::Right, cx.listener(Self::mouse_up))
                    .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
                    .on_scroll(cx.listener(Self::wheel))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                                let tooltips = surface.update(cx, |this, cx| {
                                    this.layout_grid(bounds, window, cx);
                                    this.link_tooltips(window, cx)
                                });
                                (surface, hitbox, tooltips)
                            },
                            move |bounds, (surface, hitbox, mut tooltips), window, cx| {
                                surface.update(cx, |this, cx| this.paint_grid(bounds, window, cx));
                                if let Some(tooltips) = &mut tooltips {
                                    tooltips.paint(window, cx);
                                }
                                let exit = painting.clone();
                                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                                    if phase.bubble() {
                                        _ = exit.update(cx, |this, cx| {
                                            this.set_link_hover(None, cx);
                                        });
                                    }
                                });
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, window, cx| {
                                        if phase.capture() && !event.dragging() {
                                            _ = painting.update(cx, |this, cx| {
                                                this.end_mouse_selection(cx);
                                            });
                                        } else if phase.bubble() {
                                            _ = painting.update(cx, |this, cx| {
                                                let hovered = hitbox.is_hovered(window);
                                                this.set_link_hover(
                                                    (hovered && !event.dragging())
                                                        .then_some(event.position),
                                                    cx,
                                                );
                                                if this.dragging_selection
                                                    || this.deferred_file_press.is_some()
                                                    || hovered
                                                {
                                                    this.mouse_move(event, hovered, cx);
                                                }
                                            });
                                        }
                                    },
                                );
                            },
                        )
                        .size_full(),
                    )
                    .context_menu(move |menu, _, cx| {
                        let Some(session) = menu_session.upgrade() else {
                            return menu;
                        };
                        Session::context_menu(menu, &session, cx)
                    }),
            )
            .child(
                div()
                    .id("terminal-scrollback")
                    .relative()
                    .w(px(10.))
                    .h_full()
                    .flex_shrink_0()
                    .role(Role::ScrollBar)
                    .aria_orientation(Orientation::Vertical)
                    .aria_label(t!("terminal.history"))
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(self.frame.scroll_maximum() as f64)
                    .aria_numeric_value(self.frame.scroll_offset as f64)
                    .tab_index(if active_scrollbar { 0 } else { -1 })
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        let page = this.geometry.rows as isize;
                        let delta = match event.keystroke.key.as_str() {
                            "up" => -1,
                            "down" => 1,
                            "pageup" => -page,
                            "pagedown" => page,
                            "home" => -(this.frame.scroll_total as isize),
                            "end" => this.frame.scroll_total as isize,
                            _ => return,
                        };
                        this.scroll(delta, cx);
                        cx.stop_propagation();
                    }))
                    .on_scroll(cx.listener(Self::wheel))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| {
                                let thumb = scrollbar
                                    .read_with(cx, |this, _| this.scrollbar_thumb(bounds))
                                    .ok()
                                    .flatten();
                                if scrollbar_opacity > 0.0
                                    && let Some(thumb) = thumb
                                {
                                    let color = if cx.theme().mode == ThemeMode::Dark {
                                        0x666a76
                                    } else {
                                        0xb1b4bf
                                    };
                                    window.paint_quad(
                                        fill(thumb, rgb(color).opacity(scrollbar_opacity))
                                            .corner_radii(px(2.)),
                                    );
                                }

                                // Hovering the scrollbar keeps it visible, and leaving
                                // starts the shared idle hold.
                                let hover = scrollbar.clone();
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, _, cx| {
                                        if !phase.bubble() {
                                            return;
                                        }
                                        let hovered = bounds.contains(&event.position);
                                        _ = hover.update(cx, |this, cx| {
                                            if this.scrollbar_hovered != hovered {
                                                this.scrollbar_hovered = hovered;
                                                this.show_scrollbar(cx);
                                            }
                                        });
                                    },
                                );

                                let click = scrollbar.clone();
                                window.on_mouse_event(
                                    move |event: &MouseDownEvent, phase, _, cx| {
                                        if phase == DispatchPhase::Bubble
                                            && event.button == MouseButton::Left
                                            && scrollbar_opacity > 0.0
                                            && bounds.contains(&event.position)
                                        {
                                            _ = click.update(cx, |this, cx| {
                                                if let Some(thumb) = this.scrollbar_thumb(bounds) {
                                                    this.scroll_drag =
                                                        Some(if thumb.contains(&event.position) {
                                                            event.position.y - thumb.top()
                                                        } else {
                                                            thumb.size.height / 2.
                                                        });
                                                    this.scroll_to_pointer(
                                                        event.position.y,
                                                        bounds,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }
                                    },
                                );
                                let release = scrollbar.clone();
                                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                    if phase.capture() && event.button == MouseButton::Left {
                                        _ = release.update(cx, |this, cx| {
                                            this.scroll_drag = None;
                                            this.scrollbar_hovered =
                                                bounds.contains(&event.position);
                                            this.show_scrollbar(cx);
                                        });
                                    }
                                });
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, _, cx| {
                                        if phase.capture() && !event.dragging() {
                                            _ = scrollbar.update(cx, |this, cx| {
                                                this.scroll_drag = None;
                                                this.scrollbar_hovered =
                                                    bounds.contains(&event.position);
                                                this.show_scrollbar(cx);
                                            });
                                        } else if phase.bubble() && event.dragging() {
                                            _ = scrollbar.update(cx, |this, cx| {
                                                if this.scroll_drag.is_some() {
                                                    this.scroll_to_pointer(
                                                        event.position.y,
                                                        bounds,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }
                                    },
                                );
                            },
                        )
                        .size_full(),
                    ),
            );
        div()
            .id("terminal-screen")
            .relative()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .key_context("Terminal")
            .on_action(move |_: &FindInTerminal, window, cx| {
                if let Some(session) = weak.upgrade() {
                    Self::open_find(&session, window, cx);
                }
            })
            .child(viewport)
            .children(self.find.panel.clone().map(|panel| {
                div()
                    .absolute()
                    .top(px(4.))
                    .left_0()
                    .right_0()
                    .pl(px(8.))
                    .pr(px(14.))
                    .flex()
                    .justify_end()
                    .child(div().w_full().max_w(rems(36.)).child(panel))
            }))
    }
}

impl EntityInputHandler for Session {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf16: Vec<_> = self.marked.encode_utf16().collect();
        let range = range.start.min(utf16.len())..range.end.min(utf16.len());
        *adjusted = Some(range.clone());
        Some(String::from_utf16_lossy(&utf16[range]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.marked_selection.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing()
            .then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        self.marked_selection = 0..0;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.unmark_text(window, cx);
        if !text.is_empty() {
            self.begin_input(cx);
            _ = self.commands.send(Command::Input(text.as_bytes().to_vec()));
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        self.marked.push_str(text);
        let end = text.encode_utf16().count();
        self.marked_selection = selection.unwrap_or(end..end);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, cx);
        } else if self.can_paste() && item.entries().iter().any(clipboard_images::is_image) {
            clipboard_images::show_paste_hint(window, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.ime_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn mouse_button(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 3,
        _ => 0,
    }
}

fn modifier_bits(mods: Modifiers) -> u16 {
    u16::from(mods.shift)
        | (u16::from(mods.control) << 1)
        | (u16::from(mods.alt) << 2)
        | (u16::from(mods.platform) << 3)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{Arc, mpsc},
        time::{Duration, Instant},
    };

    use gpui::{
        AppContext as _, ClipboardItem, Context, Entity, EntityInputHandler as _, FocusHandle,
        Focusable as _, Hsla, InteractiveElement as _, IntoElement, KeyBinding, Keystroke,
        Modifiers, MouseButton, ParentElement as _, Pixels, Render, ScrollDelta, ScrollEvent,
        ScrollSource, Styled, TestAppContext, TestDispatcher, VisualTestContext, Window, div,
        point, px, rgb, size,
    };
    use gpui_component::{ActiveTheme as _, Root};

    use super::{Command, Emulator, Event, Fade, PtySize, Session, path_drop};
    use crate::{
        config::ConfigFile,
        repository::{Repository, Store},
        session::EditorPreviewMode,
        workspace::{NextTab, PreviousTab, Workspace, WorkspaceView},
    };

    #[test]
    fn scrollbar_fade_reaches_both_targets() {
        let start = Instant::now();
        let mut fade = Fade::settled(0., start);

        let (opacity, running) = fade.set_target(1., Duration::from_millis(300), start);
        assert_eq!(opacity, 0.);
        assert!(running);
        let halfway = fade.sample(start + Duration::from_millis(150)).0;
        assert!((halfway - 0.5).abs() < 0.001, "fade in is linear");
        assert_eq!(fade.sample(start + Duration::from_millis(300)), (1., false));

        let (opacity, running) = fade.set_target(
            0.,
            Duration::from_millis(300),
            start + Duration::from_millis(300),
        );
        assert_eq!(opacity, 1.);
        assert!(running);
        let (opacity, running) = fade.sample(start + Duration::from_millis(600));
        assert_eq!(opacity, 0.);
        assert!(!running);
    }

    struct TerminalWithToolbar {
        toolbar: FocusHandle,
        session: Entity<Session>,
    }

    impl Render for TerminalWithToolbar {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .key_context("Terminal")
                .child(
                    div()
                        .id("toolbar")
                        .track_focus(&self.toolbar)
                        .tab_index(0)
                        .child("Toolbar"),
                )
                .child(div().flex_1().min_h_0().child(self.session.clone()))
        }
    }

    #[gpui::test]
    fn terminal_input_keeps_shell_keys_and_toolbar_tab_navigation(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
        });
        let (commands, input) = mpsc::channel();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let session = cx.new(|cx| {
                let mut session = Session::new(
                    crate::session::TerminalTab {
                        number: 1,
                        ..Default::default()
                    },
                    Path::new("."),
                    "shell".into(),
                    None,
                    window,
                    cx,
                );
                session.pending = None;
                session.commands = commands;
                session.emulator = Some(Emulator::new(
                    PtySize {
                        cols: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    session.commands.clone(),
                ));
                session
            });
            let content = cx.new(|cx| TerminalWithToolbar {
                toolbar: cx.focus_handle().tab_stop(true),
                session,
            });
            Root::new(content, window, cx)
        });
        let terminal_focus = cx.update(|window, cx| {
            let content = Root::read(window, cx)
                .view()
                .clone()
                .downcast::<TerminalWithToolbar>()
                .unwrap();
            let content = content.read(cx);
            let terminal_focus = content.session.read(cx).focus.clone();
            content.toolbar.clone().focus(window, cx);
            terminal_focus
        });

        cx.simulate_keystrokes("tab");
        cx.update(|window, _| assert!(terminal_focus.is_focused(window)));
        for (key, expected) in [
            ("tab", &b"\t"[..]),
            ("shift-tab", &b"\x1b[Z"[..]),
            ("ctrl-c", &b"\x03"[..]),
            ("ctrl-space", &b"\x00"[..]),
            ("escape", &b"\x1b"[..]),
            ("ctrl-[", &b"\x1b"[..]),
        ] {
            cx.simulate_keystrokes(key);
            cx.update(|window, _| assert!(terminal_focus.is_focused(window)));
            let mut writes = input.try_iter().filter_map(|command| match command {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            });
            assert_eq!(writes.next().as_deref(), Some(expected), "{key}");
            assert_eq!(writes.next(), None, "{key}");
        }
    }

    #[gpui::test]
    fn terminal_divider_and_active_indicator_follow_theme_and_motion(cx: &mut TestAppContext) {
        use gpui::{linear_color_stop, linear_gradient};
        use gpui_component::ThemeMode;

        use crate::workspace::{Palette, apply_theme};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let repo = Arc::new(Repository::open(&root).unwrap());
        let store = Arc::new(Store::new(temp.path().join("state")).unwrap());
        let config = ConfigFile::load(Some(temp.path().join("config.toml")));
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut view =
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
                view.repository = Some(repo);
                view
            });
            view.update(cx, |view, cx| {
                apply_theme(ThemeMode::Light, cx);
                cx.set_reduce_motion(false);
                view.show_terminal(window, cx);
                view.create_terminal(window, cx);
                for tab in &view.current_terminal().unwrap().tabs {
                    tab.session.update(cx, |session, _| session.pending = None);
                }
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(760.)));

        let paint_indicators = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let toolbar = visual.debug_bounds("terminal-toolbar").unwrap();
            visual.update(|window, cx| {
                let accent = Palette::for_mode(cx.theme().mode).accent;
                let scale = window.scale_factor();
                let mut bars: Vec<_> = window
                    .painted_quads()
                    .iter()
                    .filter_map(|quad| {
                        let color = quad.background.as_solid()?;
                        (color == accent.opacity(color.a)
                            && quad.bounds.size.height.0 == 2. * scale
                            && quad.bounds.bottom().0
                                == ((toolbar.bottom() - px(1.)).as_f32() * scale).round())
                        .then_some((quad.bounds, color.a))
                    })
                    .collect();
                bars.sort_by(|(a, _), (b, _)| a.left().0.total_cmp(&b.left().0));
                bars
            })
        };
        let settled = paint_indicators(visual);
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].1, 1.);
        let select = |visual: &mut VisualTestContext, index| {
            visual.update(|window, cx| {
                workspace.update(cx, |view, cx| {
                    view.select_terminal(index, false, window, cx)
                });
            });
        };
        select(visual, 0);
        paint_indicators(visual);
        visual.executor().advance_clock(Duration::from_millis(75));
        let switching = paint_indicators(visual);
        assert_eq!(switching.len(), 2);
        assert!(switching.iter().all(|(_, alpha)| (0. ..1.).contains(alpha)));
        assert!(switching[1].0.size.width < settled[0].0.size.width);
        visual.executor().advance_clock(Duration::from_millis(75));
        let settled = paint_indicators(visual);
        assert_eq!(settled.len(), 1);
        assert!(switching[0].0.size.width < settled[0].0.size.width);

        let black = Hsla::black();
        let shadow = linear_gradient(
            180.,
            linear_color_stop(black.opacity(0.04), 0.),
            linear_color_stop(black.opacity(0.), 1.),
        );
        let panel_bounds = visual.update(|window, cx| {
            let quads = window.painted_quads();
            let shadow = quads.iter().find(|quad| quad.background == shadow).unwrap();
            let scale = window.scale_factor();
            assert_eq!(shadow.bounds.size.height.0, 3. * scale);
            assert!(shadow.bounds.bottom() < settled[0].0.top());
            let light_border = Palette::for_mode(ThemeMode::Light).border;
            let top_border = quads
                .iter()
                .find(|quad| {
                    quad.border_color == light_border
                        && quad.border_widths.top.0 == scale
                        && quad.bounds.left() == shadow.bounds.left()
                        && quad.bounds.right() == shadow.bounds.right()
                        && quad.bounds.top() + quad.border_widths.top == shadow.bounds.top()
                })
                .expect("the light shadow starts just below the terminal divider");
            apply_theme(ThemeMode::Dark, cx);
            cx.set_reduce_motion(true);
            top_border.bounds
        });
        select(visual, 1);
        assert_eq!(paint_indicators(visual).len(), 1);
        visual.update(|window, cx| {
            let quads = window.painted_quads();
            assert!(quads.iter().all(|quad| quad.background != shadow));
            let divider = Palette::for_mode(ThemeMode::Dark).border;
            let scale = window.scale_factor();
            assert!(quads.iter().any(|quad| {
                quad.border_color == divider
                    && quad.border_widths.top.0 == scale
                    && quad.bounds == panel_bounds
            }));
            workspace.update(cx, |view, cx| {
                view.current_terminal_mut().unwrap().maximized = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
            assert!(!window.painted_quads().iter().any(|quad| {
                quad.border_color == divider
                    && quad.border_widths.top.0 == scale
                    && quad.bounds.size.width == panel_bounds.size.width
            }));
            apply_theme(ThemeMode::Light, cx);
            window.draw(cx).clear(cx);
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .all(|quad| quad.background != shadow)
            );
        });
    }

    #[test]
    fn rapid_vim_terminal_switch_preserves_the_destination_focus() -> anyhow::Result<()> {
        use crate::session::{TerminalSession, TerminalTab, WorktreeSession};

        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let first = Path::new("first.txt");
        let second = Path::new("second.txt");
        fs::write(root.join(first), "one\ntwo\n")?;
        fs::write(root.join(second), "other\n")?;
        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let config_path = temp.path().join("config.toml");
        fs::write(
            &config_path,
            "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
        )?;
        let config = ConfigFile::load(Some(config_path));
        let mut saved = WorktreeSession {
            terminal: Some(TerminalSession {
                open: true,
                active: Some(1),
                tabs: vec![TerminalTab {
                    number: 1,
                    ..Default::default()
                }],
            }),
            ..Default::default()
        };
        saved.tabs.open(first.to_owned(), false);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            view.update(cx, |view, cx| {
                view.apply_repository(repo, saved, None, None, window, cx);
                view.repository_watch_pending = false;
                // Mount the terminal input without launching a shell.
                view.current_terminal().unwrap().tabs[0]
                    .session
                    .update(cx, |session, _| {
                        session.pending = None;
                    });
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(760.)));
        visual.run_until_parked();
        let (editor, editor_focus, terminal_focus, tree_focus) = visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            let view = workspace.read(cx);
            let editor = view.active_file().unwrap().editor.clone();
            let editor_focus = editor.read(cx).focus_handle(cx);
            let terminal_focus = view.current_terminal().unwrap().tabs[0]
                .session
                .read(cx)
                .focus
                .clone();
            (
                editor,
                editor_focus,
                terminal_focus,
                view.tree_focus.clone(),
            )
        });
        assert!(visual.debug_bounds("terminal-toolbar").is_some());

        let switch = |visual: &mut VisualTestContext, key, destination: &FocusHandle| {
            visual.update(|window, cx| {
                assert!(editor_focus.is_focused(window));
                assert!(window.dispatch_keystroke(Keystroke::parse("ctrl-j").unwrap(), cx));
                assert!(terminal_focus.is_focused(window));
                assert!(window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx));
                assert!(destination.is_focused(window));
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                assert!(
                    destination.is_focused(window),
                    "{key} lost focus on the next frame"
                );
            });
        };
        switch(visual, "ctrl-k", &editor_focus);
        visual.simulate_keystrokes("j");
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor_position().line, 1));

        let height = visual.read(|cx| workspace.read(cx).terminals.height);
        visual.simulate_keystrokes("ctrl-up");
        visual.update(|window, cx| {
            assert!(editor_focus.is_focused(window));
            assert_eq!(workspace.read(cx).terminals.height, height + px(10.));
        });
        visual.simulate_keystrokes("ctrl-j ctrl-down");
        visual.update(|window, cx| {
            assert!(terminal_focus.is_focused(window));
            let view = workspace.read(cx);
            assert_eq!(view.terminals.height, height);
            assert_eq!(view.store.terminal_height().unwrap(), Some(height.as_f32()));
        });
        visual.simulate_keystrokes("ctrl-k");
        visual.update(|window, cx| window.draw(cx).clear(cx));

        switch(visual, "ctrl-h", &tree_focus);
        visual.simulate_keystrokes("j");
        visual.update(|_, cx| assert_eq!(workspace.read(cx).tree_keyboard_path, second));
        Ok(())
    }

    #[gpui::test]
    fn docs_shortcut_opens_workspace_terminal_and_restores_worktree_tabs(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let doc_path = Path::new("README.md");
        let snippet = "printf terminal-doc-marker";
        fs::write(
            root.join(doc_path),
            format!("# Commands\n\n```sh\n{snippet}\n```\n"),
        )
        .unwrap();
        let workspace_path = Path::new("guide.md");
        fs::write(root.join(workspace_path), "# Workspace guide\n").unwrap();
        fs::create_dir(root.join("examples")).unwrap();
        let store = Arc::new(Store::new(temp.path().join("state")).unwrap());
        let config_path = temp.path().join("config.toml");
        // Keep the Markdown editor from launching an LSP thread in this deterministic test.
        fs::write(
            &config_path,
            "[terminal]\nrestore_scrollback = true\n[lsp]\nenabled = false\n",
        )
        .unwrap();
        let open_workspace = |cx: &mut TestAppContext, saved: crate::session::WorktreeSession| {
            let repo = Repository::open(&root).unwrap();
            let mut workspace = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                let config = ConfigFile::load(Some(config_path.clone()));
                let page = saved.view.unwrap_or(WorkspaceView::Docs);
                let file = (page == WorkspaceView::Docs).then(|| doc_path.into());
                let view =
                    cx.new(|cx| Workspace::with_config(store.clone(), config, page, window, cx));
                view.update(cx, |view, cx| {
                    view.apply_repository(repo, saved, file, None, window, cx);
                    // Keep native filesystem events out of the deterministic UI scheduler.
                    view.repository_watch_pending = false;
                    view.repository_watch = gpui::Task::ready(());
                    if let Some(panel) = view.current_terminal() {
                        for tab in &panel.tabs {
                            tab.session.update(cx, |session, _| {
                                let (_, events) = session.pending.as_mut().unwrap();
                                // Exercise lazy layout without waking the deterministic UI scheduler from the PTY thread.
                                *events = async_channel::bounded(1).0;
                            });
                        }
                    }
                });
                workspace = Some(view.clone());
                Root::new(view, window, cx)
            });
            visual.simulate_resize(size(px(1000.), px(760.)));
            workspace.unwrap()
        };
        cx.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
            cx.bind_keys([
                KeyBinding::new(
                    "ctrl-1",
                    crate::workspace::SwitchWorkspaceView(WorkspaceView::Docs),
                    None,
                ),
                KeyBinding::new(
                    "ctrl-2",
                    crate::workspace::SwitchWorkspaceView(WorkspaceView::Editor),
                    None,
                ),
            ]);
        });
        let mut initial = crate::session::WorktreeSession::default();
        initial.tabs.open(workspace_path.into(), false);
        initial
            .editor_previews
            .insert(workspace_path.into(), EditorPreviewMode::Full);
        let workspace = open_workspace(cx, initial);
        let mut visual = VisualTestContext::from_window(*cx.windows().last().unwrap(), cx);
        visual.run_until_parked();
        let repo = Repository::open(&root).unwrap();
        visual.simulate_keystrokes("ctrl-shift-m");
        assert!(visual.debug_bounds("terminal-toolbar").is_none());
        let copy = visual
            .debug_bounds("docs-copy-code")
            .expect("document code block is visible");
        visual.simulate_click(copy.center(), Modifiers::none());
        let copied = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied.trim_end(), snippet);

        let (session, commands) = visual.update(|window, cx| {
            window.dispatch_keystroke(Keystroke::parse("ctrl-`").unwrap(), cx);
            workspace.update(cx, |view, cx| {
                assert_eq!(view.view, WorkspaceView::Editor);
                assert_eq!(view.tabs.active(), Some(workspace_path));
                assert!(view.terminal_focused(window, cx));
                let session = view.current_terminal().unwrap().tabs[0].session.clone();
                let (command_tx, commands) = mpsc::channel();
                session.update(cx, |session, _| {
                    session.pending = None;
                    let mut terminal = Emulator::new(
                        PtySize {
                            cols: 80,
                            rows: 24,
                            cell_width: 8,
                            cell_height: 16,
                        },
                        command_tx.clone(),
                    );
                    terminal.write(b"\x1b[?2004hprevious output\r\n");
                    session.commands = command_tx;
                    session.emulator = Some(terminal);
                    #[cfg(unix)]
                    session.last_directory.replace(Some(root.join("examples")));
                });
                (session, commands)
            })
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("ctrl-shift-m");
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_maximized());
            assert!(view.terminal_focused(window, cx));
        });
        visual.simulate_keystrokes("ctrl-shift-m");
        visual.update(|_, cx| assert!(!workspace.read(cx).terminal_maximized()));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("terminal-toolbar").is_some());
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_focused(window, cx));
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-v");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-shift-v");
        let pasted = commands
            .try_iter()
            .find_map(|command| match command {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            String::from_utf8(pasted).unwrap(),
            format!("\x1b[200~{}\x1b[201~", copied.replace("\r\n", "\n")),
        );

        visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                assert!(view.terminal_focused(window, cx));
                view.current_terminal_mut().unwrap().maximized = true;
            });
        });
        visual.simulate_keystrokes("ctrl-1");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("terminal-toolbar").is_none());
        assert!(visual.debug_bounds("docs-copy-code").is_some());
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, Command::Input(_)))
        );
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.view, WorkspaceView::Docs);
            assert!(!view.terminal_focused(window, cx));
            assert_eq!(view.current_terminal().unwrap().tabs[0].session, session);
        });
        visual.simulate_keystrokes("ctrl-2");
        visual.run_until_parked();
        let reader_focus = visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.view, WorkspaceView::Editor);
            assert!(!view.terminal_maximized());
            assert!(view.terminal_open());
            assert_eq!(view.current_terminal().unwrap().tabs[0].session, session);
            let reader = view.active_markdown_preview().unwrap().clone();
            reader.update(cx, |reader, cx| reader.focus_content(window, cx));
            window.focused(cx).unwrap()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                let mut config = view.config.current().clone();
                config.keyboard.vim_mode = true;
                view.commit_settings(config, window, cx).unwrap();
            });
        });
        visual.simulate_keystrokes("ctrl-j");
        visual.update(|window, cx| assert!(workspace.read(cx).terminal_focused(window, cx)));
        visual.simulate_keystrokes("ctrl-k");
        visual.update(|window, cx| {
            assert!(workspace.read(cx).terminal_open());
            assert!(reader_focus.is_focused(window));
        });
        visual.simulate_keystrokes("ctrl-shift-m ctrl-h");
        visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                assert!(view.terminal_maximized());
                assert!(view.tree_focus.is_focused(window));
                view.focus_tree(doc_path.into(), window, cx);
            });
        });
        visual.simulate_keystrokes("ctrl-j");
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_maximized());
            assert!(view.terminal_focused(window, cx));
        });
        visual.simulate_keystrokes("ctrl-h");
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.tree_focus.is_focused(window));
            assert_eq!(view.tree_keyboard_path, doc_path);
        });
        visual.simulate_keystrokes("ctrl-j ctrl-k");
        visual.update(|window, cx| {
            assert!(!workspace.read(cx).terminal_maximized());
            assert!(reader_focus.is_focused(window));
        });
        assert!(
            !commands
                .try_iter()
                .any(|command| matches!(command, Command::Input(_)))
        );
        visual.simulate_keystrokes("ctrl-` ctrl-`");
        visual.update(|window, cx| {
            assert!(!workspace.read(cx).terminal_open());
            assert!(reader_focus.is_focused(window));
        });

        visual.simulate_keystrokes("ctrl-`");
        visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                view.create_terminal(window, cx);
                view.close_active_terminal(window, cx);
                view.create_terminal(window, cx);
                assert_eq!(view.current_terminal().unwrap().tabs[1].number, 3);
                view.switch_view(WorkspaceView::Docs, window, cx);
                view.flush_session(cx).unwrap();
            });
        });
        let mut saved = store.session(&repo).unwrap();
        assert_eq!(saved.view, Some(WorkspaceView::Docs));
        let terminal = saved.terminal.as_ref().unwrap();
        assert!(terminal.open);
        assert_eq!(terminal.active, Some(3));
        assert_eq!(
            terminal
                .tabs
                .iter()
                .map(|tab| tab.number)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(terminal.tabs[0].scrollback.contains("previous output"));
        #[cfg(unix)]
        assert_eq!(
            terminal.tabs[0].directory.as_deref(),
            Some(Path::new("examples"))
        );

        let mut legacy = serde_json::to_value(terminal).unwrap();
        legacy["docs_open"] = true.into();
        saved.terminal = Some(serde_json::from_value(legacy).unwrap());
        let reopened = open_workspace(cx, saved);
        let mut visual = VisualTestContext::from_window(*cx.windows().last().unwrap(), cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("terminal-toolbar").is_none());
        visual.update(|_, cx| {
            let view = reopened.read(cx);
            assert!(!view.terminal_open());
            let panel = view.current_terminal().unwrap();
            assert_eq!(panel.tabs[panel.active].number, 3);
            assert!(
                panel
                    .tabs
                    .iter()
                    .all(|tab| tab.session.read(cx).pending.is_some())
            );
        });
        visual.simulate_keystrokes("ctrl-`");
        visual.update(|window, cx| {
            let view = reopened.read(cx);
            assert_eq!(view.view, WorkspaceView::Editor);
            assert_eq!(view.tabs.active(), Some(workspace_path));
            assert!(view.terminal_focused(window, cx));
            reopened.update(cx, |view, cx| view.flush_session(cx).unwrap());
        });

        let visible = open_workspace(cx, store.session(&repo).unwrap());
        let mut visual = VisualTestContext::from_window(*cx.windows().last().unwrap(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let view = visible.read(cx);
            assert_eq!(view.view, WorkspaceView::Editor);
            assert!(view.terminal_open());
            assert!(!view.terminal_focused(window, cx));
            let panel = view.current_terminal().unwrap();
            assert!(panel.tabs[0].session.read(cx).pending.is_some());
            assert!(panel.tabs[1].session.read(cx).pending.is_none());
        });
        assert!(visual.debug_bounds("terminal-toolbar").is_some());
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn terminal_shortcut_requires_terminal_focus_and_shell_eof_closes_tabs() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir()?;
        let config_path = temp.path().join("config.toml");
        let note = temp.path().join("note.txt");
        let shell = temp.path().join("shell");
        fs::write(&note, "note\n")?;
        fs::write(
            &shell,
            r#"#!/bin/sh
if [ "$1" = -lc ]; then
    exec /bin/sh -c "$2"
fi
printf 'Ready\n'
IFS= read -r line || exit 130
[ "$line" = exit ]
"#,
        )?;
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o755))?;
        fs::write(
            &config_path,
            format!("[terminal]\nshell = {shell:?}\n[lsp]\nenabled = false\n"),
        )?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        let handle = app.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
            Workspace::open_standalone_files(
                store,
                ConfigFile::load(Some(config_path)),
                vec![note],
                None,
                Some(WorkspaceView::Editor),
                true,
                cx,
            )
        })?;
        app.run_until_parked();
        let workspace = app.update_window(handle, |root, _, cx| {
            root.downcast::<Root>()
                .unwrap()
                .read(cx)
                .view()
                .clone()
                .downcast::<Workspace>()
                .unwrap()
        })?;
        let mut visual = VisualTestContext::from_window(handle, &mut app);
        let wait = |visual: &mut VisualTestContext,
                    description: &str,
                    ready: &dyn Fn(&Workspace, &gpui::App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                visual.executor().advance_clock(Duration::from_millis(10));
                visual.run_until_parked();
                if visual.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    ready(workspace.read(cx), cx)
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Timed out waiting for {description}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let shortcut = if cfg!(target_os = "macos") {
            "cmd-shift-t"
        } else {
            "ctrl-shift-t"
        };
        let editor_focus = visual.update(|window, cx| {
            let focus = workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .read(cx)
                .focus_handle(cx);
            focus.focus(window, cx);
            focus
        });
        visual.simulate_keystrokes(shortcut);
        visual.update(|window, cx| {
            assert!(editor_focus.is_focused(window));
            assert!(workspace.read(cx).current_terminal().is_none());
        });
        visual.simulate_keystrokes("ctrl-`");
        let first = visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_focused(window, cx));
            let panel = view.current_terminal().unwrap();
            assert_eq!(panel.tabs.len(), 1);
            panel.tabs[0].session.clone()
        });
        wait(&mut visual, "the first shell to start", &|_, cx| {
            matches!(first.read(cx).status, super::Status::Running)
        });

        visual.update(|window, cx| editor_focus.focus(window, cx));
        visual.simulate_keystrokes(shortcut);
        visual.update(|window, cx| {
            assert!(editor_focus.is_focused(window));
            assert_eq!(workspace.read(cx).current_terminal().unwrap().tabs.len(), 1);
            first.read(cx).focus.clone().focus(window, cx);
        });

        visual.simulate_keystrokes(shortcut);
        let second = visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_focused(window, cx));
            let panel = view.current_terminal().unwrap();
            assert_eq!(panel.tabs.len(), 2);
            assert_eq!(panel.active, 1);
            panel.tabs[1].session.clone()
        });
        wait(&mut visual, "the second shell to start", &|_, cx| {
            matches!(second.read(cx).status, super::Status::Running)
        });
        visual.simulate_keystrokes("ctrl-d");
        wait(
            &mut visual,
            "Ctrl+D to close the second terminal",
            &|view, _| view.current_terminal().unwrap().tabs.len() == 1,
        );
        visual.update(|window, cx| {
            assert!(first.read(cx).focus.is_focused(window));
            assert!(second.read(cx).process.is_none());
        });

        visual.update(|_, cx| {
            first
                .read(cx)
                .commands
                .send(Command::Input(b"exit\n".to_vec()))
        })?;
        wait(
            &mut visual,
            "exit to close the first terminal",
            &|view, _| !view.terminal_open(),
        );
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.current_terminal().unwrap().tabs.is_empty());
            assert!(editor_focus.is_focused(window));
        });
        Ok(())
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn standalone_terminal_starts_at_home_and_ends_with_the_window() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let home = root.join("home");
        let project = root.join("project");
        fs::create_dir(&home)?;
        fs::create_dir(&project)?;
        let note = project.join("note.txt");
        let linked = project.join("linked.txt");
        fs::write(&note, "note\n")?;
        fs::write(&linked, "first line\nsecond line\n")?;
        let config_path = root.join("config.toml");
        fs::write(
            &config_path,
            "[terminal]\nshell = '/bin/sh'\nrestore_scrollback = true\n[lsp]\nenabled = false\n",
        )?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(root.join("state"))?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
        });
        let open = |app: &mut TestAppContext| -> anyhow::Result<_> {
            let handle = app.update(|cx| {
                Workspace::open_standalone_files(
                    store.clone(),
                    config.clone(),
                    vec![note.clone()],
                    None,
                    Some(WorkspaceView::Editor),
                    true,
                    cx,
                )
            })?;
            app.run_until_parked();
            let workspace = app.update_window(handle, |root, _, cx| {
                root.downcast::<Root>()
                    .unwrap()
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .unwrap()
            })?;
            Ok((workspace, VisualTestContext::from_window(handle, app)))
        };
        let wait_for_title = |visual: &mut VisualTestContext,
                              terminal: &Entity<Session>,
                              directory: &Path,
                              process: &str| {
            let expected = Session::title_label(directory, process);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                visual.executor().advance_clock(Duration::from_millis(10));
                visual.run_until_parked();
                let (cwd, title) = visual.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    let session = terminal.read(cx);
                    (session.reported_directory(), session.label.clone())
                });
                if cwd.as_deref() == Some(directory) && title == expected {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Expected {directory:?} and {expected}, got {cwd:?} and {title}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        let (workspace, mut visual) = open(&mut app)?;
        visual.update(|window, cx| {
            workspace.update(cx, |view, _| view.standalone_home = Some(home.clone()));
            assert!(workspace.read(cx).repository.is_none());
            window.draw(cx).clear(cx);
        });
        assert!(visual.debug_bounds("terminal-toolbar").is_none());
        visual.simulate_keystrokes("ctrl-`");
        let first = visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.terminal_focused(window, cx));
            view.current_terminal().unwrap().tabs[0].session.clone()
        });
        wait_for_title(&mut visual, &first, &home, "sh");
        visual.update(|_, cx| assert_eq!(first.read(cx).label.as_ref(), "home · sh"));
        assert!(visual.debug_bounds("terminal-toolbar").is_some());
        visual.update(|_, cx| {
            first
                .read(cx)
                .commands
                .send(Command::Input(b"cd ../project\n".to_vec()))
        })?;
        wait_for_title(&mut visual, &first, &project, "sh");

        visual.simulate_keystrokes("ctrl-`");
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(!view.terminal_open());
            assert!(
                view.active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(first.read(cx).process.is_some());
        });
        visual.simulate_keystrokes("ctrl-`");
        let second = visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                assert_eq!(view.current_terminal().unwrap().tabs[0].session, first);
                view.create_terminal(window, cx);
                view.current_terminal().unwrap().tabs[1].session.clone()
            })
        });
        wait_for_title(&mut visual, &second, &home, "sh");
        visual.update(|_, cx| {
            first
                .read(cx)
                .commands
                .send(Command::Input(b"sleep 30\n".to_vec()))
        })?;
        wait_for_title(&mut visual, &first, &project, "sleep 30");
        visual.update(|_, cx| assert_eq!(first.read(cx).label.as_ref(), "project · sleep 30"));
        visual.update(|_, cx| first.read(cx).commands.send(Command::Input(vec![3])))?;
        wait_for_title(&mut visual, &first, &project, "sh");

        visual.update(|_, cx| {
            first.update(cx, |_, cx| {
                cx.emit(super::SessionEvent::OpenPath {
                    path: "linked.txt".into(),
                    position: Some(lsp_types::Position::new(1, 0)),
                });
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            let file = view.active_file().unwrap();
            assert_eq!(file.path, linked);
            let editor = file.editor.read(cx);
            assert_eq!(editor.cursor(), "first line\n".len());
            assert!(editor.focus_handle(cx).is_focused(window));
        });

        assert!(visual.simulate_close());
        visual.update(|window, cx| {
            assert!(workspace.read(cx).current_terminal().is_none());
            assert!(workspace.read(cx).session.terminal.is_none());
            assert!(first.read(cx).process.is_none());
            assert!(second.read(cx).process.is_none());
            window.remove_window();
        });
        let (reopened, mut visual) = open(&mut app)?;
        visual.update(|window, cx| {
            reopened.update(cx, |view, _| {
                assert!(view.current_terminal().is_none());
                view.standalone_home = None;
            });
            window.draw(cx).clear(cx);
        });
        visual.simulate_keystrokes("ctrl-`");
        let terminal = visual.update(|_, cx| {
            reopened.read(cx).current_terminal().unwrap().tabs[0]
                .session
                .clone()
        });
        wait_for_title(
            &mut visual,
            &terminal,
            &std::env::current_dir()?.canonicalize()?,
            "sh",
        );
        assert!(visual.simulate_close());
        Ok(())
    }

    #[test]
    fn ctrl_tab_cycles_only_the_focused_terminal_tabs() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let first = Path::new("first.txt");
        let second = Path::new("second.txt");
        fs::write(root.join(first), "first\n")?;
        fs::write(root.join(second), "second\n")?;
        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let config = ConfigFile::load(Some(temp.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
            cx.bind_keys([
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
            ]);
        });
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            view.update(cx, |view, cx| {
                view.apply_repository(repo, Default::default(), None, None, window, cx);
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(760.)));
        for path in [first, second] {
            visual.update(|window, cx| {
                workspace.update(cx, |view, cx| {
                    view.open_file(path.to_owned(), false, window, cx);
                });
            });
            visual.run_until_parked();
        }
        let add_terminal = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                workspace.update(cx, |view, cx| {
                    if view.current_terminal().is_some() {
                        view.create_terminal(window, cx);
                    } else {
                        view.show_terminal(window, cx);
                    }
                    let panel = view.current_terminal().unwrap();
                    panel.tabs[panel.active].session.update(cx, |session, _| {
                        let (commands, input) = mpsc::channel();
                        session.pending = None;
                        session.emulator = Some(Emulator::new(
                            PtySize {
                                cols: 80,
                                rows: 24,
                                cell_width: 8,
                                cell_height: 16,
                            },
                            commands.clone(),
                        ));
                        session.commands = commands;
                        input
                    })
                })
            })
        };
        let assert_terminal_focus = |visual: &mut VisualTestContext, expected: usize| {
            visual.update(|window, cx| {
                let view = workspace.read(cx);
                let panel = view.current_terminal().unwrap();
                assert_eq!(panel.active, expected);
                assert!(
                    panel.tabs[expected]
                        .session
                        .read(cx)
                        .focus
                        .is_focused(window)
                );
                assert_eq!(view.tabs.active(), Some(second));
            });
        };

        let single = add_terminal(visual);
        visual.simulate_keystrokes("ctrl-tab ctrl-shift-tab");
        assert_terminal_focus(visual, 0);
        assert!(
            !single
                .try_iter()
                .any(|cmd| matches!(cmd, Command::Input(_)))
        );

        let second_terminal = add_terminal(visual);
        let third_terminal = add_terminal(visual);
        assert_terminal_focus(visual, 2);
        for (keys, expected) in [
            ("ctrl-tab", 0),
            ("ctrl-tab", 1),
            ("ctrl-shift-tab", 0),
            ("ctrl-shift-tab", 2),
        ] {
            visual.simulate_keystrokes(keys);
            assert_terminal_focus(visual, expected);
        }
        visual.simulate_keystrokes("tab shift-tab");
        let writes = third_terminal
            .try_iter()
            .filter_map(|cmd| match cmd {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(writes, [b"\t".to_vec(), b"\x1b[Z".to_vec()]);
        for input in [single, second_terminal] {
            assert!(!input.try_iter().any(|cmd| matches!(cmd, Command::Input(_))));
        }

        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .clone()
                .update(cx, |editor, cx| editor.focus(window, cx));
        });
        for (keys, expected) in [("ctrl-tab", first), ("ctrl-shift-tab", second)] {
            visual.simulate_keystrokes(keys);
            visual.update(|_, cx| {
                let view = workspace.read(cx);
                assert_eq!(view.tabs.active(), Some(expected));
                assert_eq!(view.current_terminal().unwrap().active, 2);
            });
        }
        Ok(())
    }

    fn terminal_fixture<'a>(
        cx: &'a mut TestAppContext,
        output: &str,
    ) -> (
        Entity<Session>,
        mpsc::Receiver<Command>,
        &'a mut VisualTestContext,
    ) {
        let (commands, input) = mpsc::channel();
        let mut terminal = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            gpui_component::init(cx);
            Workspace::bind_terminal_keys(cx);
            let session = cx.new(|cx| {
                let mut session = Session::new(
                    crate::session::TerminalTab {
                        number: 1,
                        ..Default::default()
                    },
                    Path::new("."),
                    "shell".into(),
                    None,
                    window,
                    cx,
                );
                session.pending = None;
                session.commands = commands;
                session.emulator = Some(Emulator::new(
                    PtySize {
                        cols: 2,
                        rows: 1,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    session.commands.clone(),
                ));
                session
            });
            terminal = Some(session.clone());
            Root::new(session, window, cx)
        });
        let terminal = terminal.unwrap();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            terminal.update(cx, |this, cx| {
                this.focus.focus(window, cx);
                this.output(vec![Event::Output(output.as_bytes().to_vec())], cx);
            });
            window.draw(cx).clear(cx);
        });
        (terminal, input, cx)
    }

    #[gpui::test]
    fn terminal_notifies_subscribers_about_theme_switches_without_layout(cx: &mut TestAppContext) {
        use crate::workspace::apply_theme;
        use gpui_component::ThemeMode;

        let (terminal, input, cx) = terminal_fixture(cx, "\x1b[?2031h");
        let next_reply = || {
            input.try_iter().find_map(|command| match command {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            })
        };
        assert!(next_reply().is_none());
        let original = cx.update(|_, cx| cx.theme().mode);
        let switched = if original == ThemeMode::Dark {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        for mode in [switched, original] {
            cx.update(|_, cx| apply_theme(mode, cx));
            let (report, background): (&[u8], &[u8]) = if mode == ThemeMode::Dark {
                (b"\x1b[?997;1n", b"\x1b]11;rgb:1717/1919/1f1f\x1b\\")
            } else {
                (b"\x1b[?997;2n", b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\")
            };
            assert_eq!(next_reply().as_deref(), Some(report));
            cx.update(|_, cx| {
                terminal.update(cx, |session, cx| {
                    session.output(vec![Event::Output(b"\x1b]11;?\x1b\\".to_vec())], cx);
                });
            });
            assert_eq!(next_reply().as_deref(), Some(background));
        }
        assert!(next_reply().is_none());
    }

    #[gpui::test]
    fn fullscreen_terminal_reports_scroll_from_wheels_and_gestures(cx: &mut TestAppContext) {
        let (terminal, input, cx) = terminal_fixture(
            cx,
            "\x1b[?1049h\x1b[?1007l\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h",
        );
        let geometry = cx.update(|_, cx| terminal.read(cx).geometry);
        let position = geometry.origin(1, 1) + point(px(1.), px(1.));
        let input_bytes = || {
            input
                .try_iter()
                .filter_map(|command| match command {
                    Command::Input(bytes) => Some(bytes),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        input_bytes();
        for source in [
            ScrollSource::Pointer,
            ScrollSource::PreciseWheel,
            ScrollSource::Touchpad,
            ScrollSource::TimedTouchpad(123),
            ScrollSource::Touch,
        ] {
            for (rows, report) in [(3., b"\x1b[<64;2;2M"), (-3., b"\x1b[<65;2;2M")] {
                let delta = if source == ScrollSource::Pointer {
                    ScrollDelta::Lines(point(0., rows / 3.))
                } else {
                    ScrollDelta::Pixels(point(px(0.), geometry.cell.height * rows))
                };
                cx.simulate_event(ScrollEvent {
                    position,
                    delta,
                    source,
                    ..Default::default()
                });
                assert_eq!(input_bytes(), vec![report.to_vec(); 3], "{source:?}");
            }
        }
        cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0., 1.)),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        });
        assert!(input_bytes().is_empty());
    }

    #[gpui::test]
    fn worktree_drag_pastes_one_path_into_the_terminal(cx: &mut TestAppContext) {
        use crate::{repository::Entry, workspace::tree_transfer::tree_drag_source};
        use gpui::{div, prelude::*};

        struct TerminalDropView {
            repo: Arc<Repository>,
            entry: Entry,
            session: Entity<Session>,
        }

        impl Render for TerminalDropView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .child(tree_drag_source(
                        div().id("drag-source").w(px(150.)).h_full().child("File"),
                        &self.entry,
                        Some(&self.repo),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.session.clone()),
                    )
            }
        }

        let fixture = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("init")
                .arg(fixture.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let entry = Entry {
            path: "a b-项目.txt".into(),
            directory: false,
            symlink: false,
            ignored: false,
        };
        let path = fixture.path().join(&entry.path);
        fs::write(&path, "file contents").unwrap();
        let repo = Arc::new(Repository::open(fixture.path()).unwrap());
        let expected =
            super::path_drop::local_path(&repo.root.join(&entry.path), None, "bash".as_ref())
                .unwrap();
        let (commands, input) = mpsc::channel();
        let mut terminal = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            gpui_component::init(cx);
            let session = cx.new(|cx| {
                let mut session = Session::new(
                    Default::default(),
                    &repo.root,
                    "bash".into(),
                    None,
                    window,
                    cx,
                );
                session.pending = None;
                session.commands = commands;
                session.emulator = Some(Emulator::new(
                    PtySize {
                        cols: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    session.commands.clone(),
                ));
                session.output(vec![Event::Output(b"\x1b[?2004h".to_vec())], cx);
                session
            });
            terminal = Some(session.clone());
            let view = cx.new(|_| TerminalDropView {
                repo,
                entry,
                session,
            });
            Root::new(view, window, cx)
        });
        let terminal = terminal.unwrap();
        visual.simulate_resize(size(px(720.), px(480.)));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let source = point(px(60.), px(100.));
        let destination = point(px(400.), px(150.));
        let modifiers = Modifiers::none();
        visual.simulate_mouse_move(source, None, modifiers);
        visual.simulate_mouse_down(source, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            source + point(px(20.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.simulate_mouse_move(destination, MouseButton::Left, modifiers);
        visual.simulate_mouse_up(destination, MouseButton::Left, modifiers);
        visual.update(|window, cx| {
            assert!(terminal.read(cx).focus.is_focused(window));
        });
        let writes = input
            .try_iter()
            .filter_map(|command| match command {
                Command::Input(bytes) => Some(String::from_utf8(bytes).unwrap()),
                Command::Resize(_) => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(writes, [format!("\x1b[200~{expected}\x1b[201~")]);
        assert_eq!(fs::read_to_string(path).unwrap(), "file contents");
    }

    #[test]
    fn workspace_tab_drag_pastes_one_path_into_the_terminal() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        anyhow::ensure!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let name = "a b-项目.txt";
        fs::write(root.join(name), "file contents")?;
        fs::write(root.join("other.txt"), "another file")?;
        let repo = Repository::open(&root)?;
        let expected = path_drop::local_path(&repo.root.join(name), None, "bash".as_ref()).unwrap();
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut session = crate::session::WorktreeSession::default();
        session.tabs.open(name.into(), false);
        session.tabs.open("other.txt".into(), false);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            view.update(cx, |view, cx| {
                view.apply_repository(repo, session, None, None, window, cx)
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(760.)));
        let (commands, input) = mpsc::channel();
        let terminal = visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                view.show_terminal(window, cx);
                let terminal = view.current_terminal().unwrap().tabs[0].session.clone();
                terminal.update(cx, |terminal, cx| {
                    terminal.pending = None;
                    terminal.shell = "bash".into();
                    terminal.commands = commands;
                    terminal.emulator = Some(Emulator::new(
                        PtySize {
                            cols: 80,
                            rows: 24,
                            cell_width: 8,
                            cell_height: 16,
                        },
                        terminal.commands.clone(),
                    ));
                    terminal.output(vec![Event::Output(b"\x1b[?2004h".to_vec())], cx);
                });
                terminal
            })
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(visual);
        let source = visual
            .debug_bounds("select-tab:a b-项目.txt")
            .unwrap()
            .center();
        let destination = visual.read(|cx| terminal.read(cx).geometry.bounds.center());
        let modifiers = Modifiers::none();
        visual.simulate_mouse_move(source, None, modifiers);
        visual.simulate_mouse_down(source, MouseButton::Left, modifiers);
        draw(visual);
        visual.simulate_mouse_move(
            source + point(px(20.), px(0.)),
            MouseButton::Left,
            modifiers,
        );
        draw(visual);
        assert!(visual.read(|cx| cx.has_active_drag()));
        visual.simulate_mouse_move(destination, MouseButton::Left, modifiers);
        draw(visual);
        visual.simulate_mouse_up(destination, MouseButton::Left, modifiers);
        visual.update(|window, cx| {
            assert!(terminal.read(cx).focus.is_focused(window));
            assert_eq!(
                workspace.read(cx).tabs.paths(),
                [PathBuf::from(name), PathBuf::from("other.txt")]
            );
        });
        let writes = input
            .try_iter()
            .filter_map(|command| match command {
                Command::Input(bytes) => Some(String::from_utf8(bytes).unwrap()),
                Command::Resize(_) => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(writes, [format!("\x1b[200~{expected}\x1b[201~")]);
        Ok(())
    }

    #[gpui::test]
    fn terminal_ime_follows_a_hidden_tui_cursor(cx: &mut TestAppContext) {
        let (terminal, input, cx) = terminal_fixture(cx, "\x1b[2;5H\x1b[?25l");
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(window.is_window_active());
            terminal.update(cx, |this, cx| {
                assert!(!this.frame.cursor.unwrap().visible);
                let geometry = this.geometry;
                let initial = gpui::Bounds::new(geometry.origin(4, 1), geometry.cell);
                assert_eq!(
                    this.bounds_for_range(0..0, geometry.bounds, window, cx),
                    Some(initial)
                );
                this.replace_and_mark_text_in_range(None, "中文", None, window, cx);
                this.output(
                    vec![Event::Output(
                        b"\x1b[?2026h\x1b[3;7H\x1b[?25l\x1b[?2026l".to_vec(),
                    )],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            terminal.update(cx, |this, cx| {
                assert!(!this.frame.cursor.unwrap().visible);
                let geometry = this.geometry;
                let moved = gpui::Bounds::new(geometry.origin(6, 2), geometry.cell);
                assert_eq!(this.ime_anchor, Some(moved));
                assert_eq!(
                    this.bounds_for_range(2..2, geometry.bounds, window, cx),
                    Some(moved)
                );
                assert_eq!(this.marked_text_range(window, cx), Some(0..2));
                this.replace_text_in_range(None, "中文", window, cx);
                assert_eq!(this.marked_text_range(window, cx), None);
            });
        });
        let writes: Vec<_> = input
            .try_iter()
            .filter_map(|command| match command {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            })
            .collect();
        assert_eq!(writes, ["中文".as_bytes()]);
    }

    #[gpui::test]
    fn terminal_clipboard_shortcuts_preserve_shell_keys_and_copy_unicode(cx: &mut TestAppContext) {
        use gpui::{Image, ImageFormat};
        use gpui_component::WindowExt as _;

        let (terminal, input, cx) = terminal_fixture(cx, "中e\u{301}字\r\nnext");
        let geometry = cx.update(|_, cx| terminal.read(cx).geometry);
        let start = geometry.origin(0, 0) + point(px(1.), px(1.));
        let end = geometry.origin(3, 1) + point(geometry.cell.width - px(1.), px(1.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        let (copy, paste) = if cfg!(target_os = "macos") {
            ("cmd-c", "cmd-v")
        } else {
            ("ctrl-shift-c", "ctrl-shift-v")
        };
        let selected = "中e\u{301}字\nnext";
        cx.simulate_keystrokes(copy);
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(selected)
            );
            assert_eq!(
                terminal.read(cx).selection_text().as_deref(),
                Some(selected)
            );
        });
        let writes = || {
            input
                .try_iter()
                .filter_map(|command| match command {
                    Command::Input(bytes) => Some(bytes),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(writes().is_empty());
        cx.simulate_keystrokes("ctrl-c ctrl-v insert");
        assert_eq!(
            writes(),
            [b"\x03".to_vec(), b"\x16".to_vec(), b"\x1b[2~".to_vec()]
        );
        cx.simulate_keystrokes(copy);
        assert!(
            writes().is_empty(),
            "copy with no selection cannot interrupt the shell"
        );

        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("中\r\nsecond".into())));
        cx.simulate_keystrokes(paste);
        assert_eq!(writes(), ["中\rsecond".as_bytes().to_vec()]);
        cx.update(|_, cx| {
            terminal.update(cx, |this, cx| {
                this.output(vec![Event::Output(b"\x1b[?2004h".to_vec())], cx)
            });
        });
        cx.simulate_keystrokes("shift-insert");
        assert_eq!(
            writes(),
            ["\x1b[200~中\nsecond\x1b[201~".as_bytes().to_vec()]
        );
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(String::new())));
        cx.simulate_keystrokes("shift-insert");
        assert!(writes().is_empty());

        cx.update(|_, cx| {
            let image = Image::from_bytes(ImageFormat::Png, b"\x89PNG\r\n\x1a\n".to_vec());
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
        });
        cx.simulate_keystrokes(paste);
        assert!(writes().is_empty());
        cx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    }

    #[gpui::test]
    fn terminal_find_searches_scrollback_and_keeps_input_local(cx: &mut TestAppContext) {
        let output = format!("MATCH 中\r\n{}match 中", "filler\r\n".repeat(100));
        let (terminal, input, cx) = terminal_fixture(cx, &output);
        let find = if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-shift-f"
        };
        let paste = if cfg!(any(target_os = "linux", target_os = "windows")) {
            "shift-insert"
        } else if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        let active_row = |this: &Session| {
            this.frame.rows.iter().enumerate().find_map(|(row, cells)| {
                let mut highlights = vec![0; cells.len()];
                this.find
                    .matches
                    .highlight_row(&this.frame, row, &mut highlights);
                (highlights.get(..8) == Some(&[2; 8])).then_some(row)
            })
        };
        cx.simulate_keystrokes("ctrl-f");
        assert!(
            input
                .try_iter()
                .any(|command| matches!(command, Command::Input(bytes) if bytes == b"\x06"))
        );
        cx.simulate_keystrokes(find);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let panel = terminal.read(cx).find.panel.as_ref().unwrap().read(cx);
            assert!(panel.is_open() && panel.focus_handle(cx).is_focused(window));
            cx.write_to_clipboard(ClipboardItem::new_string("match 中".to_owned()));
        });
        assert!(cx.debug_bounds("find-bar").is_some());
        cx.simulate_keystrokes(paste);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let this = terminal.read(cx);
            assert!(active_row(this).is_some());
            assert_eq!(this.frame.scroll_offset, this.frame.scroll_maximum());
        });
        cx.simulate_keystrokes("shift-enter");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let this = terminal.read(cx);
            assert_eq!(this.frame.scroll_offset, 0);
            assert_eq!(active_row(this), Some(0));
            assert!(this.selection_text().is_none());
        });
        cx.update(|_, cx| {
            terminal.update(cx, |this, cx| {
                this.output(vec![Event::Output("\r\nmatch 中".as_bytes().to_vec())], cx);
            });
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter enter");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let this = terminal.read(cx);
            assert_eq!(active_row(this), Some(this.frame.rows.len() - 1));
            assert_eq!(this.frame.scroll_offset, this.frame.scroll_maximum());
        });
        cx.simulate_keystrokes(find);
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let this = terminal.read(cx);
            assert!(this.focus.is_focused(window));
            assert!(!this.find.panel.as_ref().unwrap().read(cx).is_open());
            assert!(active_row(this).is_none());
        });
        assert!(cx.debug_bounds("find-bar").is_none());
        assert!(
            !input
                .try_iter()
                .any(|command| matches!(command, Command::Input(_)))
        );
    }

    #[gpui::test]
    fn terminal_find_floats_and_supports_match_options(cx: &mut TestAppContext) {
        let (terminal, commands, cx) = terminal_fixture(cx, "foo FoO foobar 123");
        cx.simulate_resize(size(px(720.), px(360.)));
        let geometry = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            terminal.read(cx).geometry
        });
        while commands.try_recv().is_ok() {}
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-shift-f"
        });
        let set_query = |cx: &mut VisualTestContext, query: &str| {
            cx.update(|window, cx| {
                let panel = terminal.read(cx).find.panel.clone().unwrap();
                panel.update(cx, |panel, cx| panel.open_with_query(query, window, cx));
            });
        };
        let highlights = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let this = terminal.read(cx);
                assert_eq!(this.geometry, geometry);
                let mut highlights = [0; 18];
                this.find
                    .matches
                    .highlight_row(&this.frame, 0, &mut highlights);
                highlights
            })
        };
        let toggle = |cx: &mut VisualTestContext, id| {
            let button = cx.debug_bounds(id).expect("visible search option");
            cx.simulate_click(button.center(), Modifiers::none());
        };
        set_query(cx, "foo");
        assert_eq!(
            highlights(cx),
            [2, 2, 2, 0, 1, 1, 1, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0]
        );
        let bar = cx.debug_bounds("find-bar").unwrap();
        let right = geometry.bounds.origin.x + geometry.bounds.size.width;
        let bar_right = bar.origin.x + bar.size.width;
        assert!(bar_right <= right && right - bar_right < px(12.));
        assert!((px(0.)..px(8.)).contains(&(bar.origin.y - geometry.bounds.origin.y)));
        assert!(bar.size.height < px(36.) && bar.size.width < geometry.bounds.size.width);
        assert!(cx.debug_bounds("find-query-field").unwrap().size.width > px(400.));

        toggle(cx, "find-case");
        assert_eq!(&highlights(cx)[4..7], &[0; 3]);
        toggle(cx, "find-whole-word");
        assert_eq!(&highlights(cx)[8..11], &[0; 3]);
        toggle(cx, "find-regex");
        set_query(cx, "[0-9]+");
        assert_eq!(&highlights(cx)[15..18], &[2; 3]);
        set_query(cx, "[");
        assert_eq!(highlights(cx), [0; 18]);
        cx.simulate_keystrokes("escape");
        assert_eq!(highlights(cx), [0; 18]);
        assert!(cx.debug_bounds("find-bar").is_none());
        assert!(
            commands.try_recv().is_err(),
            "opening and closing Find must leave the PTY size and input unchanged"
        );
    }

    #[gpui::test]
    fn terminal_link_click_drag_and_context_menu_respect_mouse_reporting(cx: &mut TestAppContext) {
        let app = cx.clone();
        let url = "https://target.test/real";
        let (terminal, input, cx) = terminal_fixture(
            cx,
            &format!("\x1b]8;;{url}\x1b\\link label\x1b]8;;\x1b\\\r\nsrc/sample.txt:2"),
        );
        let (geometry, primary, focus) = cx.update(|_, cx| {
            let terminal = terminal.read(cx);
            (
                terminal.geometry,
                Modifiers::secondary_key(cx),
                terminal.focus.clone(),
            )
        });
        let first = geometry.origin(0, 0) + point(px(1.), px(1.));
        let last = geometry.origin(9, 0) + point(geometry.cell.width - px(1.), px(1.));
        let inline_file = geometry.origin(0, 1) + point(px(1.), px(1.));
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };

        cx.simulate_mouse_move(first, None, Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                window
                    .painted_underlines()
                    .iter()
                    .any(|underline| underline.color == cx.theme().link)
            );
        });
        cx.simulate_click(first, Modifiers::none());
        assert!(app.opened_url().is_none());
        cx.simulate_mouse_down(first, MouseButton::Left, primary);
        cx.simulate_mouse_move(last, MouseButton::Left, primary);
        cx.simulate_mouse_up(last, MouseButton::Left, primary);
        assert!(app.opened_url().is_none(), "a modified drag selects text");
        cx.update(|_, cx| {
            assert_eq!(
                terminal.read(cx).selection_text().as_deref(),
                Some("link label")
            )
        });

        cx.simulate_mouse_down(first, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(first, MouseButton::Right, Modifiers::none());
        cx.update(|window, _| assert!(!focus.is_focused(window)));
        cx.simulate_keystrokes("down enter");
        cx.update(|window, cx| {
            assert!(focus.is_focused(window));
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("link label")
            );
        });

        cx.simulate_mouse_down(first, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(first, MouseButton::Right, Modifiers::none());
        cx.simulate_keystrokes("up enter");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(url)
            )
        });

        cx.update(|_, cx| {
            terminal.update(cx, |this, cx| {
                this.output(vec![Event::Output(b"\x1b[?1000h\x1b[?1006h".to_vec())], cx)
            });
        });
        cx.simulate_click(first, primary);
        assert!(app.opened_url().is_none());
        cx.simulate_click(inline_file, primary);
        cx.simulate_mouse_down(first, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(first, MouseButton::Right, Modifiers::none());
        cx.update(|window, _| assert!(focus.is_focused(window)));
        let writes: Vec<_> = input
            .try_iter()
            .filter_map(|command| match command {
                Command::Input(bytes) => Some(bytes),
                _ => None,
            })
            .collect();
        let modifier = if primary.control { 16 } else { 0 };
        assert_eq!(
            writes,
            [
                format!("\x1b[<{modifier};1;1M").into_bytes(),
                format!("\x1b[<{modifier};1;1m").into_bytes(),
                format!("\x1b[<{modifier};1;2M").into_bytes(),
                format!("\x1b[<{modifier};1;2m").into_bytes(),
                b"\x1b[<2;1;1M".to_vec(),
                b"\x1b[<2;1;1m".to_vec(),
            ]
        );

        cx.simulate_mouse_down(first, MouseButton::Left, shift);
        cx.simulate_mouse_move(last, MouseButton::Left, shift);
        cx.simulate_mouse_up(last, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_down(first, MouseButton::Right, shift);
        cx.simulate_mouse_up(first, MouseButton::Right, Modifiers::none());
        cx.update(|window, _| assert!(!focus.is_focused(window)));
        cx.simulate_keystrokes("down down enter");
        assert!(matches!(input.try_recv(), Ok(Command::Input(bytes)) if bytes == url.as_bytes()));
        assert!(input.try_recv().is_err());
        cx.update(|window, _| assert!(focus.is_focused(window)));

        cx.update(|_, cx| {
            terminal.update(cx, |this, cx| {
                this.output(vec![Event::Output(b"\x1b[?1000l".to_vec())], cx)
            });
        });
        cx.simulate_click(first, primary);
        assert_eq!(app.opened_url().as_deref(), Some(url));
    }

    #[gpui::test]
    fn fullscreen_terminal_underlines_file_links_with_the_link_modifier(cx: &mut TestAppContext) {
        let (terminal, _, cx) = terminal_fixture(
            cx,
            "\x1b[?1049h\x1b[?1000h\x1b[?1006hsrc/sample.txt:2\r\nhttps://example.test",
        );
        let (file, web, primary) = cx.update(|_, cx| {
            let geometry = terminal.read(cx).geometry;
            let inset = point(px(1.), px(1.));
            (
                geometry.origin(0, 0) + inset,
                geometry.origin(0, 1) + inset,
                Modifiers::secondary_key(cx),
            )
        });
        let underlined = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.painted_underlines().iter().any(|underline| {
                    underline.color == cx.theme().link
                        && underline.bounds.size.height == px(1.).scale(window.scale_factor())
                })
            })
        };

        cx.simulate_mouse_move(file, None, Modifiers::none());
        assert!(!underlined(cx));
        cx.simulate_modifiers_change(primary);
        assert!(underlined(cx));
        cx.simulate_modifiers_change(Modifiers::none());
        assert!(!underlined(cx));
        cx.simulate_mouse_move(web, None, primary);
        assert!(!underlined(cx));
        cx.simulate_mouse_move(file, None, primary);
        assert!(underlined(cx));
    }

    #[test]
    fn terminal_file_links_open_and_position_the_workspace_editor() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let path = Path::new("src/sample.txt");
        let directory = root.join("src");
        fs::create_dir(&directory)?;
        for name in ["nested", "plain", "linked"] {
            fs::create_dir(directory.join(name))?;
            fs::write(directory.join(name).join("child.txt"), "child")?;
        }
        let source = "first\n😀中target\nlast\n";
        fs::write(root.join(path), source)?;
        fs::write(root.join("sample.txt"), "file in the repository root\n")?;
        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let config = ConfigFile::load(Some(temp.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            view.update(cx, |view, cx| {
                view.apply_repository(repo, Default::default(), None, None, window, cx);
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(760.)));
        let (commands, input) = mpsc::channel();
        let terminal = visual.update(|window, cx| {
            workspace.update(cx, |view, cx| {
                view.show_terminal(window, cx);
                let panel = view.current_terminal_mut().unwrap();
                panel.maximized = true;
                let terminal = panel.tabs[0].session.clone();
                terminal.update(cx, |session, _| {
                    session.pending = None;
                    session.commands = commands;
                    session.emulator = Some(Emulator::new(
                        PtySize {
                            cols: 80,
                            rows: 24,
                            cell_width: 8,
                            cell_height: 16,
                        },
                        session.commands.clone(),
                    ));
                });
                terminal
            })
        });
        let (first, primary) = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            terminal.update(cx, |session, cx| {
                session.output(
                    vec![Event::Output(
                        "\x1b[?1049hsample.txt:2-3、当前文件\r\n`../src/sample.txt:2:3`"
                            .as_bytes()
                            .to_vec(),
                    )],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            (
                terminal.read(cx).geometry.origin(0, 0) + point(px(1.), px(1.)),
                Modifiers::secondary_key(cx),
            )
        });
        visual.simulate_click(first, Modifiers::none());
        assert!(visual.update(|_, cx| workspace.read(cx).terminal_maximized()));
        let status = visual.debug_bounds("workspace-status").unwrap();
        assert!(first.y < status.top());
        let toggle = visual.debug_bounds("status-vim-toggle").unwrap();
        assert!(status.contains(&toggle.center()));
        visual.simulate_click(toggle.center(), Modifiers::none());
        visual.update(|window, cx| {
            let view = workspace.read(cx);
            assert!(view.config.current().keyboard.vim_mode);
            assert!(view.terminal_focused(window, cx));
        });

        // Change directories after the links are painted. The click should use the live cwd.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let _commands = {
            let (commands, input) = mpsc::channel();
            let (output, _events) = async_channel::unbounded();
            let process = super::Process::start_local(
                "/bin/sh".into(),
                &root,
                None,
                visual.update(|_, cx| terminal.read(cx).geometry.size()),
                input,
                output,
            )?;
            commands.send(Command::Input(b"cd src\n".to_vec()))?;
            let directory = directory.canonicalize()?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while process.working_directory().as_deref() != Some(&directory) {
                anyhow::ensure!(Instant::now() < deadline, "Terminal did not enter src");
                std::thread::sleep(Duration::from_millis(10));
            }
            visual
                .update(|_, cx| terminal.update(cx, |session, _| session.process = Some(process)));
            (commands, _events)
        };
        #[cfg(windows)]
        visual.update(|_, cx| {
            let directory = url::Url::from_directory_path(&directory).unwrap();
            terminal.update(cx, |session, cx| {
                session.output(
                    vec![Event::Output(
                        format!("\x1b]7;{directory}\x07").into_bytes(),
                    )],
                    cx,
                );
            });
        });

        let next_cell = visual.update(|window, cx| {
            terminal.update(cx, |session, cx| {
                session.output(
                    vec![Event::Output(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h".to_vec())],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            first + point(terminal.read(cx).geometry.cell.width, px(0.))
        });
        let mouse_input = || {
            input
                .try_iter()
                .filter_map(|command| match command {
                    Command::Input(bytes) => Some(String::from_utf8(bytes).unwrap()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let modifier = if primary.control { 16 } else { 0 };

        visual.simulate_click(first, Modifiers::none());
        assert_eq!(mouse_input(), ["\x1b[<0;1;1M", "\x1b[<0;1;1m"]);
        visual.simulate_mouse_down(first, MouseButton::Left, primary);
        visual.simulate_mouse_move(next_cell, MouseButton::Left, primary);
        visual.simulate_mouse_up(next_cell, MouseButton::Left, primary);
        assert_eq!(
            mouse_input(),
            [
                format!("\x1b[<{modifier};1;1M"),
                format!("\x1b[<{};2;1M", modifier + 32),
                format!("\x1b[<{modifier};2;1m"),
            ],
        );
        visual.simulate_mouse_down(first, MouseButton::Left, primary);
        visual.simulate_mouse_up(first, MouseButton::Left, Modifiers::none());
        assert_eq!(
            mouse_input(),
            [format!("\x1b[<{modifier};1;1M"), "\x1b[<0;1;1m".into()],
        );
        assert!(visual.update(|_, cx| workspace.read(cx).terminal_maximized()));

        visual.simulate_click(first, primary);
        visual.run_until_parked();
        assert!(mouse_input().is_empty());
        let second = visual.update(|window, cx| {
            terminal.update(cx, |session, cx| {
                session.output(vec![Event::Output(b"\x1b[?1000l\x1b[?1002l".to_vec())], cx);
            });
            window.draw(cx).clear(cx);
            let view = workspace.read(cx);
            assert!(!view.terminal_maximized());
            assert_eq!(view.tabs.active(), Some(path));
            assert!(!view.tabs.is_preview(path));
            let editor = view.files[path].editor.read(cx);
            assert_eq!(editor.cursor(), source.find('😀').unwrap());
            assert!(editor.focus_handle(cx).is_focused(window));
            terminal.read(cx).geometry.origin(1, 1) + point(px(1.), px(1.))
        });

        visual.simulate_mouse_down(second, MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(second, MouseButton::Right, Modifiers::none());
        visual.simulate_keystrokes("up up enter");
        visual.run_until_parked();
        visual.update(|window, cx| {
            let editor = workspace.read(cx).files[path].editor.read(cx);
            assert_eq!(editor.cursor(), source.find("target").unwrap());
            assert!(editor.focus_handle(cx).is_focused(window));
        });

        let mut uri = url::Url::from_file_path(root.join(path)).unwrap();
        for (fragment, line_start) in [("L3-L4", "last"), ("L1", "first")] {
            uri.set_fragment(Some(fragment));
            let click = visual.update(|window, cx| {
                terminal.update(cx, |session, cx| {
                    session.output(
                        vec![Event::Output(
                            format!("\x1b[H\x1b[2J\x1b]8;;{uri}\x1b\\source\x1b]8;;\x1b\\")
                                .into_bytes(),
                        )],
                        cx,
                    );
                });
                window.draw(cx).clear(cx);
                terminal.read(cx).geometry.origin(0, 0) + point(px(1.), px(1.))
            });
            visual.simulate_click(click, primary);
            visual.run_until_parked();
            visual.update(|window, cx| {
                let view = workspace.read(cx);
                assert_eq!(view.tabs.active(), Some(path));
                let editor = view.files[path].editor.read(cx);
                assert_eq!(editor.cursor(), source.find(line_start).unwrap());
                assert!(editor.focus_handle(cx).is_focused(window));
            });
        }

        let directory_uri = url::Url::from_directory_path(directory.join("linked")).unwrap();
        let linked = format!("\x1b]8;;{directory_uri}\x1b\\directory\x1b]8;;\x1b\\");
        for (name, label) in [
            ("nested", "nested/"),
            ("plain", "./plain"),
            ("linked", &linked),
        ] {
            let click = visual.update(|window, cx| {
                workspace.update(cx, |view, _| view.set_file_tree_visible(false));
                terminal.update(cx, |session, cx| {
                    session.output(
                        vec![Event::Output(format!("\x1b[H\x1b[2J{label}").into_bytes())],
                        cx,
                    );
                });
                window.draw(cx).clear(cx);
                terminal.read(cx).geometry.origin(0, 0) + point(px(1.), px(1.))
            });
            visual.simulate_click(click, primary);
            let target = Path::new("src").join(name);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                visual.executor().advance_clock(Duration::from_millis(20));
                visual.run_until_parked();
                if visual.update(|_, cx| workspace.read(cx).tree_keyboard_path == target) {
                    break;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "Directory {name} was not revealed"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            visual.update(|window, cx| {
                let view = workspace.read(cx);
                assert!(view.session.panels.editor_tree);
                assert!(view.tree_focus.is_focused(window));
                assert!(view.expanded.contains(&target));
                assert_eq!(view.tabs.active(), Some(path));
                assert_eq!(view.tabs.paths().len(), 1);
            });
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn offscreen_terminal(
        dimensions: gpui::Size<Pixels>,
        ligatures: bool,
    ) -> anyhow::Result<(
        gpui::HeadlessAppContext,
        gpui::AnyWindowHandle,
        Entity<Session>,
    )> {
        use gpui::{FontFallbacks, HeadlessAppContext};
        #[cfg(target_os = "macos")]
        use gpui_apple::metal_renderer::MetalHeadlessRenderer as HeadlessRenderer;
        use gpui_component::{Theme, ThemeMode};
        #[cfg(target_os = "linux")]
        use gpui_wgpu::WgpuHeadlessRenderer as HeadlessRenderer;

        struct TerminalView {
            session: Entity<Session>,
            font_family: &'static str,
            ligatures: bool,
        }

        impl Render for TerminalView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .bg(rgb(0xffffff))
                    .font_family(self.font_family)
                    .font_features(crate::workspace::code_font_features(self.ligatures))
                    .text_size(px(13.))
                    .child(self.session.clone())
            }
        }

        let text_system = gpui_platform::current_platform(true).text_system();
        let fonts = text_system.all_font_names();
        let font_family = if fonts
            .iter()
            .any(|font| font == "Google Sans Code Nerd Font")
        {
            "Google Sans Code Nerd Font"
        } else {
            "monospace"
        };
        let mut app = HeadlessAppContext::with_platform(
            text_system,
            Arc::new(gpui_kit_assets::AllAssets),
            || Ok(Some(Box::new(HeadlessRenderer::new()?))),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::apply_theme(ThemeMode::Light, cx);
            if fonts.iter().any(|font| font == "HarmonyOS Sans SC") {
                Theme::global_mut(cx).font_fallbacks =
                    Some(FontFallbacks::from_fonts(vec!["HarmonyOS Sans SC".into()]));
            }
        });

        let mut terminal = None;
        let window = app
            .open_window(dimensions, |window, cx| {
                let session = cx.new(|cx| {
                    let mut session = Session::new(
                        crate::session::TerminalTab::default(),
                        Path::new("."),
                        "shell".into(),
                        None,
                        window,
                        cx,
                    );
                    session.pending = None;
                    session.emulator = Some(Emulator::new(
                        PtySize {
                            cols: 2,
                            rows: 1,
                            cell_width: 8,
                            cell_height: 16,
                        },
                        session.commands.clone(),
                    ));
                    session
                });
                terminal = Some(session.clone());
                let view = cx.new(|_| TerminalView {
                    session,
                    font_family,
                    ligatures,
                });
                cx.new(|cx| Root::new(view, window, cx))
            })?
            .into();
        Ok((app, window, terminal.unwrap()))
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires Google Sans Code Nerd Font and HarmonyOS Sans SC"]
    fn terminal_shapes_fullwidth_punctuation_with_and_without_code_ligatures() -> anyhow::Result<()>
    {
        for ligatures in [false, true] {
            let (mut app, window, terminal) =
                offscreen_terminal(size(px(320.), px(120.)), ligatures)?;
            app.simulate_scale_factor_change(window, 2.)?;
            let geometry = app.update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                terminal.update(cx, |terminal, cx| {
                    let text = "\x1b[?25l（中）X\r\n（    X\r\n(     X";
                    terminal.output(vec![Event::Output(text.as_bytes().to_vec())], cx);
                });
                window.draw(cx).clear(cx);
                terminal.read(cx).geometry
            })?;
            let screenshot = app.capture_screenshot(window)?;
            let ink = |start, end, row| {
                let left = geometry.origin(start, row);
                let right = geometry.origin(end, row + 1);
                let device = |value: Pixels| (value.as_f32() * 2.).round() as u32;
                (device(left.x)..device(right.x))
                    .find(|&x| {
                        (device(left.y)..device(right.y)).any(|y| {
                            screenshot.get_pixel(x, y).0[..3]
                                .iter()
                                .all(|&channel| channel < 140)
                        })
                    })
                    .map(|x| x - device(left.x))
                    .expect("expected visible glyph ink")
            };
            let bracket = ink(0, 2, 0);
            assert!(
                bracket > 13,
                "fullwidth opening bracket should use its wider form"
            );
            assert_eq!(bracket, ink(0, 2, 1), "isolated and grouped brackets agree");
            assert!(ink(0, 1, 2) < 9, "ASCII parenthesis stays in one column");
            assert_eq!(ink(6, 7, 0), ink(6, 7, 1));
            assert_eq!(ink(6, 7, 0), ink(6, 7, 2));
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn terminal_find_paints_active_and_passive_highlights() -> anyhow::Result<()> {
        let (mut app, window, terminal) = offscreen_terminal(size(px(720.), px(140.)), false)?;
        app.update(|cx| {
            gpui_component::Theme::global_mut(cx).colors.accent = rgb(0x0000ff).into();
        });
        app.simulate_scale_factor_change(window, 1.)?;
        app.update_window(window, |_, window, cx| {
            Session::open_find(&terminal, window, cx)
        })?;
        app.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            terminal.update(cx, |this, cx| {
                let mut output = String::from("\x1b[?25lA A | A A\x1b[48;2;0;0;0m");
                for row in 1..=5 {
                    use std::fmt::Write as _;
                    write!(output, "\x1b[{row};56H{:18}", "").unwrap();
                }
                this.output(vec![Event::Output(output.into_bytes())], cx);
            });
            let panel = terminal.read(cx).find.panel.clone().unwrap();
            panel.update(cx, |panel, cx| panel.open_with_query("A A", window, cx));
        })?;
        let geometry = app.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            let this = terminal.read(cx);
            let mut highlights = [0; 10];
            this.find
                .matches
                .highlight_row(&this.frame, 0, &mut highlights);
            assert_eq!(highlights, [2, 2, 2, 0, 0, 0, 1, 1, 1, 0]);
            this.geometry
        })?;
        let screenshot = app.capture_screenshot(window)?;
        let red = |column| {
            let point = geometry.origin(column, 0) + point(geometry.cell.width / 2., px(2.));
            screenshot.get_pixel(point.x.as_f32() as u32, point.y.as_f32() as u32)[0]
        };
        let (active, passive, unmarked) = (red(1), red(7), red(9));
        assert!(
            active < passive && passive < unmarked,
            "red channels were {active}, {passive}, {unmarked}"
        );
        let edge = geometry.origin(55, 0).x.as_f32() as u32;
        let light = screenshot.get_pixel(edge - 4, 6)[0];
        let dark = screenshot.get_pixel(edge + 4, 6)[0];
        assert!(
            dark < light && light < 250,
            "blurred edge was {light}, {dark}"
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_underlines_fill_and_align_with_grid_columns() -> anyhow::Result<()> {
        let mut failures = Vec::new();
        for ligatures in [false, true] {
            let (mut app, window, terminal) =
                offscreen_terminal(size(px(335.), px(120.)), ligatures)?;
            app.update(|cx| {
                gpui_component::Theme::global_mut(cx).colors.link = rgb(0x0000ff).into()
            });

            for scale in [1., 1.25, 2.] {
                app.simulate_scale_factor_change(window, scale)?;
                let geometry = app.update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    let geometry = terminal.read(cx).geometry;
                    let start = geometry.cols - 6;
                    terminal.update(cx, |terminal, cx| {
                        terminal.set_link_hover(None, cx);
                        let output = format!(
                            "\x1b[?25l\x1b[2J\x1b[H\x1b[58;2;255;0;0;4mGCC_内联选项 X \x1b[0m\
                             \x1b[3;{}H\x1b]8;;https://example.test\x1b\\\
                             \x1b[58;2;255;0;0;4mhttps://example.test\x1b[0m\x1b]8;;\x1b\\",
                            start + 1,
                        );
                        terminal.output(vec![Event::Output(output.into_bytes())], cx);
                    });
                    window.draw(cx).clear(cx);
                    geometry
                })?;
                let start = usize::from(geometry.cols) - 6;
                let screenshot = app.capture_screenshot(window)?;
                let device = |value: Pixels| (value.as_f32() * scale - 0.5).ceil() as u32;
                let stroke =
                    |image: &image::RgbaImage, row, columns: std::ops::Range<usize>, color| {
                        let left = geometry.origin(columns.start, row);
                        let right = geometry.origin(columns.end, row + 1);
                        let top = device(left.y);
                        (device(left.x)..device(right.x))
                            .map(|x| {
                                (top..device(right.y))
                                    .filter(|&y| {
                                        let pixel = image.get_pixel(x, y);
                                        pixel[color] > 200
                                            && pixel[(color + 1) % 3] < 60
                                            && pixel[(color + 2) % 3] < 60
                                    })
                                    .map(|y| y - top)
                                    .collect::<Vec<_>>()
                            })
                            .collect::<Vec<_>>()
                    };
                let mixed = stroke(&screenshot, 0, 0..15, 0);
                let thickness = scale.round() as usize;
                let expected = mixed
                    .iter()
                    .find(|column| column.len() == thickness)
                    .cloned();
                let gaps = mixed.iter().filter(|column| column.is_empty()).count();
                if gaps != 0 {
                    failures.push(format!(
                        "{scale}x, ligatures={ligatures}: {gaps} gaps in the mixed text"
                    ));
                }
                if expected.is_none()
                    || mixed
                        .iter()
                        .any(|column| !column.is_empty() && Some(column) != expected.as_ref())
                {
                    let mut rows = mixed.into_iter().flatten().collect::<Vec<_>>();
                    rows.sort_unstable();
                    rows.dedup();
                    failures.push(format!(
                        "{scale}x, ligatures={ligatures}: mixed text stroke occupies rows {rows:?}"
                    ));
                }
                assert!(stroke(&screenshot, 0, 15..16, 0).iter().all(Vec::is_empty));

                app.update_window(window, |_, window, cx| {
                    terminal.update(cx, |terminal, cx| {
                        let hover = geometry.origin(start, 2) + point(px(1.), px(1.));
                        assert!(terminal.link_at(hover).is_some());
                        terminal.set_link_hover(Some(hover), cx);
                    });
                    window.draw(cx).clear(cx);
                })?;
                let hovered = app.capture_screenshot(window)?;
                for (row, columns) in [(2, start..usize::from(geometry.cols)), (3, 0..14)] {
                    let blue = stroke(&hovered, row, columns.clone(), 2);
                    let red = stroke(&hovered, row, columns, 0);
                    if blue.iter().any(|column| Some(column) != expected.as_ref())
                        || red.iter().any(|column| !column.is_empty())
                    {
                        failures.push(format!("{scale}x, ligatures={ligatures}: wrapped link row {row} does not share one stroke with the text"));
                    }
                }
                assert!(
                    stroke(&hovered, 2, start - 1..start, 2)
                        .iter()
                        .all(Vec::is_empty)
                );
                assert!(stroke(&hovered, 3, 14..15, 2).iter().all(Vec::is_empty));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }

    #[gpui::test]
    fn fractional_terminal_columns_align_cursor_selection_mouse_and_pty(cx: &mut TestAppContext) {
        struct TerminalView {
            session: Entity<Session>,
            font_size: Pixels,
        }

        impl Render for TerminalView {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(self.font_size)
                    .child(self.session.clone())
            }
        }

        cx.update(gpui_component::init);
        let mut terminal_view = None;
        let (commands, requests) = mpsc::channel();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let session = cx.new(|cx| {
                let mut session = Session::new(
                    crate::session::TerminalTab {
                        number: 1,
                        ..Default::default()
                    },
                    Path::new("."),
                    "shell".into(),
                    None,
                    window,
                    cx,
                );
                session.pending = None;
                session.commands = commands;
                session.emulator = Some(Emulator::new(
                    PtySize {
                        cols: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    session.commands.clone(),
                ));
                session
            });
            let view = cx.new(|_| TerminalView {
                session,
                font_size: px(13.5),
            });
            terminal_view = Some(view.clone());
            Root::new(view, window, cx)
        });
        let terminal_view = terminal_view.unwrap();
        let terminal = cx.update(|_, cx| terminal_view.read(cx).session.clone());
        while requests.try_recv().is_ok() {}
        cx.simulate_scale_factor_change(2.);
        cx.simulate_resize(size(px(694.), px(140.)));
        let geometry = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let terminal = terminal.read(cx);
            assert_eq!(window.scale_factor(), 2.);
            assert!((terminal.geometry.cell.width.as_f32() - 8.1).abs() < 0.001);
            assert_eq!(terminal.geometry.cols, 83);
            assert_eq!(terminal.frame.rows[0].len(), 83);
            terminal.geometry
        });
        let resize = requests
            .try_iter()
            .filter_map(|command| match command {
                Command::Resize(size) => Some(size),
                Command::Input(_) => None,
            })
            .last();
        assert_eq!(resize, Some(geometry.size()));

        cx.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.output(
                    vec![Event::Output(
                        b"\x1b]12;#17da75\x07\x1b[2;70HABC\x1b[2;71H".to_vec(),
                    )],
                    cx,
                );
            });
            window.draw(cx).clear(cx);
            let color: Hsla = rgb(0x17da75).into();
            let left = geometry.bounds.left() + px(70. * 8.1);
            let right = geometry.bounds.left() + px(71. * 8.1);
            let top = geometry.origin(0, 1).y;
            assert!(window.painted_quads().iter().any(|quad| {
                quad.border_color == color
                    && quad.bounds.left() == window.pixel_snap(left).scale(2.)
                    && quad.bounds.right() == window.pixel_snap(right).scale(2.)
                    && quad.bounds.top() == window.pixel_snap(top).scale(2.)
            }));
        });

        let at_column = |column: f32| {
            point(
                geometry.bounds.left() + px(column * 8.1),
                geometry.origin(0, 1).y + geometry.cell.height / 2.,
            )
        };
        let start = at_column(69.25);
        let end = at_column(71.75);
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let terminal = terminal.read(cx);
            assert_eq!(
                terminal.emulator.as_ref().unwrap().copy().as_deref(),
                Some("ABC")
            );
            let row = &terminal.frame.rows[1];
            assert!(row[69..72].iter().all(|(cell, _)| cell.selected));
            assert!(!row[68].0.selected && !row[72].0.selected);
        });

        cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.output(vec![Event::Output(b"\x1b[?1000h\x1b[?1006h".to_vec())], cx);
            });
        });
        for (column, press, release) in [
            (69.99, &b"\x1b[<0;70;2M"[..], &b"\x1b[<0;70;2m"[..]),
            (70.01, &b"\x1b[<0;71;2M"[..], &b"\x1b[<0;71;2m"[..]),
        ] {
            let position = at_column(column);
            cx.simulate_mouse_down(position, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(position, MouseButton::Left, Default::default());
            assert!(matches!(requests.try_recv(), Ok(Command::Input(bytes)) if bytes == press));
            assert!(matches!(requests.try_recv(), Ok(Command::Input(bytes)) if bytes == release));
        }

        let resized = cx.update(|window, cx| {
            terminal_view.update(cx, |view, cx| {
                view.font_size = px(20.);
                cx.notify();
            });
            window.draw(cx).clear(cx);
            let resized = terminal.read(cx).geometry;
            assert!((resized.cell.width.as_f32() - 12.).abs() < 0.001);
            assert!(resized.cols < geometry.cols && resized.rows < geometry.rows);
            resized
        });
        assert!(matches!(requests.try_recv(), Ok(Command::Resize(size)) if size == resized.size()));
    }

    #[gpui::test]
    fn terminal_selection_autoscroll_stops_after_a_missing_mouse_up(cx: &mut TestAppContext) {
        let mut terminal = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            gpui_component::init(cx);
            let session = cx.new(|cx| {
                let mut session = Session::new(
                    crate::session::TerminalTab {
                        number: 1,
                        ..Default::default()
                    },
                    Path::new("."),
                    "shell".into(),
                    None,
                    window,
                    cx,
                );
                session.pending = None;
                let mut emulator = Emulator::new(
                    PtySize {
                        cols: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    session.commands.clone(),
                );
                emulator.write("some terminal output\r\n".repeat(200).as_bytes());
                session.emulator = Some(emulator);
                session
            });
            terminal = Some(session.clone());
            Root::new(session, window, cx)
        });
        let terminal = terminal.unwrap();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = cx.update(|_, cx| terminal.read(cx).geometry.bounds);
        let start = point(bounds.left() + px(8.), bounds.top() + px(24.));
        let edge = point(start.x, bounds.top() - px(16.));
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(edge, MouseButton::Left, Default::default());
        let selected = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let terminal = terminal.read(cx);
            let emulator = terminal.emulator.as_ref().unwrap();
            assert!(terminal.selection_task.is_some() && emulator.selection_autoscroll());
            emulator.copy().filter(|text| !text.is_empty()).unwrap()
        });

        cx.simulate_mouse_move(start, None, Default::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.simulate_mouse_move(edge, MouseButton::Left, Default::default());
        cx.update(|_, cx| {
            let terminal = terminal.read(cx);
            let emulator = terminal.emulator.as_ref().unwrap();
            assert!(!terminal.dragging_selection && terminal.selection_task.is_none());
            assert!(!emulator.selection_autoscroll());
            assert_eq!(emulator.copy().as_deref(), Some(selected.as_str()));
        });
    }
}
