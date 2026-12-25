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
    ClearTerminal, CopyTerminal, FindInTerminal, PasteTerminal,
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

    fn clear_terminal(&mut self, cx: &mut Context<Self>) {
        let live = matches!(self.status, Status::Starting | Status::Running);
        if let Some(emulator) = &mut self.emulator {
            emulator.clear(live);
            self.dirty = true;
            self.find.matches = Default::default();
            self.schedule_find_refresh(cx);
            cx.notify();
        }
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
        if drag.entries.is_empty()
            || !drag
                .entries
                .iter()
                .all(|entry| self.accepts_worktree_path(&drag.repo, &entry.path))
        {
            return;
        }
        let directory = self.reported_directory();
        let mut formatted = Vec::with_capacity(drag.entries.len());
        for entry in &drag.entries {
            let path = if self.ssh.is_some() {
                RepoPath::from_local(&entry.path).ok().and_then(|path| {
                    path_drop::remote_path(&self.root, path.as_str(), directory.as_deref())
                })
            } else {
                path_drop::local_path(
                    &self.root.join(&entry.path),
                    directory.as_deref(),
                    &self.shell,
                )
            };
            let Some(path) = path else {
                toast::error(window, cx, t!("terminal.path_drop_unavailable"));
                return;
            };
            formatted.push(path);
        }
        if !formatted.is_empty() {
            self.focus.focus(window, cx);
            self.paste_text(&formatted.join(" "), cx);
        }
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
                            if let Some(drag) = value.downcast_ref::<TreeDrag>() {
                                return !drag.entries.is_empty()
                                    && session
                                        .read_with(cx, |this, _| {
                                            drag.entries.iter().all(|entry| {
                                                this.accepts_worktree_path(&drag.repo, &entry.path)
                                            })
                                        })
                                        .unwrap_or(false);
                            }
                            let source = value
                                .downcast_ref::<TabDrag>()
                                .and_then(|drag| drag.terminal_source(cx));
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
                    .on_action(cx.listener(|this, _: &ClearTerminal, _, cx| {
                        this.clear_terminal(cx);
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
mod tests;
