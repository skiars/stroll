mod guard;
mod registry;
mod setup;
mod worktree_config;
pub(super) use guard::GuardLevel;
use registry::WindowAttachment;
pub(in crate::workspace) use registry::{LspRegistry, MemoryDomain, RegistryKey};
pub(super) use worktree_config::{WorktreeLanguageState, read_config as read_worktree_lsp};

use rust_i18n::t;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{ButtonCustomVariant, ButtonVariants},
    h_flex,
    popover::Popover,
    progress::ProgressCircle,
    scroll::ScrollableElement as _,
    spinner::Spinner,
    switch::Switch,
    tooltip::{ManagedTooltipExt as _, Tooltip, TooltipRequest},
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::{
    language::{
        BuiltinProject, CommandSource, external, lsp_language_id,
        tools::{Bundle, Installed, Tools},
        worktree::{WorktreeLsp, WorktreeServer},
    },
    lsp::{
        Client, CompletionActivation, EditorLsp, LanguageProcess, LanguageServer, NewlineServer,
        ProcessMemory, RemoteProcess, ServerProgress, SessionState,
    },
    paths,
    symbols::LocalSymbols,
};

use super::{
    OpenFile, Palette, Workspace, action_button, baseline_aligned, compact_icon_button, icon,
    language_for, quiet_button, status_button, toast,
};

const DIAGNOSTIC_SETTLE_DELAY: Duration = Duration::from_millis(300);

pub(super) struct DiagnosticSettler {
    typing_active: bool,
    edited_row: Option<usize>,
    pending: Option<(u64, Vec<lsp_types::Diagnostic>)>,
    settle_task: Task<()>,
    on_flush: Option<Rc<dyn Fn(&mut App)>>,
}

impl Default for DiagnosticSettler {
    fn default() -> Self {
        Self {
            typing_active: false,
            edited_row: None,
            pending: None,
            settle_task: Task::ready(()),
            on_flush: None,
        }
    }
}

impl DiagnosticSettler {
    pub(super) fn set_on_flush(&mut self, handler: impl Fn(&mut App) + 'static) {
        self.on_flush = Some(Rc::new(handler));
    }

    pub(super) fn reset(&mut self) {
        self.typing_active = false;
        self.edited_row = None;
        self.pending = None;
        self.settle_task = Task::ready(());
    }

    pub(super) fn note_edit(
        settler: &Rc<RefCell<Self>>,
        editor: &Entity<gpui_component::input::EditorState>,
        cx: &mut App,
    ) {
        let state = editor.read(cx);
        let row = gpui_component::input::RopeExt::offset_to_point(state.text(), state.cursor()).row;
        let mut guard = settler.borrow_mut();
        guard.typing_active = true;
        guard.edited_row = Some(row);
        let weak_settler = Rc::downgrade(settler);
        let weak_editor = editor.downgrade();
        guard.settle_task = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(DIAGNOSTIC_SETTLE_DELAY)
                .await;
            _ = cx.update(|cx| {
                if let Some((settler, editor)) = weak_settler.upgrade().zip(weak_editor.upgrade()) {
                    Self::flush(&settler, &editor, cx);
                }
            });
        });
    }

    pub(super) fn flush_if_moved_row(
        settler: &Rc<RefCell<Self>>,
        editor: &Entity<gpui_component::input::EditorState>,
        cx: &mut App,
    ) {
        let should_flush = {
            let guard = settler.borrow();
            let Some(edited_row) = guard.edited_row else {
                return;
            };
            let state = editor.read(cx);
            let row =
                gpui_component::input::RopeExt::offset_to_point(state.text(), state.cursor()).row;
            row != edited_row
        };
        if should_flush {
            Self::flush(settler, editor, cx);
        }
    }

    pub(super) fn flush(
        settler: &Rc<RefCell<Self>>,
        editor: &Entity<gpui_component::input::EditorState>,
        cx: &mut App,
    ) {
        let (pending, on_flush) = {
            let mut guard = settler.borrow_mut();
            guard.typing_active = false;
            guard.edited_row = None;
            guard.settle_task = Task::ready(());
            (guard.pending.take(), guard.on_flush.clone())
        };
        let Some((revision, next)) = pending else {
            return;
        };
        let updated = editor.update(cx, |editor, cx| {
            if editor.document_revision() != revision {
                return false;
            }
            let text = editor.text().clone();
            let Some(set) = editor.diagnostics_mut() else {
                return false;
            };
            if set.equals_lsp(&text, &next) {
                return false;
            }
            set.reset(&text);
            set.extend(next);
            editor.invalidate_code_action_indicator();
            cx.notify();
            true
        });
        if updated && let Some(on_flush) = on_flush {
            on_flush(cx);
        }
    }

    fn apply_or_defer(
        settler: &Rc<RefCell<Self>>,
        editor: &mut gpui_component::input::EditorState,
        text: &gpui_component::input::Rope,
        diagnostics: Vec<lsp_types::Diagnostic>,
        cx: &mut Context<gpui_component::input::EditorState>,
    ) {
        let next = crate::lsp::editor_diagnostics(text, diagnostics);
        let revision = editor.document_revision();
        let Some(set) = editor.diagnostics_mut() else {
            return;
        };
        if set.equals_lsp(text, &next) {
            settler.borrow_mut().pending = None;
            return;
        }
        let typing_active = settler.borrow().typing_active;
        if !typing_active || next.is_empty() || set.contains_all_lsp(text, &next) {
            settler.borrow_mut().pending = None;
            set.reset(text);
            set.extend(next);
            editor.invalidate_code_action_indicator();
            cx.notify();
            return;
        }
        let next_lines: HashSet<u32> = next.iter().map(|item| item.range.start.line).collect();
        if set.retain_lines(&next_lines) {
            editor.invalidate_code_action_indicator();
            cx.notify();
        }
        settler.borrow_mut().pending = Some((revision, next));
    }
}

impl Workspace {
    pub(super) fn flush_file_diagnostics(&mut self, path: &Path, cx: &mut App) {
        if let Some(file) = self.files.get(path) {
            DiagnosticSettler::flush(&file.diagnostic_settler, &file.editor, cx);
        }
    }

    pub(super) fn block_pending_completion_acceptance(&self, window: &Window, cx: &mut App) {
        if let Some(file) = self.active_file() {
            let editor = file.editor.read(cx);
            let menu = editor.completion_menu_state();
            if menu.open
                && menu.origin().0 != editor.document_revision()
                && editor.focus_handle(cx).is_focused(window)
            {
                // Let the refresh finish without inserting a stale item or editing the buffer.
                cx.stop_propagation();
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct ServerKey {
    server: ServiceServer,
    root: PathBuf,
    remote: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ServiceServer {
    Builtin(LanguageServer),
    External(Arc<crate::language::external::ExternalLsp>),
    Worktree(WorktreeTarget),
}

#[derive(Clone)]
struct WorktreeTarget(Arc<WorktreeServer>);

impl PartialEq for WorktreeTarget {
    fn eq(&self, other: &Self) -> bool {
        self.0.entry.id == other.0.entry.id && self.0.fingerprint == other.0.fingerprint
    }
}

impl Eq for WorktreeTarget {}

impl Hash for WorktreeTarget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.entry.id.hash(state);
        self.0.fingerprint.hash(state);
    }
}

impl ServerKey {
    #[cfg(test)]
    pub(super) fn is_remote(&self) -> bool {
        self.remote
    }

    pub(super) fn project_path(&self) -> &Path {
        &self.root
    }

    fn server_id(&self) -> &str {
        match &self.server {
            ServiceServer::Builtin(server) => server.id(),
            ServiceServer::External(server) => &server.id,
            ServiceServer::Worktree(server) => &server.0.entry.id,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ServerProject {
    pub(super) key: ServerKey,
    language_id: SharedString,
}

impl ServerProject {
    pub(super) fn newline_server(&self) -> Option<NewlineServer> {
        match self.language_id.as_ref() {
            "c" | "cpp" | "objective-c" | "objective-cpp" => Some(NewlineServer::OnType),
            "rust" => Some(NewlineServer::RustAnalyzer),
            _ => None,
        }
    }

    pub(super) fn with_config(
        repo: &crate::repository::Repository,
        path: &Path,
        config: &WorktreeLsp,
        language: Option<&str>,
    ) -> Option<Self> {
        if path.is_absolute() {
            return Self::for_local_file(path, language);
        }
        if language == Some("text") {
            return None;
        }
        let language = language.map(lsp_language_id);
        if let Some((server, language_id)) = config.select(path, language) {
            let root = if let Some(ssh) = &repo.ssh {
                ssh.call(crate::remote::Request::WorktreeLspRoot(
                    server.roots.clone(),
                    crate::remote::RepoPath::from_local(path).ok()?,
                ))
                .ok()?
            } else {
                server.roots.resolve(&repo.root, path)
            };
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::Worktree(WorktreeTarget(Arc::new(server.clone()))),
                    root,
                    remote: repo.ssh.is_some(),
                },
                language_id: language_id.into(),
            });
        }
        Self::resolve(repo.ssh.as_ref(), &repo.root, path, Some(config), language)
    }

    pub(super) fn for_local_file(path: &Path, language: Option<&str>) -> Option<Self> {
        if language == Some("text") {
            return None;
        }
        let entries = match external::load() {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("Could not load external language servers: {error:#}");
                Vec::new()
            }
        };
        let disabled: HashSet<_> = entries
            .iter()
            .filter(|entry| entry.disabled)
            .map(|entry| entry.id.clone())
            .collect();
        let excluded = LanguageServer::ALL
            .into_iter()
            .filter(|server| disabled.contains(server.id()))
            .collect::<Vec<_>>();
        let language = language.map(lsp_language_id);
        if let Some((server, language_id)) = external::select(entries, path, language, |_| false) {
            let root = server.standalone_project_root(path);
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::External(server.into()),
                    root,
                    remote: false,
                },
                language_id: language_id.into(),
            });
        }
        let project = BuiltinProject::resolve_standalone(path, &excluded, language)?;
        Some(Self {
            key: ServerKey {
                server: ServiceServer::Builtin(project.server),
                root: project.root,
                remote: false,
            },
            language_id: project.language_id.into(),
        })
    }

    pub(super) fn reuse_for_external(&self, path: &Path, language: Option<&str>) -> Option<Self> {
        if language == Some("text") {
            return None;
        }
        let language = language.map(lsp_language_id);
        let name = path.file_name().and_then(|name| name.to_str())?;
        let language_id = match &self.key.server {
            ServiceServer::Builtin(server) => server
                .languages()
                .iter()
                .find(|(suffix, id)| {
                    name.ends_with(suffix) && language.is_none_or(|language| language == *id)
                })
                .map(|(_, id)| *id)?,
            ServiceServer::External(server) => server.language_id(path, language)?.0,
            ServiceServer::Worktree(server) => server.0.entry.language_id(path, language)?.0,
        };
        Some(Self {
            key: self.key.clone(),
            language_id: language_id.to_owned().into(),
        })
    }

    fn resolve(
        ssh: Option<&crate::remote::SshSession>,
        root: &Path,
        path: &Path,
        config: Option<&WorktreeLsp>,
        language: Option<&str>,
    ) -> Option<Self> {
        let entries = match external::load() {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("Could not load external language servers: {error:#}");
                Vec::new()
            }
        };
        Self::resolve_with_local(ssh, root, path, config, language, entries)
    }

    fn resolve_with_local(
        ssh: Option<&crate::remote::SshSession>,
        root: &Path,
        path: &Path,
        config: Option<&WorktreeLsp>,
        language: Option<&str>,
        entries: Vec<external::ExternalLsp>,
    ) -> Option<Self> {
        let disabled: HashSet<_> = entries
            .iter()
            .filter(|entry| entry.disabled)
            .map(|entry| entry.id.clone())
            .collect();
        let excluded = LanguageServer::ALL
            .into_iter()
            .filter(|server| {
                disabled.contains(server.id())
                    || config.is_some_and(|config| config.entry(server.id()).is_some())
            })
            .collect::<Vec<_>>();
        let Some(ssh) = ssh else {
            if let Some((server, language_id)) = external::select(entries, path, language, |id| {
                config.is_some_and(|config| config.entry(id).is_some())
            }) {
                let root = server.project_root(root, path);
                return Some(Self {
                    key: ServerKey {
                        server: ServiceServer::External(server.into()),
                        root,
                        remote: false,
                    },
                    language_id: language_id.into(),
                });
            }
            let project = BuiltinProject::resolve(root, path, &excluded, language)?;
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::Builtin(project.server),
                    root: project.root,
                    remote: false,
                },
                language_id: project.language_id.into(),
            });
        };

        use crate::remote::{
            EXTERNAL_LSP_VERSION, LSP_LANGUAGE_OVERRIDE_VERSION, RemoteLspProject, RepoPath,
            Request,
        };
        let worktree_ids = config
            .into_iter()
            .flat_map(WorktreeLsp::ids)
            .map(str::to_owned)
            .collect();
        let file = RepoPath::from_local(path).ok()?;
        let request = if let Some(language) = language {
            let version = LSP_LANGUAGE_OVERRIDE_VERSION;
            if ssh.call::<u32>(Request::Hello(version)).ok() != Some(version) {
                return None;
            }
            Request::RemoteLspProjectForLanguage(
                file.clone(),
                excluded,
                worktree_ids,
                language.into(),
            )
        } else {
            Request::RemoteLspProject(file.clone(), excluded, worktree_ids)
        };
        let remote_project: Option<RemoteLspProject> = ssh.call(request).ok().flatten();
        if let Some(RemoteLspProject::External {
            server,
            root,
            language_id,
        }) = remote_project
        {
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::External(Arc::from(server)),
                    root,
                    remote: true,
                },
                language_id: language_id.into(),
            });
        }
        if let Some((server, language_id)) = external::select(entries, path, language, |id| {
            config.is_some_and(|config| config.entry(id).is_some())
        }) && ssh.call::<u32>(Request::Hello(EXTERNAL_LSP_VERSION)).ok()
            == Some(EXTERNAL_LSP_VERSION)
            && let Ok(root) = ssh.call(Request::ExternalLspRoot(server.id.clone(), file))
        {
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::External(server.into()),
                    root,
                    remote: true,
                },
                language_id: language_id.into(),
            });
        }
        if let Some(RemoteLspProject::Builtin(project)) = remote_project {
            return Some(Self {
                key: ServerKey {
                    server: ServiceServer::Builtin(project.server),
                    root: project.root,
                    remote: true,
                },
                language_id: project.language_id.into(),
            });
        }
        None
    }
}

pub(super) enum LanguageService {
    Checking {
        _task: Task<()>,
    },
    Setup(setup::Setup),
    Session {
        client: Client,
        restart: bool,
        managed: Option<Installed>,
        _watch: Task<()>,
    },
    Failed(String),
}

impl LanguageService {
    pub(super) fn client(&self) -> Option<&Client> {
        match self {
            Self::Session { client, .. } => Some(client),
            _ => None,
        }
    }
}

pub(super) struct LanguageServicePanel {
    selected: Option<RegistryKey>,
}

struct LanguageServiceTooltip {
    label: String,
    _sample: Option<Task<()>>,
}

impl LanguageServiceTooltip {
    fn request(
        base_label: String,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> TooltipRequest {
        let cached_total = cx
            .try_global::<LspRegistry>()
            .map(LspRegistry::total_used_bytes_all_domains)
            .filter(|&bytes| bytes > 0);
        let initial_label = match cached_total {
            Some(bytes) => format!("{base_label} · {}", super::format_binary_size(bytes)),
            None => base_label.clone(),
        };
        let processes: Vec<(RegistryKey, LanguageProcess)> = cx
            .try_global::<LspRegistry>()
            .map(|registry| {
                registry
                    .entries
                    .iter()
                    .filter_map(|(key, entry)| {
                        let client = entry.service.client()?;
                        if !matches!(client.state(), SessionState::Starting | SessionState::Ready) {
                            return None;
                        }
                        Some((key.clone(), client.memory_process()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let tooltip = cx.new(|cx: &mut Context<Self>| {
            let sample = (!processes.is_empty()).then(|| {
                let sample = cx.background_spawn(async move {
                    processes
                        .into_iter()
                        .filter_map(|(key, process)| {
                            Some((key, (process.clone(), process.sample()?)))
                        })
                        .collect::<HashMap<_, _>>()
                });
                cx.spawn(async move |tooltip, cx| {
                    let samples = sample.await;
                    let total = cx.update(|cx| {
                        let registry = cx.try_global::<LspRegistry>()?;
                        let sum: u64 = registry
                            .entries
                            .keys()
                            .filter_map(|key| {
                                #[cfg(test)]
                                if let Some(mem) = registry.process_memory_overrides.get(key)
                                    && registry.get(key).and_then(|s| s.client()).is_some_and(|c| {
                                        matches!(
                                            c.state(),
                                            SessionState::Starting | SessionState::Ready
                                        )
                                    })
                                {
                                    return Some(mem.bytes);
                                }
                                if let Some((proc, mem)) = samples.get(key)
                                    && let Some(current) =
                                        registry.get(key)?.client()?.memory_process()
                                    && &current == proc
                                {
                                    return Some(mem.bytes);
                                }
                                registry.memory_for(key).map(|m| m.bytes)
                            })
                            .fold(0_u64, u64::saturating_add);
                        (sum > 0).then_some(sum)
                    });
                    if let Some(bytes) = total {
                        let next_label =
                            format!("{base_label} · {}", super::format_binary_size(bytes));
                        _ = tooltip.update(cx, |tooltip, cx| {
                            if tooltip.label != next_label {
                                tooltip.label = next_label;
                                cx.notify();
                            }
                        });
                    }
                })
            });
            Self {
                label: initial_label,
                _sample: sample,
            }
        });
        let view = Tooltip::element(move |_, _| tooltip.clone()).build(window, cx);
        TooltipRequest::new(bounds, move |_, _| view.clone())
    }
}

impl Render for LanguageServiceTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = self.label.clone();
        div()
            .debug_selector({
                let label = label.clone();
                move || format!("language-service-tooltip: {label}")
            })
            .child(label)
    }
}

#[derive(PartialEq, Eq)]
enum ServiceStatus {
    #[cfg(test)]
    Unsupported,
    Disabled,
    Idle,
    NotInstalled,
    Installing,
    InstallFailed,
    Starting,
    StartingSlow,
    Ready,
    Stopping,
    Stopped,
    Failed(String),
}

impl ServiceStatus {
    fn label(&self) -> std::borrow::Cow<'static, str> {
        match self {
            #[cfg(test)]
            Self::Unsupported => t!("lsp.unsupported"),
            Self::Disabled => t!("lsp.disabled"),
            Self::Idle => t!("lsp.idle"),
            Self::NotInstalled => t!("lsp.not_installed"),
            Self::Installing => t!("lsp.installing"),
            Self::InstallFailed => t!("lsp.install_failed"),
            Self::Starting => t!("common.starting"),
            Self::StartingSlow => t!("lsp.starting_slow"),
            Self::Ready => t!("lsp.ready"),
            Self::Stopping => t!("lsp.stopping"),
            Self::Stopped => t!("lsp.stopped"),
            Self::Failed(_) => t!("lsp.failed"),
        }
    }

    fn controls(&self) -> bool {
        #[cfg(test)]
        if matches!(self, Self::Unsupported) {
            return false;
        }
        !matches!(
            self,
            Self::Disabled | Self::NotInstalled | Self::Installing | Self::InstallFailed
        )
    }

    fn pending(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::StartingSlow | Self::Stopping | Self::Installing
        )
    }

    fn signal(&self, working: bool) -> ServiceSignal {
        match self {
            Self::Failed(_) | Self::InstallFailed => ServiceSignal::Failed,
            Self::StartingSlow => ServiceSignal::Slow,
            Self::Ready if working => ServiceSignal::Busy,
            Self::Ready => ServiceSignal::Ready,
            Self::NotInstalled => ServiceSignal::Missing,
            _ if self.pending() => ServiceSignal::Busy,
            _ => ServiceSignal::Inactive,
        }
    }
}

#[derive(Clone, Copy)]
enum ServiceSignal {
    Failed,
    Slow,
    Busy,
    Missing,
    Ready,
    Inactive,
}

impl ServiceSignal {
    const PRIORITY: [Self; 6] = [
        Self::Failed,
        Self::Slow,
        Self::Busy,
        Self::Missing,
        Self::Ready,
        Self::Inactive,
    ];

    fn count_label(self, count: usize) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Failed => t!("lsp.failed_count", count = count),
            Self::Slow => t!("lsp.starting_slow_count", count = count),
            Self::Busy => t!("lsp.busy_count", count = count),
            Self::Missing => t!("lsp.missing_count", count = count),
            Self::Ready => t!("lsp.ready_count", count = count),
            Self::Inactive => t!("lsp.inactive_count", count = count),
        }
    }

    fn style(self, colors: Palette, cx: &App) -> (IconName, Hsla) {
        match self {
            Self::Failed => (IconName::CircleAlert, colors.danger),
            Self::Slow => (IconName::Hourglass, colors.warning),
            Self::Busy => (IconName::Loader, colors.accent),
            Self::Missing => (IconName::Download, colors.warning),
            Self::Ready => (IconName::Check, cx.theme().success),
            Self::Inactive => (IconName::Minus, colors.muted),
        }
    }
}

impl Workspace {
    fn can_start_language_service(&self, key: &ServerKey) -> bool {
        self.lsp.startup_lsp.enabled
            && (!matches!(key.server, ServiceServer::Worktree(_))
                || self.session.worktree_lsp_trusted)
    }

    pub(super) fn start_language_service(&mut self, key: &ServerKey, cx: &mut Context<Self>) {
        if self.can_start_language_service(key) && !self.check_language_tools(key, cx) {
            self.launch_language_service(key, None, cx);
        }
    }

    fn remote_lsp_launch(
        &self,
        key: &ServerKey,
    ) -> anyhow::Result<(crate::remote::SshSession, crate::remote::LspLaunch)> {
        use crate::remote::{LspLaunch, LspTarget};
        let repo = self
            .repository
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing SSH worktree"))?;
        let ssh = repo
            .ssh
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing SSH connection"))?;
        let repository = crate::remote::SshTarget::parse(&repo.root)?.unwrap().path;
        let server = match &key.server {
            ServiceServer::Builtin(server) => LspTarget::Builtin(*server),
            ServiceServer::External(server) => LspTarget::External {
                id: server.id.clone(),
            },
            ServiceServer::Worktree(server) => LspTarget::Worktree {
                id: server.0.entry.id.clone(),
                fingerprint: server.0.fingerprint.clone(),
                snapshot: server.0.remote_snapshot.clone().ok_or_else(|| {
                    anyhow::anyhow!("Missing remote worktree LSP configuration snapshot")
                })?,
            },
        };
        Ok((
            ssh.clone(),
            LspLaunch {
                repository,
                project: key.root.clone(),
                server,
                memory: None,
                managed: None,
            },
        ))
    }

    fn server_launch_options(
        &self,
        key: &ServerKey,
        managed: Option<&Installed>,
    ) -> crate::lsp::ServerOptions {
        let lsp_config_path = std::env::var_os("STROLL_LSP_CONFIG")
            .map(PathBuf::from)
            .or_else(|| crate::language::language_home().map(|root| root.join("lsp.json")));
        self.server_launch_options_with_lsp_config(key, managed, lsp_config_path.as_deref())
    }

    fn server_launch_options_with_lsp_config(
        &self,
        key: &ServerKey,
        managed: Option<&Installed>,
        lsp_config_path: Option<&Path>,
    ) -> crate::lsp::ServerOptions {
        let mut options = match &key.server {
            ServiceServer::Builtin(server) => server.lsp_options(),
            ServiceServer::External(server) => server.server.lsp_options(),
            ServiceServer::Worktree(server) => server.0.entry.server.lsp_options(),
        };
        if managed.is_some_and(|tools| tools.bundle == Bundle::Yaml) {
            // YAML registers its formatter dynamically only after refreshing SchemaStore.
            options.dynamic_formatting = false;
        }
        let builtin = match &key.server {
            ServiceServer::Builtin(server) => Some(*server),
            ServiceServer::Worktree(server) => server.0.builtin,
            ServiceServer::External(_) => None,
        };
        if builtin == Some(LanguageServer::Tombi)
            && !key.remote
            && let Some(notification) =
                crate::config_schema::tombi_schema_notification(self.config.path().ok(), &key.root)
        {
            options.startup_notifications.push(notification);
        }
        if builtin == Some(LanguageServer::Json) {
            options.workspace = Some(crate::config_schema::merge_json_schemas(
                options.workspace.take(),
                lsp_config_path,
            ));
        }
        #[cfg(test)]
        if let Some(delay) = self.lsp.slow_startup_delay_override {
            options.slow_startup_delay = delay;
        }
        options
    }

    pub(super) fn memory_domain(&self) -> MemoryDomain {
        if let Some(ssh) = self.repository.as_ref().and_then(|repo| repo.ssh.as_ref()) {
            MemoryDomain::Remote(ssh.target().host.clone())
        } else {
            MemoryDomain::Local
        }
    }

    pub(super) fn registry_key(&self, key: &ServerKey) -> RegistryKey {
        RegistryKey {
            key: key.clone(),
            domain: if key.remote {
                self.memory_domain()
            } else {
                MemoryDomain::Local
            },
        }
    }

    fn ssh_host_for(&self, key: &ServerKey) -> Option<String> {
        if !key.remote {
            return None;
        }
        self.repository
            .as_ref()
            .and_then(|repo| repo.ssh.as_ref())
            .map(|ssh| ssh.target().host.clone())
    }

    pub(super) fn language_service<'a>(
        &self,
        key: &ServerKey,
        cx: &'a App,
    ) -> Option<&'a LanguageService> {
        cx.try_global::<LspRegistry>()?.get(&self.registry_key(key))
    }

    pub(super) fn has_any_language_service(&self, cx: &App) -> bool {
        self.files
            .values()
            .any(|file| file.server_project.is_some())
            || cx
                .try_global::<LspRegistry>()
                .is_some_and(|registry| !registry.entries.is_empty())
    }

    pub(super) fn is_language_service_active(&self, key: &ServerKey, cx: &App) -> bool {
        matches!(
            self.language_service(key, cx).and_then(LanguageService::client),
            Some(client) if matches!(client.state(), SessionState::Starting | SessionState::Ready)
        )
    }

    pub(super) fn should_auto_start_review_lsp(&self, cx: &App) -> bool {
        if !self.lsp.startup_lsp.enabled {
            return false;
        }
        let Some(registry) = cx.try_global::<LspRegistry>() else {
            return true;
        };
        registry.domain_budget(&self.memory_domain()).level == GuardLevel::Normal
    }

    fn registry_attachment_snapshot(
        &self,
        cx: &Context<Self>,
    ) -> HashMap<RegistryKey, (usize, bool, String, Option<String>)> {
        let active = self.tabs.active();
        let mut by_key: HashMap<RegistryKey, (usize, bool, String, Option<String>)> =
            HashMap::new();
        for (path, file) in &self.files {
            let Some(project) = &file.server_project else {
                continue;
            };
            let rkey = self.registry_key(&project.key);
            let is_active = active.is_some_and(|active_path| active_path == path.as_path());
            let open_doc = usize::from(file.language_server.is_some());
            let entry = by_key.entry(rkey).or_insert_with(|| {
                (
                    0,
                    false,
                    self.language_service_program(&project.key, cx),
                    self.ssh_host_for(&project.key),
                )
            });
            entry.0 += open_doc;
            entry.1 |= is_active;
        }
        by_key
    }

    fn window_attachment(
        &self,
        open_docs: usize,
        has_active_file: bool,
        cx: &Context<Self>,
    ) -> WindowAttachment {
        WindowAttachment {
            workspace: cx.weak_entity(),
            window_handle: self.lsp.lsp_window,
            open_docs,
            has_active_file,
        }
    }

    pub(super) fn sync_lsp_registry(&mut self, cx: &mut Context<Self>) {
        LspRegistry::ensure(cx);
        let ws_id = cx.entity_id();
        let ws = cx.weak_entity();
        let handle = self.lsp.lsp_window;
        let by_key = self.registry_attachment_snapshot(cx);
        cx.update_global::<LspRegistry, _>(|registry, _| {
            registry.sync_workspace_attachments(ws_id, ws, handle, by_key);
        });
    }

    pub(super) fn insert_language_service(
        &mut self,
        key: &ServerKey,
        service: LanguageService,
        cx: &mut Context<Self>,
    ) {
        LspRegistry::ensure(cx);
        let rkey = self.registry_key(key);
        let program = self.language_service_program(key, cx);
        let ssh_host = self.ssh_host_for(key);
        let active = self.tabs.active();
        let mut open_docs = 0_usize;
        let mut has_active_file = false;
        for (path, file) in &self.files {
            if file
                .server_project
                .as_ref()
                .is_some_and(|project| &project.key == key)
            {
                open_docs += usize::from(file.language_server.is_some());
                has_active_file |= active.is_some_and(|active_path| active_path == path.as_path());
            }
        }
        let attachment = self.window_attachment(open_docs, has_active_file, cx);
        let ws_id = cx.entity_id();
        cx.update_global::<LspRegistry, _>(|registry, cx| {
            registry.insert_service(rkey, service, program, ssh_host, Some((ws_id, attachment)));
            registry.ensure_monitor(cx);
        });
    }

    pub(super) fn remove_language_service_if_unattached(
        &mut self,
        rkey: &RegistryKey,
        cx: &mut Context<Self>,
    ) {
        let Some(affected) = cx.has_global::<LspRegistry>().then(|| {
            let ws_id = cx.entity_id();
            cx.update_global::<LspRegistry, _>(|registry, _| {
                if let Some(entry) = registry.entries.get_mut(rkey) {
                    entry.attachments.remove(&ws_id);
                    entry
                        .attachments
                        .retain(|_, att| att.workspace.upgrade().is_some());
                    if entry.attachments.is_empty() {
                        return registry.stop_key(rkey);
                    }
                }
                Vec::new()
            })
        }) else {
            return;
        };
        if !affected.is_empty() {
            cx.defer(move |cx| {
                for ws in affected {
                    _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                }
            });
        }
    }

    pub(super) fn detach_open_file_lsp(file: &mut OpenFile, cx: &mut App) {
        if let Some(server) = file.language_server.take() {
            server.document.close();
        }
        file.newline = None;
        file.newline_task = Task::ready(());
        file.lsp_folding_task = Task::ready(());
        file.diagnostic_settler.borrow_mut().reset();
        file.inlay_hints.set_provider(None, cx);
        file.caret_hints.clear(cx);
    }

    pub(super) fn detach_review_buffer_lsp(
        &mut self,
        keep_paths: &HashSet<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let mut detached = false;
        let paths: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|path| self.tabs.index(path).is_none() && !keep_paths.contains(*path))
            .cloned()
            .collect();
        for path in paths {
            if let Some(file) = self.files.get_mut(&path)
                && file.language_server.is_some()
            {
                Self::detach_open_file_lsp(file, cx);
                detached = true;
            }
        }
        if detached {
            self.sync_lsp_registry(cx);
        }
    }

    pub(super) fn prune_review_buffers(
        &mut self,
        keep_paths: &HashSet<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let candidate_paths: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|path| self.tabs.index(path).is_none() && !keep_paths.contains(*path))
            .cloned()
            .collect();
        if candidate_paths.is_empty() {
            return;
        }
        let mut changed = false;
        for path in candidate_paths {
            let can_remove = !self.tab_is_dirty(&path)
                && self.files.get(&path).is_some_and(|file| {
                    file.editor
                        .read(cx)
                        .edit_history_snapshot()
                        .is_ok_and(|snapshot| {
                            snapshot.is_none_or(|bytes| {
                                serde_json::from_slice::<(
                                    Vec<serde_json::Value>,
                                    Vec<serde_json::Value>,
                                )>(&bytes)
                                .is_ok_and(|(undo, redo)| undo.is_empty() && redo.is_empty())
                            })
                        })
                });
            if can_remove {
                if let Some(mut file) = self.files.remove(&path) {
                    if file.language_server.is_some() {
                        changed = true;
                    }
                    Self::detach_open_file_lsp(&mut file, cx);
                }
                self.lsp.external_origins.remove(&path);
            } else if let Some(file) = self.files.get_mut(&path)
                && file.language_server.is_some()
            {
                Self::detach_open_file_lsp(file, cx);
                changed = true;
            }
        }
        if changed {
            self.sync_lsp_registry(cx);
        }
    }

    pub(super) fn detach_all_language_services(&mut self, cx: &mut Context<Self>) {
        for file in self.files.values_mut() {
            Self::detach_open_file_lsp(file, cx);
        }
        if !cx.has_global::<LspRegistry>() {
            return;
        }
        let ws_id = cx.entity_id();
        cx.update_global::<LspRegistry, _>(|registry, _| {
            _ = registry.detach_workspace(ws_id, None);
        });
    }

    pub(super) fn detach_remote_language_services(&mut self, cx: &mut Context<Self>) {
        let remote_domain = self.memory_domain();
        if remote_domain == MemoryDomain::Local {
            return;
        }
        for file in self.files.values_mut() {
            if file
                .server_project
                .as_ref()
                .is_some_and(|project| project.key.remote)
            {
                Self::detach_open_file_lsp(file, cx);
            }
        }
        if !cx.has_global::<LspRegistry>() {
            return;
        }
        let ws_id = cx.entity_id();
        cx.update_global::<LspRegistry, _>(|registry, _| {
            _ = registry.detach_workspace(ws_id, Some(&remote_domain));
        });
    }

    pub(super) fn attach_file_if_service_running(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.connect_file_to_language_service(path, cx);
    }

    pub(super) fn on_lsp_registry_changed(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.files.keys().cloned().collect();
        for path in paths {
            let needs_disconnect = self.files.get(&path).is_some_and(|file| {
                match (&file.language_server, &file.server_project) {
                    (Some(_), Some(project)) => !self.is_language_service_active(&project.key, cx),
                    (Some(_), None) => true,
                    (None, Some(project)) => {
                        self.tabs.index(&path).is_some()
                            && self.is_language_service_active(&project.key, cx)
                    }
                    (None, None) => false,
                }
            });
            if needs_disconnect {
                self.connect_file_to_language_service(&path, cx);
            }
        }
        if let Some(panel) = &mut self.lsp.lsp_panel
            && let Some(selected) = &panel.selected
        {
            let still_known = cx
                .try_global::<LspRegistry>()
                .is_some_and(|registry| registry.entries.contains_key(selected));
            if !still_known {
                panel.selected = None;
            }
        }
        cx.notify();
    }

    fn release_background_language_services(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<LspRegistry>() {
            return;
        }
        let domain = self.memory_domain();
        let active_ws = cx.entity_id();
        let affected = cx.update_global::<LspRegistry, _>(|registry, _| {
            registry.release_background(active_ws, &domain)
        });
        let mut seen = HashSet::from([cx.entity_id()]);
        let others: Vec<_> = affected
            .into_iter()
            .filter(|ws| seen.insert(ws.entity_id()))
            .collect();
        self.on_lsp_registry_changed(cx);
        if !others.is_empty() {
            cx.defer(move |cx| {
                for ws in others {
                    _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                }
            });
        }
    }

    fn launch_language_service(
        &mut self,
        key: &ServerKey,
        managed: Option<Installed>,
        cx: &mut Context<Self>,
    ) {
        LspRegistry::ensure(cx);
        let rkey = self.registry_key(key);
        let (admit, evicted_targets, wait, show_denied_toast) =
            cx.update_global::<LspRegistry, _>(|registry, _| {
                let (admit, evicted) = registry.try_admit(&rkey);
                let wait = registry.take_retiring_barriers(key.server_id(), &rkey.domain);
                let show_toast = !admit && registry.should_toast_domain(&rkey.domain);
                (admit, evicted, wait, show_toast)
            });
        if !evicted_targets.is_empty() {
            let mut seen = HashSet::from([cx.entity_id()]);
            let others: Vec<_> = evicted_targets
                .into_iter()
                .filter(|ws| seen.insert(ws.entity_id()))
                .collect();
            self.on_lsp_registry_changed(cx);
            if !others.is_empty() {
                cx.defer(move |cx| {
                    for ws in others {
                        _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                    }
                });
            }
        }
        if !admit {
            if show_denied_toast {
                let program = self.language_service_program(key, cx);
                let program_name = Path::new(&program)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&program)
                    .to_owned();
                let handle = self.lsp.lsp_window;
                let ws = cx.weak_entity();
                cx.defer(move |cx| {
                    registry::post_memory_guard_denied_toast(handle, ws, program_name, cx);
                });
            }
            for path in self.language_service_files(key) {
                self.connect_file_to_language_service(&path, cx);
            }
            cx.notify();
            return;
        }

        let wait_for_exit = move || {
            for stopped in wait {
                _ = stopped.recv_blocking();
            }
        };
        let options = self.server_launch_options(key, managed.as_ref());
        let start = (|| {
            if key.remote {
                let (ssh, mut launch) = self.remote_lsp_launch(key)?;
                launch.managed = managed.clone();
                let process = RemoteProcess::new(ssh.clone());
                let monitor = process.clone();
                let uri = crate::remote::file_uri(
                    key.root
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("The remote path is not UTF-8"))?,
                )?;
                Client::start_with_uri(
                    move || {
                        wait_for_exit();
                        launch.memory = monitor.prepare();
                        ssh.language_command(&launch, "--lsp")
                    },
                    process,
                    uri,
                    options,
                )
            } else {
                let project = key.root.clone();
                let installed = managed
                    .clone()
                    .map(|installed| -> anyhow::Result<_> {
                        let home = crate::language::language_home().ok_or_else(|| {
                            anyhow::anyhow!("Could not determine the Stroll directory")
                        })?;
                        Ok((Tools::new(home)?, installed))
                    })
                    .transpose()?;
                match &key.server {
                    ServiceServer::Builtin(server) => {
                        let server = *server;
                        let (mut command, source) = server
                            .local_command(&self.lsp.startup_lsp.server(server).command)
                            .expect("startup LSP configuration was validated");
                        #[cfg(target_os = "linux")]
                        let tune_rust_malloc = server == LanguageServer::Rust;
                        #[cfg(not(target_os = "linux"))]
                        let tune_rust_malloc = false;
                        Client::start_with_command(
                            move || {
                                wait_for_exit();
                                let env = crate::process::shell_environment();
                                let command = match source {
                                    CommandSource::Path => {
                                        if let Some(value) =
                                            server.executable_variable().and_then(|name| {
                                                env.as_deref().and_then(|env| {
                                                    env.get(std::ffi::OsStr::new(name)).cloned()
                                                })
                                            })
                                        {
                                            server.environment_command(value)
                                        } else if let Some((tools, installed)) = installed {
                                            tools.command(
                                                server,
                                                &installed,
                                                None,
                                                env.as_deref(),
                                            )?
                                        } else {
                                            anyhow::ensure!(
                                                server.bundle().is_none(),
                                                "Managed language tools have not been installed"
                                            );
                                            server.default_command_for_root(&project)
                                        }
                                    }
                                    _ => std::mem::replace(
                                        &mut command,
                                        std::process::Command::new(""),
                                    ),
                                };
                                let mut command = crate::process::apply_environment(
                                    command,
                                    env.as_deref(),
                                    None,
                                );
                                if tune_rust_malloc
                                    && command.get_envs().all(|(k, _)| k != "MALLOC_ARENA_MAX")
                                    && !env.as_deref().is_some_and(|env| {
                                        env.contains_key(std::ffi::OsStr::new("MALLOC_ARENA_MAX"))
                                    })
                                    && std::env::var_os("MALLOC_ARENA_MAX").is_none()
                                {
                                    command.env("MALLOC_ARENA_MAX", "2");
                                }
                                Ok(command)
                            },
                            key.root.clone(),
                            options,
                        )
                    }
                    ServiceServer::External(server) => {
                        let command = server.command();
                        Client::start_with_command(
                            move || {
                                wait_for_exit();
                                let env = crate::process::shell_environment();
                                Ok(crate::process::apply_environment(
                                    command,
                                    env.as_deref(),
                                    None,
                                ))
                            },
                            project,
                            options,
                        )
                    }
                    ServiceServer::Worktree(server) => {
                        let server = server.0.clone();
                        let directory = project.clone();
                        Client::start_with_command(
                            move || {
                                wait_for_exit();
                                let env = crate::process::shell_environment();
                                server.command(
                                    &directory,
                                    env.as_deref(),
                                    installed
                                        .as_ref()
                                        .map(|(tools, installed)| (tools, installed)),
                                )
                            },
                            project,
                            options,
                        )
                    }
                }
            }
        })();
        let client = match start {
            Ok(client) => client,
            Err(error) => {
                self.insert_language_service(
                    key,
                    LanguageService::Failed(format!(
                        "Could not start the language server: {error:#}"
                    )),
                    cx,
                );
                for path in self.language_service_files(key) {
                    self.connect_file_to_language_service(&path, cx);
                }
                cx.notify();
                return;
            }
        };

        let changes = client.state_changes();
        let watched_key = rkey.clone();
        let mut was_ready = client.state() == SessionState::Ready;
        let watch = (&mut **cx).spawn(async move |cx| {
            while changes.recv().await.is_ok() {
                let (is_ready, attached) = cx.update_global::<LspRegistry, _>(|registry, _| {
                    let Some(entry) = registry.entries.get(&watched_key) else {
                        return (false, Vec::new());
                    };
                    let ready = entry
                        .service
                        .client()
                        .is_some_and(|c| c.state() == SessionState::Ready);
                    let list: Vec<_> = entry
                        .attachments
                        .values()
                        .map(|att| att.workspace.clone())
                        .collect();
                    (ready, list)
                });
                if is_ready && !was_ready {
                    was_ready = true;
                    for ws in &attached {
                        _ = ws.update(cx, |this, cx| {
                            let active = this.tabs.active().map(Path::to_owned);
                            for path in this.language_service_files(&watched_key.key) {
                                if active.as_deref() == Some(path.as_path()) {
                                    this.schedule_lsp_folding_refresh(&path, 0, cx);
                                } else if this.tabs.index(&path).is_some() {
                                    this.schedule_lsp_folding_refresh(&path, 150, cx);
                                }
                                if this.is_lean_file(&path) {
                                    this.schedule_lean_symbols_refresh(&path, 0, cx);
                                    this.sync_lean_gutter_indicators(&path, cx);
                                }
                            }
                            cx.notify();
                        });
                    }
                } else {
                    if !is_ready {
                        was_ready = false;
                    }
                    for ws in &attached {
                        _ = ws.update(cx, |_, cx| cx.notify());
                    }
                }
            }
            let first_ws = cx.update_global::<LspRegistry, _>(|registry, _| {
                registry.entries.get(&watched_key).and_then(|entry| {
                    entry
                        .attachments
                        .values()
                        .next()
                        .map(|att| att.workspace.clone())
                })
            });
            if let Some(ws) = first_ws {
                _ = ws.update(cx, |this, cx| {
                    this.language_service_exited(&watched_key, cx);
                });
            }
        });
        self.insert_language_service(
            key,
            LanguageService::Session {
                client,
                restart: false,
                managed,
                _watch: watch,
            },
            cx,
        );

        for path in self.language_service_files(key) {
            self.connect_file_to_language_service(&path, cx);
        }
        cx.notify();
    }

    fn language_service_files(&self, key: &ServerKey) -> Vec<PathBuf> {
        self.files
            .values()
            .filter(|file| {
                file.server_project
                    .as_ref()
                    .is_some_and(|project| &project.key == key)
            })
            .map(|file| file.path.clone())
            .collect()
    }

    pub(super) fn effective_lsp_language(&self, path: &Path, file: &OpenFile) -> Option<String> {
        if file.language_override.is_some() {
            return file.language_override.clone();
        }
        if file.detected_language != "text"
            && language_for(path) == "text"
            && self.source_resources(path).for_path(path).is_none()
        {
            return Some(file.detected_language.to_string());
        }
        None
    }

    pub(super) fn resolve_file_language_service(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        if file.large_file {
            return;
        }
        let language = self.effective_lsp_language(path, file);
        let file = self.files.get_mut(path).unwrap();
        file._lsp_resolve = Task::ready(());
        let editor = file.editor.downgrade();
        file.server_project = None;
        self.connect_file_to_language_service(path, cx);

        if super::untitled::is_untitled(path) || language.as_deref() == Some("text") {
            return;
        }
        if path.is_absolute()
            && let Some(reused) = self
                .lsp
                .external_origins
                .get(path)
                .and_then(|origin| origin.reuse_for_external(path, language.as_deref()))
        {
            if let Some(file) = self.files.get_mut(path) {
                file.server_project = Some(reused);
                self.refresh_file_language_service(path, cx);
                cx.notify();
            }
            return;
        }
        let repo = self.repository.clone().filter(|_| !path.is_absolute());
        let config = repo
            .as_ref()
            .map(|repo| repo.worktree_lsp.read().unwrap().clone());
        let resolving = {
            let repo = repo.clone();
            let config = config.clone();
            let path = path.to_owned();
            cx.background_spawn(async move {
                if let Some((repo, config)) = repo.as_ref().zip(config.as_ref()) {
                    ServerProject::with_config(repo, &path, config, language.as_deref())
                } else if path.is_absolute() {
                    ServerProject::for_local_file(&path, language.as_deref())
                } else {
                    None
                }
            })
        };
        let apply = {
            let path = path.to_owned();
            cx.spawn(async move |this, cx| {
                let Some(project) = resolving.await else {
                    return;
                };
                _ = this.update(cx, |this, cx| {
                    if let Some((repo, config)) = repo.as_ref().zip(config.as_ref())
                        && (!this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, repo))
                            || !Arc::ptr_eq(config, &repo.worktree_lsp.read().unwrap()))
                    {
                        return;
                    }
                    if let Some(file) = this.files.get_mut(&path)
                        && file.editor.downgrade() == editor
                    {
                        file.server_project = Some(project);
                        this.refresh_file_language_service(&path, cx);
                        cx.notify();
                    }
                });
            })
        };
        self.files.get_mut(path).unwrap()._lsp_resolve = apply;
    }

    pub(super) fn ensure_active_file_language_service(&mut self, cx: &mut Context<Self>) {
        if !self.lsp.startup_lsp.enabled {
            return;
        }
        let Some(path) = self.tabs.active().map(Path::to_owned) else {
            return;
        };
        if self.lsp.preview_lsp_debounce.as_deref() == Some(path.as_path()) {
            return;
        }
        let should_start = self.files.get(&path).is_some_and(|file| {
            !file.large_file
                && file.language_server.is_none()
                && file
                    .server_project
                    .as_ref()
                    .is_some_and(|project| self.language_service(&project.key, cx).is_none())
        });
        if should_start {
            self.refresh_file_language_service(&path, cx);
        }
    }

    pub(super) fn refresh_file_language_service(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.lsp.startup_lsp.enabled
            && let Some(project) = &self.files[path].server_project
        {
            let existing = self.language_service(&project.key, cx);
            if existing.is_none() {
                if self.lsp.preview_lsp_debounce.as_deref() == Some(path) {
                    let deferred_path = path.to_owned();
                    let preview_task = cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await;
                        _ = this.update(cx, |this, cx| {
                            if this.tabs.active() == Some(deferred_path.as_path())
                                && this.files.contains_key(&deferred_path)
                            {
                                this.refresh_file_language_service(&deferred_path, cx);
                            }
                        });
                    });
                    if let Some(file) = self.files.get_mut(path) {
                        file._lsp_resolve = preview_task;
                    }
                    self.connect_file_to_language_service(path, cx);
                    return;
                }
                self.start_language_service(&project.key.clone(), cx);
                return;
            }
        }
        self.connect_file_to_language_service(path, cx);
    }

    pub(super) fn connect_file_to_language_service(&mut self, path: &Path, cx: &mut Context<Self>) {
        let file = &self.files[path];
        if let Some(server) = &file.language_server {
            server.document.close();
        }
        let connection = file.server_project.as_ref().and_then(|project| {
            let Some(LanguageService::Session { client, .. }) =
                self.language_service(&project.key, cx)
            else {
                return None;
            };
            if !matches!(client.state(), SessionState::Starting | SessionState::Ready) {
                return None;
            }
            if project.key.remote {
                let repo = self.repository.as_ref()?;
                let target = crate::remote::SshTarget::parse(&repo.root).ok()??;
                let relative = crate::remote::RepoPath::from_local(path).ok()?;
                let absolute = format!("{}/{}", target.path.to_str()?, relative.as_str());
                let uri = crate::remote::file_uri(&absolute).ok()?;
                client
                    .open_uri(
                        uri,
                        &project.language_id,
                        file.committed.clone(),
                        file.saved.clone(),
                    )
                    .ok()
            } else {
                let absolute = if path.is_absolute() {
                    path.to_owned()
                } else {
                    self.repository.as_ref()?.root.join(path)
                };
                client
                    .open_document(
                        &absolute,
                        &project.language_id,
                        file.committed.clone(),
                        file.saved.clone(),
                    )
                    .ok()
            }
        });
        let language: SharedString = file
            .language_override
            .clone()
            .map(SharedString::from)
            .unwrap_or_else(|| file.detected_language.clone());
        let is_markdown = self.is_effective_markdown(path);
        let completion_activation = if is_markdown {
            CompletionActivation::Link
        } else if file.language_override.as_ref().map_or_else(
            || {
                self.source_resources(path).is_source_language(&language)
                    || self.source_resources(path).is_source_file(path)
            },
            |_| self.source_resources(path).is_source_language(&language),
        ) {
            CompletionActivation::Code
        } else {
            CompletionActivation::TriggerOnly
        };
        let (server, refresh) = connection
            .map(|(document, refresh)| {
                let context = self
                    .repository
                    .as_ref()
                    .filter(|_| !path.is_absolute())
                    .map(|repo| (self.ai.clone(), repo.clone(), path.to_owned()));
                (
                    EditorLsp::new(document, language.clone(), completion_activation, context),
                    refresh,
                )
            })
            .unzip();
        let workspace = cx.weak_entity();
        let markdown = is_markdown.then(|| super::markdown_links::MarkdownLinks {
            path: path.to_owned(),
            repository: self.repository.clone(),
            server: server.as_ref().map(|server| server.document.clone()),
            editor: file.editor.downgrade(),
        });
        let provider =
            server
                .as_ref()
                .zip(file.server_project.as_ref())
                .map(|(server, project)| {
                    super::language_actions::LanguageActions::new(
                        workspace.clone(),
                        server.document.clone(),
                        path.to_owned(),
                        match project.key.server {
                            ServiceServer::Builtin(server) => Some(server),
                            ServiceServer::External(_) => None,
                            ServiceServer::Worktree(ref server) => server.0.builtin,
                        },
                    )
                });
        let file = self.files.get_mut(path).unwrap();
        file.newline = None;
        file.newline_task = Task::ready(());
        file.diagnostic_settler.borrow_mut().reset();
        let inlay_provider: Option<super::inlay_hints::Provider> = server.as_ref().map(|server| {
            let document = server.document.clone();
            Rc::new(move |text: &_, rows: &[_], cx: &App| {
                crate::lsp::editor_inlay_hints(&document, text, rows, cx)
            }) as _
        });
        file.inlay_hints.set_provider(inlay_provider, cx);
        file.caret_hints.clear(cx);
        let link_source = crate::docs::link_preview::LinkPreviewSource {
            path: path.to_owned(),
            repository: self.repository.clone(),
            workspace: workspace.clone(),
            editor_preview: true,
        };
        let link_path = path.to_owned();
        let link_repository = self.repository.clone();
        file.editor.update(cx, |editor, cx| {
            editor.dismiss_lsp_overlays(cx);
            if let Some(diagnostics) = editor.diagnostics_mut() {
                diagnostics.clear();
            }
            // Drop the outgoing providers, their pending requests and cached semantic tokens.
            *editor.lsp_mut() = Default::default();
            let features = editor.lsp_mut();
            features.resolve_document_link = Some(Rc::new(move |_, target, _| {
                crate::docs::local_document_uri(&link_path, link_repository.as_deref(), target)
            }));
            if let Some(server) = &server {
                if let Some(provider) = provider {
                    features.code_action_providers.push(provider);
                }
                features.completion_provider = Some(server.clone());
                features.set_completion_highlighter(Rc::new(
                    gpui_component::input::highlight_characters,
                ));
                features.semantic_tokens_provider = Some(server.clone());
                features.definition_provider = Some(server.clone());
            }
            let documentation: Rc<dyn gpui_component::input::HoverProvider> = match &server {
                Some(server) => server.clone(),
                None => Rc::new(LocalSymbols(language)),
            };
            features.hover_provider = Some(if let Some(markdown) = markdown {
                let hover = super::markdown_links::MarkdownHover {
                    links: link_source,
                    documentation,
                };
                features.definition_provider = Some(Rc::new(markdown));
                Rc::new(hover)
            } else {
                documentation
            });
            if features.definition_provider.is_some() {
                features.show_document = Some(Rc::new(move |params, window, cx| {
                    let params = params.clone();
                    let workspace = workspace.clone();
                    // The source editor is still being updated by GPUI.
                    window.defer(cx, move |window, cx| {
                        _ = workspace
                            .update(cx, |this, cx| this.open_definition(params, window, cx));
                    });
                    true
                }));
            }
            editor.refresh(cx);
        });
        let document = server.as_ref().map(|server| server.document.clone());
        let diagnostic_settler = file.diagnostic_settler.clone();
        file.language_server = server;
        file._lsp_refresh = refresh.zip(document).map_or_else(
            || Task::ready(()),
            |(refresh, document)| {
                let editor = file.editor.downgrade();
                let inlay_hints = file.inlay_hints.clone();
                let path = path.to_owned();
                cx.spawn(async move |workspace, cx| {
                    while refresh.recv().await.is_ok() {
                        let Ok((inlay_refresh, progress, diagnostics_updated)) =
                            editor.update(cx, |editor, cx| {
                                let text = editor.text().clone();
                                let (semantic_refresh, inlay_refresh, diagnostics) =
                                    document.take_updates(&text);
                                let progress = document.take_lean_progress();
                                let diagnostics_updated = diagnostics.is_some();
                                if let Some(diagnostics) = diagnostics {
                                    DiagnosticSettler::apply_or_defer(
                                        &diagnostic_settler,
                                        editor,
                                        &text,
                                        diagnostics,
                                        cx,
                                    );
                                }
                                if semantic_refresh {
                                    editor.refresh(cx);
                                }
                                (inlay_refresh, progress, diagnostics_updated)
                            })
                        else {
                            break;
                        };
                        if progress.is_some() || diagnostics_updated {
                            _ = workspace.update(cx, |this, cx| {
                                this.on_lean_document_updated(
                                    &path,
                                    progress,
                                    diagnostics_updated,
                                    cx,
                                );
                            });
                        }
                        if inlay_refresh {
                            cx.update(|cx| inlay_hints.refresh(cx));
                            if let Ok(Some(panel)) =
                                workspace.read_with(cx, |workspace, _| workspace.git.clone())
                            {
                                panel.update(cx, |panel, cx| {
                                    panel.invalidate_source_inlay_hints(&path, cx)
                                });
                            }
                        }
                    }
                })
            },
        );
        if let Some(panel) = &self.git {
            panel.update(cx, |panel, cx| {
                panel.invalidate_source_inlay_hints(path, cx);
                panel.schedule_snapshot_alignment(cx);
            });
        }
        self.sync_lsp_registry(cx);
        if self.tabs.index(path).is_some() || self.is_lean_file(path) {
            self.schedule_lsp_folding_refresh(path, 0, cx);
        }
        if self.is_lean_file(path) {
            self.schedule_lean_symbols_refresh(path, 0, cx);
            self.sync_lean_gutter_indicators(path, cx);
        } else if let Some(file) = self.files.get_mut(path) {
            file.lean_gutter.clear(cx);
        }
        if self.tabs.active() == Some(path)
            && self.is_lean_file(path)
            && let Some(file) = self.files.get(path)
            && file.language_server.is_some()
        {
            let editor = file.editor.clone();
            self.refresh_lean_infoview(&editor, true, cx);
        }
    }

    fn language_service_exited(&mut self, rkey: &RegistryKey, cx: &mut Context<Self>) {
        let Some(LanguageService::Session { restart, .. }) =
            cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey))
        else {
            return;
        };
        let restart = *restart;
        let workspaces = cx
            .try_global::<LspRegistry>()
            .and_then(|r| r.entries.get(rkey))
            .map(|entry| {
                entry
                    .attachments
                    .values()
                    .map(|att| att.workspace.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if restart {
            self.start_language_service(&rkey.key, cx);
        } else {
            self.on_lsp_registry_changed(cx);
            let current_id = cx.entity_id();
            let others: Vec<_> = workspaces
                .into_iter()
                .filter(|ws| ws.entity_id() != current_id)
                .collect();
            if !others.is_empty() {
                cx.defer(move |cx| {
                    for ws in others {
                        _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                    }
                });
            }
        }
    }

    pub(super) fn control_language_service(
        &mut self,
        key: &ServerKey,
        start: bool,
        cx: &mut Context<Self>,
    ) {
        let rkey = self.registry_key(key);
        self.control_registry_service(&rkey, start, cx);
    }

    fn control_registry_service(
        &mut self,
        rkey: &RegistryKey,
        start: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.lsp.startup_lsp.enabled {
            return;
        }
        let same_domain = rkey.domain == MemoryDomain::Local || rkey.domain == self.memory_domain();
        if same_domain && !self.can_start_language_service(&rkey.key) {
            return;
        }
        enum Action {
            Return,
            StopClient(Client, Vec<WeakEntity<Workspace>>),
            StartLocal,
            ForwardStart(WeakEntity<Workspace>),
        }
        let action = cx
            .try_global::<LspRegistry>()
            .map(|registry| match registry.get(rkey) {
                Some(LanguageService::Checking { .. } | LanguageService::Setup(_)) => {
                    Action::Return
                }
                Some(LanguageService::Session { client, .. }) => match client.state() {
                    SessionState::Starting if start => Action::Return,
                    SessionState::Starting | SessionState::Ready => {
                        let workspaces = registry
                            .entries
                            .get(rkey)
                            .map(|entry| {
                                entry
                                    .attachments
                                    .values()
                                    .map(|att| att.workspace.clone())
                                    .collect()
                            })
                            .unwrap_or_default();
                        Action::StopClient(client.clone(), workspaces)
                    }
                    SessionState::Stopping => Action::Return,
                    SessionState::Stopped | SessionState::Failed(_) => {
                        if start {
                            if same_domain {
                                Action::StartLocal
                            } else if let Some(target) = registry.entries.get(rkey).and_then(|e| {
                                e.attachments.values().next().map(|a| a.workspace.clone())
                            }) {
                                Action::ForwardStart(target)
                            } else {
                                Action::Return
                            }
                        } else {
                            Action::Return
                        }
                    }
                },
                Some(LanguageService::Failed(_)) | None => {
                    if !start {
                        Action::Return
                    } else if same_domain {
                        Action::StartLocal
                    } else if let Some(target) = registry
                        .entries
                        .get(rkey)
                        .and_then(|e| e.attachments.values().next().map(|a| a.workspace.clone()))
                    {
                        Action::ForwardStart(target)
                    } else {
                        Action::Return
                    }
                }
            });
        match action.unwrap_or(if start && same_domain {
            Action::StartLocal
        } else {
            Action::Return
        }) {
            Action::Return => {}
            Action::StopClient(client, workspaces) => {
                if cx.has_global::<LspRegistry>() {
                    cx.update_global::<LspRegistry, _>(|registry, _| {
                        registry.set_restart_flag(rkey, start);
                    });
                }
                client.stop();
                self.on_lsp_registry_changed(cx);
                let current_id = cx.entity_id();
                let others: Vec<_> = workspaces
                    .into_iter()
                    .filter(|ws| ws.entity_id() != current_id)
                    .collect();
                if !others.is_empty() {
                    cx.defer(move |cx| {
                        for ws in others {
                            _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                        }
                    });
                }
            }
            Action::StartLocal => {
                self.start_language_service(&rkey.key, cx);
            }
            Action::ForwardStart(target) => {
                let forward_key = rkey.key.clone();
                cx.defer(move |cx| {
                    _ = target.update(cx, |this, cx| {
                        this.start_language_service(&forward_key, cx);
                    });
                });
            }
        }
    }

    fn active_language_service_key(&self) -> Option<&ServerKey> {
        Some(&self.active_file()?.server_project.as_ref()?.key)
    }

    fn registry_service_keys(
        &self,
        workspace_id: EntityId,
        cx: &App,
    ) -> (Vec<RegistryKey>, Vec<RegistryKey>) {
        let mut current = Vec::new();
        let mut other = Vec::new();
        if let Some(registry) = cx.try_global::<LspRegistry>() {
            for (rkey, entry) in &registry.entries {
                let belongs_here = entry.attachments.contains_key(&workspace_id)
                    || self.files.values().any(|file| {
                        file.server_project
                            .as_ref()
                            .is_some_and(|project| self.registry_key(&project.key) == *rkey)
                    });
                if belongs_here {
                    current.push(rkey.clone());
                } else if entry
                    .attachments
                    .values()
                    .any(|att| att.workspace.upgrade().is_some())
                {
                    other.push(rkey.clone());
                }
            }
        }
        current.sort_by(|a, b| {
            a.key
                .server_id()
                .cmp(b.key.server_id())
                .then_with(|| a.key.root.cmp(&b.key.root))
        });
        other.sort_by(|a, b| {
            a.key
                .server_id()
                .cmp(b.key.server_id())
                .then_with(|| a.key.root.cmp(&b.key.root))
        });
        (current, other)
    }

    #[cfg(test)]
    fn language_service_state(&self, key: Option<&ServerKey>, cx: &App) -> ServiceStatus {
        let Some(key) = key else {
            return ServiceStatus::Unsupported;
        };
        self.registry_service_state(&self.registry_key(key), cx)
    }

    fn registry_service_state(&self, rkey: &RegistryKey, cx: &App) -> ServiceStatus {
        if !self.lsp.startup_lsp.enabled {
            return ServiceStatus::Disabled;
        }
        match cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey)) {
            None => ServiceStatus::Idle,
            Some(LanguageService::Checking { .. }) => ServiceStatus::Starting,
            Some(LanguageService::Setup(setup)) => setup.status(cx),
            Some(LanguageService::Failed(error)) => ServiceStatus::Failed(error.clone()),
            Some(LanguageService::Session { client, .. }) => match client.state() {
                SessionState::Starting if client.is_slow_startup() => ServiceStatus::StartingSlow,
                SessionState::Starting => ServiceStatus::Starting,
                SessionState::Ready => ServiceStatus::Ready,
                SessionState::Stopping => ServiceStatus::Stopping,
                SessionState::Stopped => ServiceStatus::Stopped,
                SessionState::Failed(error) => ServiceStatus::Failed(error),
            },
        }
    }

    fn language_service_memory(&self, rkey: &RegistryKey, cx: &App) -> Option<ProcessMemory> {
        cx.try_global::<LspRegistry>()?.memory_for(rkey)
    }

    #[cfg(test)]
    fn language_memory_process(&self, key: &ServerKey, cx: &App) -> Option<LanguageProcess> {
        self.language_service(key, cx)?.client()?.memory_process()
    }

    fn open_language_service_panel(
        &mut self,
        selected: Option<RegistryKey>,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = &mut self.lsp.lsp_panel {
            panel.selected = selected;
        } else {
            self.lsp.lsp_panel = Some(LanguageServicePanel { selected });
        }
        LspRegistry::ensure(cx);
        LspRegistry::evaluate_in_app(cx);
    }

    pub(super) fn language_service_progress(
        &self,
        file: &OpenFile,
        status_size: f32,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let project = file.server_project.as_ref()?;
        let client = self.language_service(&project.key, cx)?.client()?;
        if let Some(progress) = client.progress() {
            let label = progress_label(&progress);
            return Some(
                baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    h_flex()
                        .id("language-service-progress")
                        .debug_selector(|| "language-service-progress".into())
                        .min_w_0()
                        .gap_1()
                        .managed_tooltip({
                            let label = label.clone();
                            move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                        })
                        .child(progress_circle(
                            "language-service-progress-circle",
                            &progress,
                            &label,
                            colors,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .debug_selector(|| format!("language-service-progress: {label}"))
                                .child(label),
                        ),
                )
                .flex_1()
                .max_w(px(280.))
                .min_w_0()
                .into_any_element(),
            );
        }
        if client.is_slow_startup() {
            let key = self.registry_key(&project.key);
            let label = t!("lsp.starting_slow");
            let tooltip = t!("lsp.starting_slow_tooltip").into_owned();
            return Some(
                baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    h_flex()
                        .id("language-service-slow-startup-status")
                        .debug_selector(|| "language-service-slow-startup-status".into())
                        .min_w_0()
                        .gap_1()
                        .cursor_pointer()
                        .managed_tooltip(move |window, cx| {
                            Tooltip::new(tooltip.clone()).build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_language_service_panel(Some(key.clone()), cx);
                            cx.notify();
                        }))
                        .child(icon(IconName::Hourglass, colors.warning, 12.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(colors.warning)
                                .child(label),
                        ),
                )
                .flex_1()
                .max_w(px(280.))
                .min_w_0()
                .into_any_element(),
            );
        }
        None
    }

    fn language_service_overview(
        &self,
        workspace_id: EntityId,
        cx: &App,
    ) -> (ServiceSignal, String) {
        let mut counts = [0; ServiceSignal::PRIORITY.len()];
        let (current, other) = self.registry_service_keys(workspace_id, cx);
        for key in current.iter().chain(other.iter()) {
            let status = self.registry_service_state(key, cx);
            let working = cx
                .try_global::<LspRegistry>()
                .and_then(|r| r.get(key))
                .and_then(LanguageService::client)
                .is_some_and(|client| client.progress().is_some());
            counts[status.signal(working) as usize] += 1;
        }
        let signal = ServiceSignal::PRIORITY
            .into_iter()
            .find(|signal| counts[*signal as usize] > 0)
            .unwrap_or(ServiceSignal::Inactive);
        let summary = if !self.lsp.startup_lsp.enabled {
            t!("lsp.disabled").into_owned()
        } else if counts.iter().all(|count| *count == 0) {
            t!("lsp.no_services").into_owned()
        } else {
            ServiceSignal::PRIORITY
                .into_iter()
                .filter_map(|signal| {
                    let count = counts[signal as usize];
                    (count > 0).then(|| signal.count_label(count))
                })
                .collect::<Vec<_>>()
                .join(" · ")
        };
        (signal, summary)
    }

    fn registry_service_control_state(&self, rkey: &RegistryKey, cx: &App) -> ServiceControlState {
        let status = self.registry_service_state(rkey, cx);
        let service = cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey));
        let same_domain = rkey.domain == MemoryDomain::Local || rkey.domain == self.memory_domain();
        let can_control_key = if same_domain {
            self.can_start_language_service(&rkey.key)
        } else {
            self.lsp.startup_lsp.enabled
        };
        let controllable = can_control_key
            && !matches!(
                service,
                Some(LanguageService::Checking { .. } | LanguageService::Setup(_))
            )
            && status.controls();
        let running = status == ServiceStatus::Ready;
        let starting = matches!(
            status,
            ServiceStatus::Starting | ServiceStatus::StartingSlow
        );
        let start_disabled = !controllable || status.pending();
        let stop_disabled = !controllable
            || !matches!(service, Some(LanguageService::Session { .. }))
            || !matches!(
                status,
                ServiceStatus::Starting | ServiceStatus::StartingSlow | ServiceStatus::Ready
            );
        ServiceControlState {
            controllable,
            running,
            starting,
            start_disabled,
            stop_disabled,
        }
    }

    pub(super) fn language_service_status(
        &self,
        label_size: Pixels,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (signal, summary) = self.language_service_overview(cx.entity_id(), cx);
        let tooltip = t!("lsp.tooltip", status = summary).into_owned();
        let (glyph, mut color) = signal.style(colors, cx);
        let domain = self.memory_domain();
        let budget = cx
            .try_global::<LspRegistry>()
            .map(|registry| registry.domain_budget(&domain));
        let trigger_label = match budget {
            Some(budget) if budget.level != GuardLevel::Normal => {
                if matches!(signal, ServiceSignal::Ready | ServiceSignal::Inactive) {
                    color = match budget.level {
                        GuardLevel::Elevated => colors.warning,
                        GuardLevel::Critical => colors.danger,
                        GuardLevel::Normal => color,
                    };
                }
                format!("LSP · {}", super::format_binary_size(budget.used_lsp_bytes))
            }
            _ => "LSP".to_owned(),
        };
        let workspace = cx.weak_entity();
        let popover = Popover::new("language-service")
            .dropdown_motion()
            .anchor(Anchor::BottomRight)
            .scrollable(false)
            .offset(px(6.))
            .p_3()
            .open(self.lsp.lsp_panel.is_some())
            .on_open_change(cx.listener(|this, &open, _, cx| {
                if open {
                    this.open_language_service_panel(None, cx);
                    if let Some(file) = this.active_file() {
                        file.editor
                            .update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
                    }
                } else {
                    this.lsp.lsp_panel = None;
                }
                cx.notify();
            }))
            .trigger(
                status_button("language-service-trigger")
                    .min_w(px(48.))
                    .label_size(label_size)
                    .accessibility_label(tooltip.clone())
                    .when(
                        matches!(signal, ServiceSignal::Busy | ServiceSignal::Slow),
                        |button| button.icon(Spinner::new().color(color)),
                    )
                    .when(
                        !matches!(signal, ServiceSignal::Busy | ServiceSignal::Slow),
                        |button| button.icon(icon(glyph, color, 12.)),
                    )
                    .label(trigger_label),
            )
            .content({
                let workspace = workspace.clone();
                move |state, window, cx| {
                    let focus = state.focus_handle(cx);
                    workspace
                        .read_with(cx, |this, cx| {
                            this.language_service_panel(
                                workspace.clone(),
                                focus,
                                window.viewport_size(),
                                colors,
                                cx,
                            )
                            .into_any_element()
                        })
                        .unwrap_or_else(|_| div().into_any_element())
                }
            });
        div()
            .id("language-service-tooltip-trigger")
            .when(self.lsp.lsp_panel.is_none(), |trigger| {
                trigger.managed_tooltip_request(false, move |bounds, window, cx| {
                    Some(LanguageServiceTooltip::request(
                        tooltip.clone(),
                        bounds,
                        window,
                        cx,
                    ))
                })
            })
            .child(popover)
    }

    fn language_service_panel(
        &self,
        workspace: WeakEntity<Self>,
        focus: FocusHandle,
        viewport: Size<Pixels>,
        colors: Palette,
        cx: &App,
    ) -> impl IntoElement {
        let workspace_id = workspace.entity_id();
        let (current_keys, other_keys) = self.registry_service_keys(workspace_id, cx);
        let panel = v_flex()
            .debug_selector(|| "language-service-panel".into())
            .w(px(344.).min((viewport.width - px(42.)).max(px(0.))))
            .gap_1()
            .text_size(px(12.));
        let body_height = (viewport.height - px(102.)).max(px(0.)).min(px(420.));
        if let Some(key) = self
            .lsp
            .lsp_panel
            .as_ref()
            .and_then(|panel| panel.selected.as_ref())
            && (current_keys.contains(key) || other_keys.contains(key))
        {
            let back_workspace = workspace.clone();
            panel
                .child(
                    quiet_button("language-service-back")
                        .small()
                        .px(px(2.))
                        .self_start()
                        .icon(IconName::ChevronLeft)
                        .label(t!("lsp.all_services"))
                        .debug_selector(|| "language-service-back".into())
                        .on_click(move |_, window, cx| {
                            _ = back_workspace.update(cx, |this, cx| {
                                if let Some(panel) = &mut this.lsp.lsp_panel {
                                    panel.selected = None;
                                    focus.focus(window, cx);
                                    cx.notify();
                                }
                            });
                        }),
                )
                .child(
                    self.language_service_detail(key, workspace, colors, cx)
                        .id("language-service-detail")
                        .max_h(body_height)
                        .overflow_y_popup_scrollbar(),
                )
        } else {
            let build_entries = |keys: Vec<RegistryKey>| -> Vec<_> {
                let mut services: Vec<_> = keys
                    .into_iter()
                    .map(|rkey| {
                        let program = self.registry_service_program(&rkey, cx);
                        let name = service_name(&program).to_owned();
                        let control = self.registry_service_control_state(&rkey, cx);
                        let memory = self.language_service_memory(&rkey, cx);
                        (rkey, name, memory, control)
                    })
                    .collect();
                services.sort_by(|(left, left_name, _, _), (right, right_name, _, _)| {
                    left_name
                        .cmp(right_name)
                        .then_with(|| left.key.root.cmp(&right.key.root))
                        .then_with(|| left.key.server_id().cmp(right.key.server_id()))
                        .then_with(|| left.key.remote.cmp(&right.key.remote))
                });
                services
            };
            let current_services = build_entries(current_keys);
            let other_services = build_entries(other_keys);
            let has_other_windows = !other_services.is_empty();

            let mut any_controllable = false;
            let mut any_running_or_starting = false;
            let mut restartable_keys = Vec::new();
            let mut stoppable_keys = Vec::new();
            let mut sample_iter = Vec::new();
            for (rkey, _, memory, control) in current_services.iter().chain(other_services.iter()) {
                if let Some(sample) = memory {
                    sample_iter.push(*sample);
                }
                if control.controllable {
                    any_controllable = true;
                    if control.running || control.starting {
                        any_running_or_starting = true;
                    }
                    if !control.start_disabled {
                        restartable_keys.push(rkey.clone());
                    }
                    if !control.stop_disabled {
                        stoppable_keys.push(rkey.clone());
                    }
                }
            }

            let domain = self.memory_domain();
            let budget = cx
                .try_global::<LspRegistry>()
                .map(|registry| registry.domain_budget(&domain))
                .unwrap_or_else(|| {
                    guard::DomainBudget::fallback(
                        total_memory(sample_iter.iter().copied()).unwrap_or(0),
                    )
                });
            let total = total_memory(sample_iter.into_iter());
            let count = current_services.len() + other_services.len();
            let count_label = if count == 1 {
                t!("lsp.service_count_one", count = count)
            } else {
                t!("lsp.service_count_other", count = count)
            };
            let used_text = memory_label(total);
            let pressured = budget.level != GuardLevel::Normal;
            let summary = if pressured {
                format!(
                    "{count_label} · {} / {}",
                    super::format_binary_size(budget.used_lsp_bytes),
                    super::format_binary_size(budget.budget_bytes)
                )
            } else {
                format!("{count_label} · {used_text}")
            };
            let summary_color = match budget.level {
                GuardLevel::Normal => colors.muted,
                GuardLevel::Elevated => colors.warning,
                GuardLevel::Critical => colors.danger,
            };
            let bar_color = match budget.level {
                GuardLevel::Normal => cx.theme().success,
                GuardLevel::Elevated => colors.warning,
                GuardLevel::Critical => colors.danger,
            };
            let bar_ratio = if total.is_some() || budget.used_lsp_bytes > 0 {
                budget.ratio.clamp(0.0, 1.0)
            } else {
                0.0
            };

            let empty = if self.lsp.startup_lsp.enabled {
                t!("lsp.no_services")
            } else {
                t!("lsp.disabled")
            };
            let list_height = if any_controllable {
                (body_height - px(40.)).max(px(0.))
            } else {
                body_height
            };
            let is_empty = current_services.is_empty() && other_services.is_empty();
            let rows = v_flex()
                .id("language-service-list")
                .when(is_empty, |rows| {
                    rows.child(div().py_2().text_color(colors.muted).child(empty))
                })
                .children(
                    current_services
                        .into_iter()
                        .map(|(rkey, name, memory, control)| {
                            self.language_service_row(
                                &rkey, true, name, memory, control, &workspace, &focus, colors, cx,
                            )
                        }),
                )
                .children(self.worktree_language_controls(workspace.clone(), colors))
                .when(has_other_windows, |rows| {
                    rows.child(
                        div()
                            .px(px(4.))
                            .pt_2()
                            .pb(px(2.))
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(colors.muted)
                            .debug_selector(|| "language-service-group-other".into())
                            .child(t!("lsp.other_windows")),
                    )
                    .children(
                        other_services
                            .into_iter()
                            .map(|(rkey, name, memory, control)| {
                                self.language_service_row(
                                    &rkey, false, name, memory, control, &workspace, &focus,
                                    colors, cx,
                                )
                            }),
                    )
                })
                .max_h(list_height)
                .overflow_y_popup_scrollbar();

            let show_release_background = pressured
                && cx.try_global::<LspRegistry>().is_some_and(|registry| {
                    registry.has_releasable_background(workspace_id, &domain)
                });
            let footer = any_controllable.then(|| {
                let (signal, overview_summary) = self.language_service_overview(workspace_id, cx);
                let (glyph, signal_color) = signal.style(colors, cx);
                let restart_all_disabled = restartable_keys.is_empty();
                let stop_all_disabled = stoppable_keys.is_empty();
                let restart_all_color = action_icon_color(
                    restart_all_disabled,
                    if any_running_or_starting {
                        colors.accent
                    } else {
                        cx.theme().success
                    },
                    colors,
                );
                let stop_all_color = action_icon_color(stop_all_disabled, colors.danger, colors);
                let restart_workspace = workspace.clone();
                let release_workspace = workspace.clone();
                let stop_workspace = workspace.clone();
                h_flex()
                    .debug_selector(|| "language-service-footer".into())
                    .mt_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(colors.border.opacity(0.75))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1p5()
                            .items_center()
                            .when(
                                matches!(signal, ServiceSignal::Busy | ServiceSignal::Slow),
                                |row| {
                                    row.child(Spinner::new().with_size(px(11.)).color(signal_color))
                                },
                            )
                            .when(
                                !matches!(signal, ServiceSignal::Busy | ServiceSignal::Slow),
                                |row| row.child(icon(glyph, signal_color, 11.)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(colors.muted)
                                    .child(overview_summary),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .items_center()
                            .when(show_release_background, |actions| {
                                actions.child(
                                    action_button("language-service-release-background")
                                        .debug_selector(|| {
                                            "language-service-release-background".into()
                                        })
                                        .small()
                                        .custom(tinted_ghost_variant(
                                            colors.warning,
                                            colors.ink,
                                            cx,
                                        ))
                                        .icon(icon(IconName::Minimize2, colors.warning, 12.))
                                        .label(t!("lsp.release_background"))
                                        .on_click(move |_, _, cx| {
                                            _ = release_workspace.update(cx, |this, cx| {
                                                this.release_background_language_services(cx);
                                            });
                                        }),
                                )
                            })
                            .when(!show_release_background, |actions| {
                                actions.child(
                                    action_button("language-service-restart-all")
                                        .debug_selector(|| "language-service-restart-all".into())
                                        .small()
                                        .secondary()
                                        .disabled(restart_all_disabled)
                                        .icon(lsp_restart_icon(
                                            any_running_or_starting,
                                            restart_all_color,
                                            12.,
                                        ))
                                        .label(if any_running_or_starting {
                                            t!("lsp.restart_all")
                                        } else {
                                            t!("lsp.start_all")
                                        })
                                        .on_click(move |_, _, cx| {
                                            _ = restart_workspace.update(cx, |this, cx| {
                                                for key in &restartable_keys {
                                                    this.control_registry_service(key, true, cx);
                                                }
                                            });
                                        }),
                                )
                            })
                            .child(
                                action_button("language-service-stop-all")
                                    .debug_selector(|| "language-service-stop-all".into())
                                    .small()
                                    .custom(tinted_ghost_variant(colors.danger, colors.ink, cx))
                                    .disabled(stop_all_disabled)
                                    .icon(lsp_stop_icon(stop_all_color, 12.))
                                    .label(t!("lsp.stop_all"))
                                    .on_click(move |_, _, cx| {
                                        _ = stop_workspace.update(cx, |this, cx| {
                                            for key in &stoppable_keys {
                                                this.control_registry_service(key, false, cx);
                                            }
                                        });
                                    }),
                            ),
                    )
            });

            let header_title = if let Some(host) = domain.host_label() {
                format!("{} · {host}", t!("common.language_server"))
            } else {
                t!("common.language_server").into_owned()
            };
            let inlay_hints = self.config.current().editor.inlay_hints;
            let inlay_workspace = workspace.clone();
            panel
                .child(
                    h_flex()
                        .min_w_0()
                        .justify_between()
                        .gap_2()
                        .px(px(4.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_semibold()
                                .text_size(px(13.))
                                .child(header_title),
                        )
                        .child(
                            div()
                                .id("language-service-summary")
                                .flex_shrink_0()
                                .text_color(summary_color)
                                .debug_selector({
                                    let summary = summary.clone();
                                    move || format!("language-service-summary: {summary}")
                                })
                                .child(summary),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| "language-service-memory-bar".into())
                        .w_full()
                        .h(px(2.5))
                        .rounded(px(2.))
                        .bg(colors.border.opacity(0.65))
                        .overflow_hidden()
                        .when(bar_ratio > 0.0, |track| {
                            track.child(
                                div()
                                    .h_full()
                                    .w(relative(bar_ratio))
                                    .rounded(px(2.))
                                    .bg(bar_color),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .debug_selector(|| "language-service-inlay-hints-row".into())
                        .px(px(4.))
                        .py_1()
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.45))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(colors.ink)
                                .child(t!("menu.inlay_hints")),
                        )
                        .child(
                            Switch::new("language-service-inlay-hints")
                                .small()
                                .checked(inlay_hints)
                                .on_click(move |&checked, window, cx| {
                                    _ = inlay_workspace.update(cx, |this, cx| {
                                        this.update_config_setting(
                                            |draft| draft.editor.inlay_hints = checked,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(rows)
                .children(footer)
        }
    }

    fn language_service_program(&self, key: &ServerKey, cx: &App) -> String {
        let rkey = self.registry_key(key);
        self.registry_service_program(&rkey, cx)
    }

    fn registry_service_program(&self, rkey: &RegistryKey, cx: &App) -> String {
        let key = &rkey.key;
        let service = cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey));
        match &key.server {
            ServiceServer::Builtin(server) => {
                if key.remote
                    || matches!(
                        service,
                        Some(
                            LanguageService::Setup(_)
                                | LanguageService::Session {
                                    managed: Some(_),
                                    ..
                                }
                        )
                    )
                {
                    server.name().to_owned()
                } else {
                    server.local_display_name_for_root(
                        &self.lsp.startup_lsp.server(*server).command,
                        &key.root,
                    )
                }
            }
            ServiceServer::External(server) => server.server.command.clone(),
            ServiceServer::Worktree(server) => server.0.entry.server.command.clone(),
        }
    }

    fn language_service_row(
        &self,
        rkey: &RegistryKey,
        in_current_window: bool,
        name: String,
        memory: Option<ProcessMemory>,
        control: ServiceControlState,
        workspace: &WeakEntity<Self>,
        focus: &FocusHandle,
        colors: Palette,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let key = &rkey.key;
        let status = self.registry_service_state(rkey, cx);
        let service = cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey));
        let progress = service
            .and_then(LanguageService::client)
            .and_then(Client::progress);
        let signal = status.signal(progress.is_some());
        let (glyph, color) = signal.style(colors, cx);
        let state = progress
            .as_ref()
            .filter(|_| status == ServiceStatus::Ready)
            .map(|progress| {
                if progress.title.is_empty() {
                    t!("lsp.working").into_owned()
                } else {
                    progress.title.clone()
                }
            })
            .unwrap_or_else(|| status.label().into_owned());

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        rkey.hash(&mut hasher);
        let row_id = hasher.finish();
        let ssh_host = rkey.domain.host_label().map(str::to_owned).or_else(|| {
            self.repository
                .as_ref()
                .and_then(|repo| repo.ssh.as_ref())
                .filter(|_| key.remote)
                .map(|ssh| ssh.target().host.clone())
        });
        let root = paths::display(&key.root);
        let server_id = key.server_id();
        let selector = format!("language-service-row:{server_id}:{root}");
        let short_root = if in_current_window {
            self.repository
                .as_ref()
                .and_then(|repo| key.root.strip_prefix(&repo.root).ok())
                .map(|relative| {
                    if relative.as_os_str().is_empty() {
                        ".".into()
                    } else {
                        paths::display(relative)
                    }
                })
                .unwrap_or_else(|| root.clone())
        } else {
            root.clone()
        };
        let location = ssh_host
            .map(|host| format!("{short_root} · {host}"))
            .unwrap_or(short_root);
        let current = in_current_window && self.active_language_service_key() == Some(key);
        let memory = memory_label(memory.map(|sample| sample.bytes));
        let mut accessibility_label = format!("{name} · {location} · {state} · {memory}");
        if current {
            accessibility_label.push_str(" · ");
            accessibility_label.push_str(&t!("lsp.current_file"));
        }

        let detail_key = rkey.clone();
        let detail_workspace = workspace.clone();
        let detail_focus = focus.clone();
        let open_detail: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
            _ = detail_workspace.update(cx, |this, cx| {
                if let Some(panel) = &mut this.lsp.lsp_panel {
                    panel.selected = Some(detail_key.clone());
                    detail_focus.focus(window, cx);
                    cx.notify();
                }
            });
        });

        let restart_tint = if control.running {
            colors.accent
        } else {
            cx.theme().success
        };
        let restart_color = action_icon_color(control.start_disabled, restart_tint, colors);
        let stop_color = action_icon_color(control.stop_disabled, colors.danger, colors);
        let restart_tooltip: SharedString = if control.running {
            t!("lsp.restart_server", server = &name).into_owned().into()
        } else {
            t!("lsp.start_server", server = &name).into_owned().into()
        };
        let stop_tooltip: SharedString = t!("lsp.stop_server", server = &name).into_owned().into();
        let restart_selector = format!("language-service-row-restart:{server_id}:{root}");
        let stop_selector = format!("language-service-row-stop:{server_id}:{root}");
        let restart_key = rkey.clone();
        let stop_key = rkey.clone();
        let restart_workspace = workspace.clone();
        let stop_workspace = workspace.clone();

        h_flex()
            .w_full()
            .h(px(40.))
            .px(px(4.))
            .gap(px(2.))
            .rounded(px(5.))
            .items_center()
            .hover(|s| s.bg(colors.hover))
            .child(
                quiet_button(row_id)
                    .custom(transparent_row_variant(colors.ink, cx))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px_0()
                    .accessibility_label(accessibility_label)
                    .debug_selector(move || selector.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(icon(glyph, color, 13.))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_semibold()
                                                    .text_color(colors.ink)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(colors.muted)
                                                    .debug_selector({
                                                        let memory = memory.clone();
                                                        move || {
                                                            format!("language-service-row-memory: {memory}")
                                                        }
                                                    })
                                                    .child(memory),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap_1()
                                            .text_size(px(11.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(colors.muted)
                                                    .child(location),
                                            )
                                            .when(current, |row| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_color(colors.accent)
                                                        .debug_selector(|| {
                                                            "language-service-current".into()
                                                        })
                                                        .child(t!("lsp.current_file")),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(relative(0.32))
                                    .truncate()
                                    .text_color(color)
                                    .child(state),
                            ),
                    )
                    .on_click({
                        let open_detail = open_detail.clone();
                        move |_, window, cx| open_detail(window, cx)
                    }),
            )
            .when(control.controllable, |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(px(2.))
                        .items_center()
                        .child(
                            action_button(("language-service-row-restart", row_id))
                                .custom(tinted_ghost_variant(restart_tint, colors.ink, cx))
                                .with_size(px(22.))
                                .size(px(22.))
                                .p_0()
                                .rounded(px(5.))
                                .icon_size(px(12.))
                                .disabled(control.start_disabled)
                                .icon(lsp_restart_icon(control.running, restart_color, 12.))
                                .accessibility_label(restart_tooltip.clone())
                                .tooltip(restart_tooltip)
                                .debug_selector(move || restart_selector.clone())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    _ = restart_workspace.update(cx, |this, cx| {
                                        this.control_registry_service(&restart_key, true, cx);
                                    });
                                }),
                        )
                        .child(
                            action_button(("language-service-row-stop", row_id))
                                .custom(tinted_ghost_variant(colors.danger, colors.ink, cx))
                                .with_size(px(22.))
                                .size(px(22.))
                                .p_0()
                                .rounded(px(5.))
                                .icon_size(px(12.))
                                .disabled(control.stop_disabled)
                                .icon(lsp_stop_icon(stop_color, 12.))
                                .accessibility_label(stop_tooltip.clone())
                                .tooltip(stop_tooltip)
                                .debug_selector(move || stop_selector.clone())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    _ = stop_workspace.update(cx, |this, cx| {
                                        this.control_registry_service(&stop_key, false, cx);
                                    });
                                }),
                        ),
                )
            })
            .child(
                div()
                    .id(("language-service-row-chevron", row_id))
                    .flex_shrink_0()
                    .h_full()
                    .pl(px(2.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(icon(IconName::ChevronRight, colors.muted, 12.))
                    .on_click(move |_, window, cx| open_detail(window, cx)),
            )
    }

    fn language_service_detail(
        &self,
        rkey: &RegistryKey,
        workspace: WeakEntity<Self>,
        colors: Palette,
        cx: &App,
    ) -> Div {
        let key = &rkey.key;
        let status = self.registry_service_state(rkey, cx);
        let control = self.registry_service_control_state(rkey, cx);
        let service = cx.try_global::<LspRegistry>().and_then(|r| r.get(rkey));
        let setup = match service {
            Some(LanguageService::Setup(setup)) => Some(setup),
            _ => None,
        };
        let managed = match service {
            Some(LanguageService::Session { managed, .. }) => managed.as_ref(),
            _ => None,
        };
        let version = match service {
            Some(LanguageService::Session { client, .. }) => client
                .server_version()
                .or_else(|| managed.map(|tool| tool.version.clone())),
            _ => setup.map(|setup| setup.version().to_owned()),
        };
        let memory = memory_label(
            self.language_service_memory(rkey, cx)
                .map(|sample| sample.bytes),
        );
        let program = self.registry_service_program(rkey, cx);
        let name = service_name(&program).to_owned();
        let service_label = version.as_deref().map_or_else(
            || program.clone(),
            |version| format!("{program} · {version}"),
        );
        let root_display = paths::display(&key.root);
        let ssh_host = rkey.domain.host_label().map(str::to_owned).or_else(|| {
            self.repository
                .as_ref()
                .and_then(|repo| repo.ssh.as_ref())
                .filter(|_| key.remote)
                .map(|ssh| ssh.target().host.clone())
        });
        let progress = service
            .and_then(LanguageService::client)
            .and_then(Client::progress);
        let startup_output = (status == ServiceStatus::StartingSlow)
            .then(|| {
                service
                    .and_then(LanguageService::client)
                    .and_then(Client::stderr_tail)
            })
            .flatten();
        let status_label = status.label();
        let last_error_text = if let Some(setup) = setup {
            setup.error(cx)
        } else if let ServiceStatus::Failed(error) = &status {
            Some(error.clone())
        } else {
            None
        };
        let copy_info_text = format_service_info(ServiceInfoSnapshot {
            name: &name,
            version: version.as_deref(),
            program: &program,
            status: status_label.as_ref(),
            memory: &memory,
            root: &root_display,
            ssh_host: ssh_host.as_deref(),
            last_error: last_error_text.as_deref(),
        });

        let mut panel = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .when(version.is_some(), |el| {
                                        el.flex_shrink_0().max_w(relative(0.65))
                                    })
                                    .truncate()
                                    .font_semibold()
                                    .text_size(px(14.))
                                    .text_color(colors.ink)
                                    .debug_selector(move || {
                                        format!("language-service-server: {service_label}")
                                    })
                                    .child(name.clone()),
                            )
                            .when_some(version, |title, version| {
                                let full_version = version.clone();
                                title.child(
                                    div()
                                        .id("language-service-version")
                                        .debug_selector(|| "language-service-version".into())
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(colors.muted)
                                        .managed_tooltip(move |window, cx| {
                                            Tooltip::new(full_version.clone()).build(window, cx)
                                        })
                                        .child(version),
                                )
                            }),
                    )
                    .child(
                        compact_icon_button(
                            "copy-language-service-info",
                            IconName::Copy,
                            t!("lsp.copy_info"),
                        )
                        .flex_shrink_0()
                        .debug_selector(|| "copy-language-service-info".into())
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                copy_info_text.clone(),
                            ));
                            toast::info(window, cx, t!("messages.copied"));
                        }),
                    ),
            )
            .when(program != name, |panel| {
                panel.child(service_detail(t!("lsp.server"), program, colors))
            })
            .child(service_detail(t!("lsp.status"), status_label, colors))
            .child(service_detail_columns(
                div().child(t!("lsp.memory_rss")),
                h_flex().child(
                    div()
                        .id("language-service-memory")
                        .debug_selector(|| "language-service-memory".into())
                        .managed_tooltip(|window, cx| {
                            Tooltip::new(t!("lsp.memory_rss_hint").into_owned()).build(window, cx)
                        })
                        .child(memory),
                ),
                colors,
            ))
            .child(service_detail(t!("lsp.project_root"), root_display, colors))
            .when_some(ssh_host.as_deref(), |panel, host| {
                panel.child(service_detail(
                    t!("common.ssh_host"),
                    host.to_owned(),
                    colors,
                ))
            })
            .when_some(progress, |panel, progress| {
                let label = progress_label(&progress);
                panel.child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .bg(colors.soft)
                        .debug_selector(|| "language-service-detail-progress".into())
                        .child(progress_circle(
                            "language-service-detail-progress-circle",
                            &progress,
                            &label,
                            colors,
                        ))
                        .child(div().min_w_0().whitespace_normal().child(label))
                        .when_some(progress.percentage, |row, percentage| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(colors.muted)
                                    .child(format!("{percentage}%")),
                            )
                        }),
                )
            });

        let rkey = rkey.clone();
        let server_key = rkey.key.clone();
        if let Some(setup) = setup {
            panel = panel
                .children(setup.progress_panel(cx, colors))
                .when_some(setup.error(cx), |panel, error| {
                    panel.child(last_error(error, colors))
                })
                .when(
                    matches!(
                        status,
                        ServiceStatus::NotInstalled | ServiceStatus::InstallFailed
                    ),
                    |panel| {
                        panel.child(
                            action_button("install-language-service")
                                .debug_selector(|| "install-language-service".into())
                                .small()
                                .secondary()
                                .label(if status == ServiceStatus::InstallFailed {
                                    t!("lsp.retry_install")
                                } else {
                                    t!("lsp.install")
                                })
                                .on_click(move |_, _, cx| {
                                    _ = workspace.update(cx, |this, cx| {
                                        this.install_language_service_tools(&server_key, cx);
                                    });
                                }),
                        )
                    },
                );
        } else if status.controls() {
            let stop_workspace = workspace.clone();
            let stop_key = rkey.clone();
            let start_tint = if control.running {
                colors.accent
            } else {
                cx.theme().success
            };
            let start_icon_color = action_icon_color(control.start_disabled, start_tint, colors);
            let stop_icon_color = action_icon_color(control.stop_disabled, colors.danger, colors);
            let is_slow_startup = status == ServiceStatus::StartingSlow;
            panel = panel
                .when_some(
                    match status {
                        ServiceStatus::Failed(error) => Some(error),
                        _ => None,
                    },
                    |panel, error| panel.child(last_error(error, colors)),
                )
                .when(is_slow_startup, |panel| {
                    panel.child(slow_startup_notice(startup_output, colors))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            action_button("start-language-service")
                                .debug_selector(|| "start-language-service".into())
                                .small()
                                .secondary()
                                .disabled(control.start_disabled)
                                .icon(lsp_restart_icon(control.running, start_icon_color, 12.))
                                .label(if control.running {
                                    t!("lsp.restart")
                                } else {
                                    t!("lsp.start")
                                })
                                .tooltip(t!("lsp.shared_server"))
                                .on_click(move |_, _, cx| {
                                    _ = workspace.update(cx, |this, cx| {
                                        this.control_registry_service(&rkey, true, cx);
                                    });
                                }),
                        )
                        .child(
                            action_button("stop-language-service")
                                .debug_selector(|| "stop-language-service".into())
                                .small()
                                .custom(tinted_ghost_variant(colors.danger, colors.ink, cx))
                                .disabled(control.stop_disabled)
                                .icon(lsp_stop_icon(stop_icon_color, 12.))
                                .label(t!("lsp.stop"))
                                .tooltip(t!("lsp.shared_server"))
                                .on_click(move |_, _, cx| {
                                    _ = stop_workspace.update(cx, |this, cx| {
                                        this.control_registry_service(&stop_key, false, cx);
                                    });
                                }),
                        ),
                );
        }
        panel
    }
}

#[derive(Clone, Copy)]
struct ServiceControlState {
    controllable: bool,
    running: bool,
    starting: bool,
    start_disabled: bool,
    stop_disabled: bool,
}

struct ServiceInfoSnapshot<'a> {
    name: &'a str,
    version: Option<&'a str>,
    program: &'a str,
    status: &'a str,
    memory: &'a str,
    root: &'a str,
    ssh_host: Option<&'a str>,
    last_error: Option<&'a str>,
}

fn format_service_info(info: ServiceInfoSnapshot<'_>) -> String {
    let mut lines = Vec::with_capacity(7);
    let title = match info.version {
        Some(version) => format!("{} {version}", info.name),
        None => info.name.to_owned(),
    };
    lines.push(title);
    if info.program != info.name {
        lines.push(format!("{}: {}", t!("lsp.server"), info.program));
    }
    lines.push(format!("{}: {}", t!("lsp.status"), info.status));
    lines.push(format!("{}: {}", t!("lsp.memory_rss"), info.memory));
    lines.push(format!("{}: {}", t!("lsp.project_root"), info.root));
    if let Some(host) = info.ssh_host {
        lines.push(format!("{}: {host}", t!("common.ssh_host")));
    }
    if let Some(error) = info.last_error {
        lines.push(format!("{}: {error}", t!("lsp.last_error")));
    }
    lines.join("\n")
}

fn lsp_stop_icon(color: Hsla, size: f32) -> Icon {
    Icon::default()
        .data(include_bytes!("icons/lsp-stop.svg").as_slice())
        .text_color(color)
        .with_size(px(size))
}

fn lsp_restart_icon(running: bool, color: Hsla, size: f32) -> Icon {
    icon(
        if running {
            IconName::RefreshCw
        } else {
            IconName::Play
        },
        color,
        size,
    )
}

fn action_icon_color(disabled: bool, enabled_color: Hsla, colors: Palette) -> Hsla {
    if disabled {
        colors.muted.opacity(0.4)
    } else {
        enabled_color
    }
}

fn tinted_ghost_variant(tint: Hsla, foreground: Hsla, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .foreground(foreground)
        .hover(tint.opacity(0.14))
        .active(tint.opacity(0.22))
}

fn transparent_row_variant(foreground: Hsla, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx).foreground(foreground)
}

fn service_name(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

fn memory_label(bytes: Option<u64>) -> String {
    bytes
        .map(super::format_binary_size)
        .unwrap_or_else(|| "—".into())
}

fn total_memory(samples: impl Iterator<Item = ProcessMemory>) -> Option<u64> {
    samples
        .map(|sample| sample.bytes)
        .reduce(u64::saturating_add)
}

fn progress_label(progress: &ServerProgress) -> SharedString {
    match progress
        .message
        .as_deref()
        .filter(|message| !message.is_empty())
    {
        Some(message) => format!("{} · {message}", progress.title).into(),
        None => progress.title.clone().into(),
    }
}

fn progress_circle(
    id: &'static str,
    progress: &ServerProgress,
    label: &SharedString,
    colors: Palette,
) -> ProgressCircle {
    ProgressCircle::new(id)
        .small()
        .flex_shrink_0()
        .color(colors.accent)
        .accessibility_label(label.clone())
        .loading(progress.percentage.is_none())
        .value(progress.percentage.unwrap_or_default() as f32)
}

fn slow_startup_notice(output: Option<String>, colors: Palette) -> impl IntoElement {
    let preview = output.as_deref().map(truncate_startup_output);
    v_flex()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(colors.soft)
        .text_color(colors.warning)
        .debug_selector(|| "language-service-slow-startup".into())
        .child(
            h_flex()
                .justify_between()
                .child(div().font_semibold().child(t!("lsp.starting_slow_title")))
                .when_some(output, |header, full_output| {
                    header.child(
                        compact_icon_button(
                            "copy-lsp-startup-output",
                            IconName::Copy,
                            t!("lsp.copy_output"),
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(full_output.clone()));
                        }),
                    )
                }),
        )
        .child(
            div()
                .whitespace_normal()
                .child(t!("lsp.starting_slow_detail")),
        )
        .when_some(preview, |panel, preview| {
            panel.child(
                div()
                    .text_xs()
                    .text_color(colors.muted)
                    .whitespace_normal()
                    .debug_selector(|| "language-service-startup-output".into())
                    .child(preview),
            )
        })
}

fn truncate_startup_output(output: &str) -> String {
    const MAX_LINES: usize = 6;
    const MAX_CHARS: usize = 600;
    let mut lines: Vec<&str> = output
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() > MAX_LINES {
        lines.drain(..lines.len() - MAX_LINES);
    }
    let joined = lines.join("\n");
    let char_count = joined.chars().count();
    if char_count > MAX_CHARS {
        let skipped: String = joined.chars().skip(char_count - MAX_CHARS).collect();
        format!("…{skipped}")
    } else {
        joined
    }
}

fn last_error(error: String, colors: Palette) -> impl IntoElement {
    let error: SharedString = error.into();
    v_flex()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(colors.soft)
        .text_color(colors.warning)
        .child(
            h_flex()
                .justify_between()
                .child(div().font_semibold().child(t!("lsp.last_error")))
                .child(
                    compact_icon_button("copy-lsp-error", IconName::Copy, t!("lsp.copy_error"))
                        .on_click({
                            let error = error.clone();
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(error.to_string()));
                            }
                        }),
                ),
        )
        .child(div().whitespace_normal().child(error))
}

fn service_detail(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    colors: Palette,
) -> Div {
    service_detail_columns(
        div().child(label.into()),
        div().whitespace_normal().child(value.into()),
        colors,
    )
}

fn service_detail_columns(label: Div, value: Div, colors: Palette) -> Div {
    h_flex()
        .items_start()
        .gap_3()
        .child(label.w(px(90.)).flex_shrink_0().text_color(colors.muted))
        .child(value.min_w_0().flex_1())
}

#[cfg(all(test, unix))]
mod completion_tests;

#[cfg(all(test, unix))]
mod configuration_tests;

#[cfg(all(test, unix))]
mod indentation_tests;

#[cfg(all(test, unix))]
mod markdown_tests;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod memory_tests;

#[cfg(test)]
mod tests {
    use super::{
        LanguageServer, Palette, ServerProject, ServiceInfoSnapshot, ServiceServer, external,
        format_service_info, last_error,
    };
    use gpui::{
        Context, IntoElement, Modifiers, ParentElement as _, Render, Styled, TestAppContext,
        TestDispatcher, Window, div, point, px,
    };
    use gpui_component::ThemeMode;
    use rust_i18n::t;
    use std::path::Path;

    #[test]
    fn formats_language_service_info_for_clipboard() {
        let info = format_service_info(ServiceInfoSnapshot {
            name: "rust-analyzer",
            version: Some("0.3.2345"),
            program: "/usr/local/bin/rust-analyzer",
            status: "Ready",
            memory: "184 MB",
            root: "/repo/crate",
            ssh_host: Some("dev-box"),
            last_error: Some("Timed out"),
        });
        assert_eq!(
            info,
            format!(
                "rust-analyzer 0.3.2345\n{}: /usr/local/bin/rust-analyzer\n{}: Ready\n{}: 184 MB\n{}: /repo/crate\n{}: dev-box\n{}: Timed out",
                t!("lsp.server"),
                t!("lsp.status"),
                t!("lsp.memory_rss"),
                t!("lsp.project_root"),
                t!("common.ssh_host"),
                t!("lsp.last_error"),
            )
        );

        let minimal = format_service_info(ServiceInfoSnapshot {
            name: "clangd",
            version: None,
            program: "clangd",
            status: "Stopped",
            memory: "—",
            root: "/repo",
            ssh_host: None,
            last_error: None,
        });
        assert_eq!(
            minimal,
            format!(
                "clangd\n{}: Stopped\n{}: —\n{}: /repo",
                t!("lsp.status"),
                t!("lsp.memory_rss"),
                t!("lsp.project_root"),
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn language_service_progress_updates_and_hides_on_completion() -> anyhow::Result<()> {
        use super::*;
        use crate::{
            config::ConfigFile,
            repository::{Location, Store},
            workspace::WorkspaceView,
        };
        use futures_lite::future::block_on;
        use gpui_component::{Root, input::Rope};
        use std::{
            fs,
            process::Command,
            time::{Duration, Instant},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repository");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let file = PathBuf::from("main.rs");
        let source = "fn main() {}\n";
        fs::write(root.join(&file), source)?;
        let script = fixture.path().join("server.py");
        fs::write(
            &script,
            include_str!("../../tests/fixtures/lsp_progress.py"),
        )?;
        let config_path = fixture.path().join("config.toml");
        fs::write(
            &config_path,
            format!("[lsp.rust]\ncommand = 'python3 -u {}'\n", script.display()),
        )?;
        let config = ConfigFile::load(Some(config_path));
        let store = std::sync::Arc::new(Store::new(fixture.path().join("state"))?);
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
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(740.), px(480.)));
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_repository(
                    Location {
                        root,
                        file: Some(file),
                    },
                    window,
                    cx,
                );
            });
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_millis(20));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let (client, document) = loop {
            draw(visual);
            if visual
                .debug_bounds("language-service-progress: Fetching")
                .is_some()
            {
                break visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    let file = view.active_file().unwrap();
                    let key = &file.server_project.as_ref().unwrap().key;
                    let LanguageService::Session { client, .. } = view
                        .language_service(key, cx)
                        .expect("Expected a running language server")
                    else {
                        panic!("Expected a running language server");
                    };
                    (
                        client.clone(),
                        file.language_server.as_ref().unwrap().document.clone(),
                    )
                });
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "Timed out waiting for the Fetching indicator"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(client.progress().unwrap().percentage, None);

        let right_status_bounds = |visual: &mut VisualTestContext| {
            [
                "status-file-language",
                "status-file-encoding",
                "status-file-controls",
            ]
            .map(|selector| visual.debug_bounds(selector).unwrap())
        };
        let right_status = right_status_bounds(visual);
        let path_bounds = visual.debug_bounds("status-file-path").unwrap();
        let progress_left = visual
            .debug_bounds("language-service-progress")
            .unwrap()
            .left();
        let gap = visual.update(|window, _| window.rem_size() * 0.75);
        assert!((progress_left - path_bounds.right() - gap).abs() <= px(1.));
        for (label, percentage) in [
            (
                "language-service-progress: Fetching · Blocking waiting for file lock on package cache",
                None,
            ),
            ("language-service-progress: Indexing", Some(20)),
            ("language-service-progress: Indexing · 12/25", Some(48)),
            (
                "language-service-progress: Fetching · cargo metadata: finished",
                None,
            ),
        ] {
            block_on(document.hover(Rope::from(source), 0))?;
            draw(visual);
            let bounds = visual
                .debug_bounds(label)
                .unwrap_or_else(|| panic!("Missing {label}"));
            assert!(bounds.size.width > px(0.));
            assert_eq!(client.progress().unwrap().percentage, percentage);
            let progress_bounds = visual.debug_bounds("language-service-progress").unwrap();
            assert_eq!(progress_bounds.left(), progress_left);
            assert!(progress_bounds.right() <= right_status[0].left());
            assert_eq!(visual.debug_bounds("status-file-path"), Some(path_bounds));
            assert_eq!(right_status_bounds(visual), right_status);
        }
        block_on(document.hover(Rope::from(source), 0))?;
        draw(visual);
        assert!(client.progress().is_none());
        assert_eq!(client.state(), SessionState::Ready);
        assert!(visual.debug_bounds("language-service-progress").is_none());
        assert_eq!(visual.debug_bounds("status-file-path"), Some(path_bounds));
        assert_eq!(right_status_bounds(visual), right_status);
        Ok(())
    }

    #[test]
    fn copies_the_full_language_server_error() {
        const ERROR: &str =
            "LSP initialization was interrupted: Invalid LSP message header\nServer stderr";

        struct ErrorCard;
        impl Render for ErrorCard {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(312.)).child(last_error(
                    ERROR.into(),
                    Palette::for_mode(ThemeMode::Light),
                ))
            }
        }

        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let (_, visual) = cx.add_window_view(|_, _| ErrorCard);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.simulate_click(point(px(292.), px(20.)), Modifiers::default());
        assert_eq!(
            visual.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some(ERROR.to_owned()),
        );
    }

    fn connect_lsp_resolve_helper(
        worktree: &Path,
        remote_lsp: Vec<external::ExternalLsp>,
    ) -> anyhow::Result<crate::remote::SshSession> {
        use crate::remote::{SshSession, SshTarget};
        let lsp_file = worktree.join(".remote-lsp.json");
        std::fs::write(&lsp_file, serde_json::to_vec(&remote_lsp)?)?;
        let mut helper =
            std::process::Command::new(if cfg!(windows) { "python" } else { "python3" });
        helper
            .arg("-u")
            .arg("-c")
            .arg(
                r#"
import json
from pathlib import Path
import struct
import sys

root = Path(sys.argv[1])
entries = json.loads(Path(sys.argv[2]).read_bytes())
builtin_all = [
    ("rust-analyzer", {".rs": "rust"}, "Rust"),
    ("clangd", {".c": "c", ".cpp": "cpp"}, "Clangd"),
    ("tsc", {".ts": "typescript", ".tsx": "typescriptreact", ".js": "javascript"}, "TypeScript"),
    ("pylsp", {".py": "python"}, "Python"),
    ("vue-language-server", {".vue": "vue"}, "Vue"),
    ("vscode-html-language-server", {".html": "html"}, "Html"),
    ("json", {".json": "json"}, "Json"),
    ("tombi", {".toml": "toml"}, "Tombi"),
    ("yaml", {".yaml": "yaml"}, "Yaml"),
    ("marksman", {".md": "markdown"}, "Marksman"),
    ("lean4", {".lean": "lean4"}, "Lean"),
]

def match_entry(entry, file_name, lang):
    langs = entry.get("languages", {})
    best = None
    for suffix, lang_id in langs.items():
        if file_name.endswith(suffix) and (lang is None or lang == lang_id):
            if best is None or len(suffix) > best[1]:
                best = (lang_id, len(suffix))
    if best is None and lang is not None:
        for lang_id in langs.values():
            if lang_id == lang:
                return (lang_id, 0)
    return best

def select_external(file_name, lang, worktree_ids):
    selected = None
    for entry in entries:
        if entry.get("disabled"):
            continue
        if entry["id"] in worktree_ids:
            continue
        matched = match_entry(entry, file_name, lang)
        if matched is not None:
            lang_id, length = matched
            if selected is None or length > selected[2]:
                selected = (entry, lang_id, length)
    return (selected[0], selected[1]) if selected is not None else None

reader = sys.stdin.buffer
writer = sys.stdout.buffer
while header := reader.read(4):
    call = json.loads(reader.read(struct.unpack(">I", header)[0]))
    req = call["request"]
    if "Hello" in req:
        reply = {"Ok": req["Hello"]}
    elif "ExternalLspRoot" in req:
        server_id, _ = req["ExternalLspRoot"]
        found = next((e for e in entries if not e.get("disabled") and e["id"] == server_id), None)
        reply = {"Ok": str(root)} if found is not None else {"Err": f"Unknown external language server {server_id}"}
    elif "RemoteLspProject" in req or "RemoteLspProjectForLanguage" in req:
        if "RemoteLspProject" in req:
            file_path, excluded, worktree_ids = req["RemoteLspProject"]
            lang = None
        else:
            file_path, excluded, worktree_ids, lang = req["RemoteLspProjectForLanguage"]
        file_name = Path(file_path).name
        ext = select_external(file_name, lang, worktree_ids)
        if ext is not None:
            server, lang_id = ext
            sanitized = dict(server)
            srv = dict(sanitized.get("server", {}))
            srv["args"] = []
            srv["env"] = {}
            sanitized["server"] = srv
            reply = {"Ok": {"External": {"server": sanitized, "root": str(root), "language_id": lang_id}}}
        else:
            disabled_ids = {e["id"] for e in entries if e.get("disabled")}
            excluded_variants = set(excluded)
            for bid, _, variant in builtin_all:
                if bid in disabled_ids:
                    excluded_variants.add(variant)
            project = None
            for _, suffixes, variant in builtin_all:
                if variant in excluded_variants:
                    continue
                for suffix, lang_id in suffixes.items():
                    if (lang is None and file_name.endswith(suffix)) or (lang is not None and lang == lang_id):
                        project = {"Builtin": {"server": variant, "root": str(root), "language_id": lang_id}}
                        break
                if project is not None:
                    break
            reply = {"Ok": project}
    else:
        reply = {"Err": f"Unexpected request: {req}"}
    data = json.dumps({"id": call["id"], "result": reply}).encode()
    writer.write(struct.pack(">I", len(data)) + data)
    writer.flush()
"#,
            )
            .arg(worktree)
            .arg(&lsp_file);
        SshSession::connect_test_helper(
            SshTarget {
                host: "fixture".into(),
                port: None,
                path: worktree.to_owned(),
            },
            helper,
        )
    }

    fn make_external_lsp(
        id: &str,
        suffix: &str,
        lang: &str,
        init_opt: Option<&str>,
        disabled: bool,
    ) -> external::ExternalLsp {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "languages": { suffix: lang },
            "disabled": disabled,
            "server": {
                "command": if disabled { "" } else { id },
                "initializationOptions": init_opt.map(|tag| serde_json::json!({"origin": tag})).unwrap_or(serde_json::Value::Null),
            }
        }))
        .unwrap()
    }

    #[test]
    fn ssh_lsp_resolution_prefers_remote_external_and_falls_back_to_local_or_builtin()
    -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;

        // 1. Remote external LSP resolves with empty local entries.
        let remote_only = connect_lsp_resolve_helper(
            &root,
            vec![make_external_lsp(
                "remote-ext",
                ".ex",
                "exlang",
                Some("remote"),
                false,
            )],
        )?;
        let resolved = ServerProject::resolve_with_local(
            Some(&remote_only),
            &root,
            Path::new("main.ex"),
            None,
            None,
            Vec::new(),
        )
        .unwrap();
        assert!(resolved.key.is_remote());
        assert_eq!(resolved.key.server_id(), "remote-ext");
        assert_eq!(resolved.language_id, "exlang");

        // 2. Remote external LSP wins over conflicting local external LSP (different ID and same ID).
        let remote_conflict = connect_lsp_resolve_helper(
            &root,
            vec![
                make_external_lsp("remote-ext", ".ex", "exlang", Some("remote"), false),
                make_external_lsp("shared-ext", ".shx", "shxlang", Some("remote"), false),
            ],
        )?;
        let local_entries = vec![
            make_external_lsp("local-ext", ".ex", "exlang", Some("local"), false),
            make_external_lsp("shared-ext", ".shx", "shxlang", Some("local"), false),
        ];
        let diff_id = ServerProject::resolve_with_local(
            Some(&remote_conflict),
            &root,
            Path::new("main.ex"),
            None,
            None,
            local_entries.clone(),
        )
        .unwrap();
        assert_eq!(diff_id.key.server_id(), "remote-ext");

        let same_id = ServerProject::resolve_with_local(
            Some(&remote_conflict),
            &root,
            Path::new("main.shx"),
            None,
            None,
            local_entries,
        )
        .unwrap();
        assert_eq!(same_id.key.server_id(), "shared-ext");
        match &same_id.key.server {
            ServiceServer::External(server) => {
                assert_eq!(server.server.initialization_options["origin"], "remote");
            }
            _ => panic!("expected external server"),
        }

        // 3. Remote external LSP wins even when local has disabled: true for a built-in/same ID.
        let remote_over_local_disabled = connect_lsp_resolve_helper(
            &root,
            vec![make_external_lsp(
                "rust-analyzer",
                ".rs",
                "rust",
                Some("remote"),
                false,
            )],
        )?;
        let local_disabled = vec![make_external_lsp(
            "rust-analyzer",
            ".rs",
            "rust",
            None,
            true,
        )];
        let resolved = ServerProject::resolve_with_local(
            Some(&remote_over_local_disabled),
            &root,
            Path::new("lib.rs"),
            None,
            None,
            local_disabled,
        )
        .unwrap();
        assert_eq!(resolved.key.server_id(), "rust-analyzer");
        assert!(matches!(resolved.key.server, ServiceServer::External(_)));

        // 4. Local external LSP fallback works when remote RemoteLspProject returns None
        //    and remote ExternalLspRoot succeeds for that ID (e.g. remote registers ID on another suffix).
        let remote_fallback_host = connect_lsp_resolve_helper(
            &root,
            vec![make_external_lsp(
                "local-fallback",
                ".other",
                "other",
                None,
                false,
            )],
        )?;
        let local_fallback = vec![make_external_lsp(
            "local-fallback",
            ".fb",
            "fblang",
            Some("local"),
            false,
        )];
        let resolved = ServerProject::resolve_with_local(
            Some(&remote_fallback_host),
            &root,
            Path::new("app.fb"),
            None,
            None,
            local_fallback,
        )
        .unwrap();
        assert_eq!(resolved.key.server_id(), "local-fallback");
        assert_eq!(resolved.language_id, "fblang");

        // 5. Local external LSP not registered on remote falls back to remote built-in LSP instead of None.
        let remote_plain = connect_lsp_resolve_helper(&root, Vec::new())?;
        let local_unregistered = vec![make_external_lsp(
            "only-local-rs",
            ".rs",
            "rust",
            None,
            false,
        )];
        let resolved = ServerProject::resolve_with_local(
            Some(&remote_plain),
            &root,
            Path::new("lib.rs"),
            None,
            None,
            local_unregistered,
        )
        .unwrap();
        assert_eq!(resolved.key.server_id(), "rust-analyzer");
        assert!(matches!(
            resolved.key.server,
            ServiceServer::Builtin(LanguageServer::Rust)
        ));

        // 6. Remote disabled: true suppresses both built-in and local fallback.
        let remote_disabled = connect_lsp_resolve_helper(
            &root,
            vec![make_external_lsp(
                "rust-analyzer",
                ".rs",
                "rust",
                None,
                true,
            )],
        )?;
        let local_enabled_rs = vec![make_external_lsp(
            "rust-analyzer",
            ".rs",
            "rust",
            None,
            false,
        )];
        assert!(
            ServerProject::resolve_with_local(
                Some(&remote_disabled),
                &root,
                Path::new("lib.rs"),
                None,
                None,
                local_enabled_rs,
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn newline_server_handles_objc_and_tombi_json_launch_options_include_schemas()
    -> anyhow::Result<()> {
        use super::*;
        use crate::{
            config::ConfigFile,
            language::worktree::{CONFIG_PATH, WorktreeLsp},
            repository::Store,
            session::WorkspaceView,
        };
        use gpui_component::Root;

        for lang in ["c", "cpp", "objective-c", "objective-cpp"] {
            let project = ServerProject {
                key: ServerKey {
                    server: ServiceServer::Builtin(LanguageServer::Clangd),
                    root: PathBuf::from("/repo"),
                    remote: false,
                },
                language_id: lang.into(),
            };
            assert!(matches!(
                project.newline_server(),
                Some(NewlineServer::OnType)
            ));
        }

        let fixture = tempfile::tempdir()?;
        let config_dir = fixture.path().join("cfg");
        std::fs::create_dir(&config_dir)?;
        let config_path = config_dir.join("config.toml");
        std::fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let lsp_config = fixture.path().join("lsp.json");
        std::fs::write(
            &lsp_config,
            r#"{"json":{"schemas":[{"fileMatch":["custom.json"],"schema":{"type":"object"}}]}}"#,
        )?;
        let worktree_dir = fixture.path().join("worktree");
        std::fs::create_dir(&worktree_dir)?;
        std::fs::write(
            worktree_dir.join(CONFIG_PATH),
            r#"{"lsp":[{"id":"json","command":"vscode-json-language-server --stdio"}]}"#,
        )?;
        let worktree_lsp = WorktreeLsp::load(&worktree_dir, |server| {
            (std::process::Command::new(server.id()), false)
        })?;
        let worktree_server = worktree_lsp.entry("json").unwrap().clone();

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let _ = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();

        workspace.update(&mut app, |ws, _| {
            let tombi_local = ServerKey {
                server: ServiceServer::Builtin(LanguageServer::Tombi),
                root: config_dir.clone(),
                remote: false,
            };
            let tombi_opts =
                ws.server_launch_options_with_lsp_config(&tombi_local, None, Some(&lsp_config));
            assert!(
                tombi_opts
                    .startup_notifications
                    .iter()
                    .any(|(method, _)| method == "tombi/associateSchema"),
                "local tombi should receive schema notification"
            );

            let tombi_remote = ServerKey {
                server: ServiceServer::Builtin(LanguageServer::Tombi),
                root: config_dir.clone(),
                remote: true,
            };
            let tombi_remote_opts =
                ws.server_launch_options_with_lsp_config(&tombi_remote, None, Some(&lsp_config));
            assert!(tombi_remote_opts.startup_notifications.is_empty());

            let json_key = ServerKey {
                server: ServiceServer::Builtin(LanguageServer::Json),
                root: config_dir.clone(),
                remote: false,
            };
            let custom_lsp = fixture.path().join("custom-lsp.json");
            let json_opts =
                ws.server_launch_options_with_lsp_config(&json_key, None, Some(&custom_lsp));
            let schemas = json_opts
                .workspace
                .as_ref()
                .and_then(|v| v.get("json"))
                .and_then(|v| v.get("schemas"))
                .and_then(|v| v.as_array())
                .expect("json.schemas merged into workspace settings");
            assert!(schemas.iter().any(|entry| {
                entry.get("url")
                    == Some(&serde_json::json!("stroll://schemas/worktree.schema.json"))
            }));
            assert!(schemas.iter().any(|entry| {
                entry.get("url") == Some(&serde_json::json!("stroll://schemas/lsp.schema.json"))
                    && entry
                        .get("fileMatch")
                        .and_then(|m| m.as_array())
                        .is_some_and(|matches| {
                            matches
                                .iter()
                                .any(|v| v.as_str() == Some("**/custom-lsp.json"))
                        })
            }));

            let worktree_json = ServerKey {
                server: ServiceServer::Worktree(WorktreeTarget(Arc::new(worktree_server))),
                root: config_dir.clone(),
                remote: false,
            };
            let wt_opts =
                ws.server_launch_options_with_lsp_config(&worktree_json, None, Some(&custom_lsp));
            assert!(
                wt_opts
                    .workspace
                    .as_ref()
                    .and_then(|v| v.pointer("/json/schemas"))
                    .is_some()
            );
        });
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn slow_startup_shows_status_stderr_and_allows_user_stop() -> anyhow::Result<()> {
        use super::*;
        use crate::{
            config::ConfigFile,
            repository::{Location, Store},
            workspace::WorkspaceView,
        };
        use gpui_component::Root;
        use std::{
            fs,
            process::Command,
            time::{Duration, Instant},
        };

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repository");
        fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let file = PathBuf::from("main.rs");
        fs::write(root.join(&file), "fn main() {}\n")?;
        let pid_file = fixture.path().join("pid");
        let sigterm_marker = fixture.path().join("sigterm");
        let script = fixture.path().join("slow_server.py");
        fs::write(
            &script,
            r#"
import os, signal, sys, time
pid_file, marker = sys.argv[1], sys.argv[2]
def on_term(signum, frame):
    with open(marker, "w") as f:
        f.write("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
tmp_pid = pid_file + ".tmp"
with open(tmp_pid, "w") as f:
    f.write(str(os.getpid()))
os.replace(tmp_pid, pid_file)
stream = sys.stdin.buffer
header = stream.readline()
if header:
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    stream.read(length)
sys.stderr.write("info: downloading toolchain\n")
sys.stderr.flush()
while True:
    time.sleep(0.1)
"#,
        )?;
        let config_path = fixture.path().join("config.toml");
        fs::write(
            &config_path,
            format!(
                "[lsp.rust]\ncommand = 'python3 -u {} {} {}'\n",
                script.display(),
                pid_file.display(),
                sigterm_marker.display(),
            ),
        )?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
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
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(860.), px(540.)));
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.lsp.slow_startup_delay_override = Some(Duration::from_millis(50));
                workspace.open_repository(
                    Location {
                        root,
                        file: Some(file),
                    },
                    window,
                    cx,
                );
            });
        });

        let draw = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_millis(20));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        let slow_bounds = loop {
            draw(visual);
            if let Some(bounds) = visual.debug_bounds("language-service-slow-startup-status") {
                break bounds;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "Timed out waiting for slow startup status indicator"
            );
            std::thread::sleep(Duration::from_millis(10));
        };

        visual.simulate_click(slow_bounds.center(), Modifiers::default());
        draw(visual);

        assert!(
            visual
                .debug_bounds("language-service-slow-startup")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("language-service-startup-output")
                .is_some()
        );
        let stop_bounds = visual
            .debug_bounds("stop-language-service")
            .expect("stop-language-service button should be visible");

        visual.simulate_click(stop_bounds.center(), Modifiers::default());

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            draw(visual);
            let stopped = visual.update(|_, cx| {
                let view = workspace.read(cx);
                let key = &view
                    .active_file()
                    .unwrap()
                    .server_project
                    .as_ref()
                    .unwrap()
                    .key;
                matches!(
                    view.language_service(key, cx),
                    Some(LanguageService::Session { client, .. })
                        if client.state() == SessionState::Stopped
                )
            });
            if stopped {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "Timed out waiting for server to stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(
            visual
                .debug_bounds("language-service-slow-startup-status")
                .is_none()
        );
        assert!(sigterm_marker.exists(), "expected graceful SIGTERM on stop");
        Ok(())
    }
}

#[cfg(test)]
mod worktree_tests;
