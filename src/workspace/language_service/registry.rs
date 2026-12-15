use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, EntityId, Global, SharedString,
    Task, WeakEntity,
};
use gpui_component::notification::NotificationType;
use rust_i18n::t;

use crate::{
    config::LspMemoryGuard,
    lsp::{LanguageProcess, ProcessMemory, SessionState},
    process_memory::{HostMemory, host_memory},
    remote::{RemoteMemorySnapshot, Request, SshSession},
};

use super::{
    super::{
        app_coordinator::AppCoordinator,
        toast::{self, Message, MessageAction},
    },
    LanguageService, ServerKey, Workspace,
    guard::{
        DomainBudget, GuardLevel, PauseReason, ServerSample, compute_domain_budget, evaluate_guard,
    },
};

const NORMAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
const FAST_POLL_INTERVAL: Duration = Duration::from_millis(400);
const FAST_GROWTH_BYTES_PER_SEC: u64 = 50 * 1024 * 1024;
const ADMISSION_HEADROOM_BYTES: u64 = 256 * 1024 * 1024;
const TOAST_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::workspace) enum MemoryDomain {
    Local,
    Remote(String),
}

impl MemoryDomain {
    pub(super) fn host_label(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(host) => Some(host.as_str()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(in crate::workspace) struct RegistryKey {
    pub(super) key: ServerKey,
    pub(super) domain: MemoryDomain,
}

#[derive(Clone)]
pub(in crate::workspace) struct WindowAttachment {
    pub workspace: WeakEntity<Workspace>,
    pub window_handle: AnyWindowHandle,
    pub open_docs: usize,
    pub has_active_file: bool,
    pub recency_seq: u64,
    pub is_active_window: bool,
}

pub(in crate::workspace) struct RegistryEntry {
    pub id: usize,
    pub(in crate::workspace) service: LanguageService,
    pub program: String,
    pub ssh_host: Option<String>,
    pub attachments: HashMap<EntityId, WindowAttachment>,
    pub last_used: Instant,
    pub memory: Option<(LanguageProcess, ProcessMemory)>,
    pub peak_memory: u64,
    pub prev_sample: Option<(Instant, u64)>,
    pub fast_growth: bool,
}

#[derive(Clone)]
pub(super) struct DomainState {
    pub last_host: Option<HostMemory>,
    pub budget: DomainBudget,
    pub last_toast_at: Option<Instant>,
}

impl Default for DomainState {
    fn default() -> Self {
        Self {
            last_host: None,
            budget: DomainBudget::fallback(0, LspMemoryGuard::Auto, None),
            last_toast_at: None,
        }
    }
}

pub(in crate::workspace) struct LspRegistry {
    next_id: usize,
    pub(in crate::workspace) entries: HashMap<RegistryKey, RegistryEntry>,
    pub(super) retiring: Vec<(String, MemoryDomain, async_channel::Receiver<()>)>,
    pub(super) domains: HashMap<MemoryDomain, DomainState>,
    monitor: Option<Task<()>>,
    quit_hook_registered: bool,
    #[cfg(test)]
    pub(super) host_memory_overrides: HashMap<MemoryDomain, HostMemory>,
    #[cfg(test)]
    pub(super) process_memory_overrides: HashMap<RegistryKey, ProcessMemory>,
}

impl Global for LspRegistry {}

impl Default for LspRegistry {
    fn default() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
            retiring: Vec::new(),
            domains: HashMap::new(),
            monitor: None,
            quit_hook_registered: false,
            #[cfg(test)]
            host_memory_overrides: HashMap::new(),
            #[cfg(test)]
            process_memory_overrides: HashMap::new(),
        }
    }
}

impl LspRegistry {
    pub(in crate::workspace) fn ensure(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        let need_hook = !cx.global::<Self>().quit_hook_registered;
        if need_hook {
            cx.global_mut::<Self>().quit_hook_registered = true;
            cx.on_app_quit(|cx| {
                let receivers = if cx.has_global::<Self>() {
                    cx.update_global::<Self, _>(|registry, _| registry.stop_all_on_quit())
                } else {
                    Vec::new()
                };
                async move {
                    for stopped in receivers {
                        _ = stopped.recv().await;
                    }
                }
            })
            .detach();
        }
    }

    fn stop_all_on_quit(&mut self) -> Vec<async_channel::Receiver<()>> {
        self.monitor = None;
        let mut receivers = Vec::new();
        for (_, entry) in self.entries.drain() {
            if let LanguageService::Session { client, .. } = entry.service {
                client.stop();
                receivers.push(client.stopped());
            }
        }
        for (_, _, stopped) in self.retiring.drain(..) {
            receivers.push(stopped);
        }
        receivers
    }

    pub(super) fn get(&self, key: &RegistryKey) -> Option<&LanguageService> {
        self.entries.get(key).map(|entry| &entry.service)
    }

    pub(super) fn memory_for(&self, key: &RegistryKey) -> Option<ProcessMemory> {
        #[cfg(test)]
        if let Some(memory) = self.process_memory_overrides.get(key)
            && self
                .entries
                .get(key)
                .and_then(|e| e.service.client())
                .is_some_and(|c| matches!(c.state(), SessionState::Starting | SessionState::Ready))
        {
            return Some(*memory);
        }
        let entry = self.entries.get(key)?;
        let client = entry.service.client()?;
        if !matches!(client.state(), SessionState::Starting | SessionState::Ready) {
            return None;
        }
        let current = client.memory_process()?;
        let (process, memory) = entry.memory.as_ref()?;
        (process == &current).then_some(*memory)
    }

    pub(super) fn domain_budget(
        &self,
        domain: &MemoryDomain,
        guard: LspMemoryGuard,
        limit_mb: Option<u64>,
    ) -> DomainBudget {
        let used = self.domain_used_bytes(domain);
        let prev = self
            .domains
            .get(domain)
            .map(|state| state.budget.level)
            .unwrap_or(GuardLevel::Normal);
        #[cfg(test)]
        if let Some(&host) = self.host_memory_overrides.get(domain) {
            return compute_domain_budget(host, used, guard, limit_mb, prev);
        }
        if let Some(host) = self
            .domains
            .get(domain)
            .and_then(|state| state.last_host)
            .or_else(|| (*domain == MemoryDomain::Local).then(host_memory).flatten())
        {
            compute_domain_budget(host, used, guard, limit_mb, prev)
        } else {
            DomainBudget::fallback(used, guard, limit_mb)
        }
    }

    pub(super) fn domain_used_bytes(&self, domain: &MemoryDomain) -> u64 {
        self.entries
            .iter()
            .filter(|(k, _)| &k.domain == domain)
            .filter_map(|(k, _)| self.memory_for(k).map(|sample| sample.bytes))
            .fold(0_u64, u64::saturating_add)
    }

    pub(super) fn total_used_bytes_all_domains(&self) -> u64 {
        self.entries
            .keys()
            .filter_map(|k| self.memory_for(k).map(|sample| sample.bytes))
            .fold(0_u64, u64::saturating_add)
    }

    pub(super) fn take_retiring_barriers(
        &mut self,
        server_id: &str,
        domain: &MemoryDomain,
    ) -> Vec<async_channel::Receiver<()>> {
        self.retiring.retain(|(_, _, stopped)| !stopped.is_closed());
        self.retiring
            .iter()
            .filter_map(|(id, dom, stopped)| {
                (id == server_id && dom == domain).then(|| stopped.clone())
            })
            .collect()
    }

    pub(super) fn insert_service(
        &mut self,
        key: RegistryKey,
        service: LanguageService,
        program: String,
        ssh_host: Option<String>,
        attachment: Option<(EntityId, WindowAttachment)>,
    ) {
        let now = Instant::now();
        if let Some(entry) = self.entries.get_mut(&key) {
            if let LanguageService::Session { client, .. } = &entry.service {
                client.stop();
                self.retiring.push((
                    key.key.server_id().to_owned(),
                    key.domain.clone(),
                    client.stopped(),
                ));
            }
            entry.service = service;
            if !program.is_empty() {
                entry.program = program;
            }
            if ssh_host.is_some() {
                entry.ssh_host = ssh_host;
            }
            entry.last_used = now;
            entry.memory = None;
            entry.prev_sample = None;
            entry.fast_growth = false;
            if let Some((id, att)) = attachment {
                entry.attachments.insert(id, att);
            }
        } else {
            let id = self.next_id;
            self.next_id += 1;
            let mut attachments = HashMap::new();
            if let Some((ws_id, att)) = attachment {
                attachments.insert(ws_id, att);
            }
            self.entries.insert(
                key,
                RegistryEntry {
                    id,
                    service,
                    program,
                    ssh_host,
                    attachments,
                    last_used: now,
                    memory: None,
                    peak_memory: 0,
                    prev_sample: None,
                    fast_growth: false,
                },
            );
        }
    }

    pub(super) fn sync_workspace_attachments(
        &mut self,
        workspace_id: EntityId,
        workspace: WeakEntity<Workspace>,
        window_handle: AnyWindowHandle,
        recency: &HashMap<EntityId, (bool, u64)>,
        files_by_key: HashMap<RegistryKey, (usize, bool, String, Option<String>)>,
    ) {
        let now = Instant::now();
        let (is_active_window, recency_seq) =
            recency.get(&workspace_id).copied().unwrap_or((true, 0));

        for (key, entry) in &mut self.entries {
            entry
                .attachments
                .retain(|_, att| att.workspace.upgrade().is_some());
            if let Some((open_docs, has_active_file, program, ssh_host)) = files_by_key.get(key) {
                if !program.is_empty() {
                    entry.program = program.clone();
                }
                if ssh_host.is_some() {
                    entry.ssh_host = ssh_host.clone();
                }
                if *open_docs > 0 {
                    entry.last_used = now;
                }
                entry.attachments.insert(
                    workspace_id,
                    WindowAttachment {
                        workspace: workspace.clone(),
                        window_handle,
                        open_docs: *open_docs,
                        has_active_file: *has_active_file,
                        recency_seq,
                        is_active_window,
                    },
                );
            } else if let Some(att) = entry.attachments.get_mut(&workspace_id) {
                att.open_docs = 0;
                att.has_active_file = false;
                att.window_handle = window_handle;
                att.is_active_window = is_active_window;
                att.recency_seq = recency_seq;
            }
            for (id, att) in &mut entry.attachments {
                if let Some(&(active, seq)) = recency.get(id) {
                    att.is_active_window = active;
                    att.recency_seq = seq;
                }
            }
        }
    }

    pub(super) fn detach_workspace(
        &mut self,
        workspace_id: EntityId,
        domain_filter: Option<&MemoryDomain>,
    ) -> Vec<RegistryKey> {
        let mut stopped_keys = Vec::new();
        let keys: Vec<_> = self.entries.keys().cloned().collect();
        for key in keys {
            if domain_filter.is_some_and(|dom| &key.domain != dom) {
                continue;
            }
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            entry.attachments.remove(&workspace_id);
            entry
                .attachments
                .retain(|_, att| att.workspace.upgrade().is_some());
            if entry.attachments.is_empty() {
                if let Some(entry) = self.entries.remove(&key) {
                    if let LanguageService::Session { client, .. } = entry.service {
                        client.stop();
                        self.retiring.push((
                            key.key.server_id().to_owned(),
                            key.domain.clone(),
                            client.stopped(),
                        ));
                    }
                    stopped_keys.push(key);
                }
            }
        }
        stopped_keys
    }

    pub(super) fn try_admit(
        &mut self,
        key: &RegistryKey,
        guard: LspMemoryGuard,
        limit_mb: Option<u64>,
        recency: &HashMap<EntityId, (bool, u64)>,
    ) -> (
        Result<(), PauseReason>,
        Vec<(WeakEntity<Workspace>, RegistryKey)>,
    ) {
        let mut notify_targets = Vec::new();
        let mut budget = self.domain_budget(&key.domain, guard, limit_mb);
        if budget.level != GuardLevel::Critical
            && budget.available_host_bytes
                >= budget
                    .reserve_bytes
                    .saturating_add(ADMISSION_HEADROOM_BYTES)
        {
            return (Ok(()), notify_targets);
        }

        // Attempt to evict Tier 0 (0-doc) & Tier 1 (background window) servers before rejecting.
        let now = Instant::now();
        let samples = self.domain_samples(&key.domain, recency);
        let plan = evaluate_guard(&budget, &samples, now, guard);
        for decision in plan.evict {
            if matches!(
                decision.reason,
                PauseReason::Idle | PauseReason::BackgroundMemory
            ) && let Some((evicted_key, workspaces)) =
                self.pause_by_id(decision.id, decision.reason)
            {
                for ws in workspaces {
                    notify_targets.push((ws, evicted_key.clone()));
                }
            }
        }

        budget = self.domain_budget(&key.domain, guard, limit_mb);
        if budget.available_host_bytes < budget.reserve_bytes {
            return (
                Err(PauseReason::MemoryGuard {
                    reason: SharedString::from(format!(
                        "available {} < reserve {}",
                        crate::workspace::format_binary_size(budget.available_host_bytes),
                        crate::workspace::format_binary_size(budget.reserve_bytes)
                    )),
                    peak_bytes: budget.used_lsp_bytes,
                }),
                notify_targets,
            );
        }
        (Ok(()), notify_targets)
    }

    pub(super) fn has_releasable_background(
        &self,
        active_workspace: EntityId,
        domain: &MemoryDomain,
    ) -> bool {
        self.entries.iter().any(|(key, entry)| {
            &key.domain == domain
                && matches!(entry.service, LanguageService::Session { .. })
                && !entry
                    .attachments
                    .get(&active_workspace)
                    .is_some_and(|att| att.has_active_file)
        })
    }

    pub(super) fn stop_key(&mut self, key: &RegistryKey) -> Vec<WeakEntity<Workspace>> {
        let Some(entry) = self.entries.remove(key) else {
            return Vec::new();
        };
        if let LanguageService::Session { client, .. } = entry.service {
            client.stop();
            self.retiring.push((
                key.key.server_id().to_owned(),
                key.domain.clone(),
                client.stopped(),
            ));
        }
        entry
            .attachments
            .into_values()
            .map(|att| att.workspace)
            .collect()
    }

    pub(super) fn set_restart_flag(&mut self, key: &RegistryKey, flag: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(key)
            && let LanguageService::Session { restart, .. } = &mut entry.service
        {
            *restart = flag;
            true
        } else {
            false
        }
    }

    pub(in crate::workspace) fn detach_workspace_in_app(workspace_id: EntityId, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let affected = cx.update_global::<Self, _>(|registry, _| {
            let stopped = registry.detach_workspace(workspace_id, None);
            if stopped.is_empty() {
                return Vec::new();
            }
            let mut seen = HashSet::new();
            registry
                .entries
                .values()
                .flat_map(|entry| entry.attachments.values().map(|att| att.workspace.clone()))
                .filter(|ws| seen.insert(ws.entity_id()))
                .collect()
        });
        if !affected.is_empty() {
            cx.defer(move |cx| {
                for ws in affected {
                    _ = ws.update(cx, |this, cx| this.on_lsp_registry_changed(cx));
                }
            });
        }
    }

    pub(in crate::workspace) fn evaluate_in_app(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|registry, cx| {
            registry.evaluate_now(cx);
        });
    }

    pub(super) fn release_background(
        &mut self,
        active_workspace: EntityId,
        domain: &MemoryDomain,
    ) -> Vec<(WeakEntity<Workspace>, RegistryKey)> {
        let mut affected = Vec::new();
        let keys: Vec<_> = self
            .entries
            .keys()
            .filter(|k| &k.domain == domain)
            .cloned()
            .collect();
        for key in keys {
            let Some(entry) = self.entries.get(&key) else {
                continue;
            };
            let is_active_file_here = entry
                .attachments
                .get(&active_workspace)
                .is_some_and(|att| att.has_active_file);
            if is_active_file_here {
                continue;
            }
            if matches!(entry.service, LanguageService::Session { .. }) {
                let reason = if entry
                    .attachments
                    .get(&active_workspace)
                    .is_some_and(|att| att.open_docs > 0)
                {
                    PauseReason::Manual
                } else {
                    PauseReason::BackgroundMemory
                };
                if let Some((evicted_key, workspaces)) = self.pause_entry(&key, reason) {
                    for ws in workspaces {
                        affected.push((ws, evicted_key.clone()));
                    }
                }
            }
        }
        affected
    }

    pub(super) fn pause_entry(
        &mut self,
        key: &RegistryKey,
        reason: PauseReason,
    ) -> Option<(RegistryKey, Vec<WeakEntity<Workspace>>)> {
        let entry = self.entries.get_mut(key)?;
        if let LanguageService::Session { client, .. } = &entry.service {
            client.stop();
            self.retiring.push((
                key.key.server_id().to_owned(),
                key.domain.clone(),
                client.stopped(),
            ));
        } else {
            return None;
        }
        entry.service = LanguageService::Paused(reason);
        entry.memory = None;
        entry.prev_sample = None;
        entry.fast_growth = false;
        let workspaces: Vec<_> = entry
            .attachments
            .values()
            .map(|att| att.workspace.clone())
            .collect();
        Some((key.clone(), workspaces))
    }

    fn pause_by_id(
        &mut self,
        id: usize,
        reason: PauseReason,
    ) -> Option<(RegistryKey, Vec<WeakEntity<Workspace>>)> {
        let key = self
            .entries
            .iter()
            .find_map(|(k, entry)| (entry.id == id).then(|| k.clone()))?;
        self.pause_entry(&key, reason)
    }

    fn domain_samples(
        &self,
        domain: &MemoryDomain,
        recency: &HashMap<EntityId, (bool, u64)>,
    ) -> Vec<ServerSample> {
        self.entries
            .iter()
            .filter(|(k, entry)| {
                &k.domain == domain && matches!(entry.service, LanguageService::Session { .. })
            })
            .filter_map(|(k, entry)| {
                let client = entry.service.client()?;
                let state = client.state();
                if !matches!(state, SessionState::Starting | SessionState::Ready) {
                    return None;
                }
                let memory_bytes = self.memory_for(k).map_or(0, |m| m.bytes);
                let mut open_docs = 0_usize;
                let mut has_active_window = false;
                let mut is_active_tab = false;
                let mut newest_seq = 0_u64;
                for (ws_id, att) in &entry.attachments {
                    open_docs += att.open_docs;
                    let (active_win, seq) = recency
                        .get(ws_id)
                        .copied()
                        .unwrap_or((att.is_active_window, att.recency_seq));
                    if active_win {
                        has_active_window = true;
                        if att.has_active_file {
                            is_active_tab = true;
                        }
                    }
                    newest_seq = newest_seq.max(seq);
                }
                Some(ServerSample {
                    id: entry.id,
                    memory_bytes,
                    open_docs,
                    has_active_window,
                    is_active_tab,
                    newest_window_seq: newest_seq,
                    last_used: entry.last_used,
                    is_starting: state == SessionState::Starting,
                })
            })
            .collect()
    }

    pub(super) fn has_live_sessions(&self) -> bool {
        self.entries.values().any(|entry| {
            entry
                .service
                .client()
                .is_some_and(|c| matches!(c.state(), SessionState::Starting | SessionState::Ready))
        })
    }

    pub(super) fn ensure_monitor(&mut self, cx: &mut App) {
        if self.monitor.is_some() || !self.has_live_sessions() {
            return;
        }
        self.monitor = Some(cx.spawn(async move |cx| {
            loop {
                let delay = Self::monitor_tick(cx).await;
                let Some(delay) = delay else {
                    _ = cx.update_global::<Self, _>(|registry, _| {
                        registry.monitor = None;
                    });
                    return;
                };
                cx.background_executor().timer(delay).await;
            }
        }));
    }

    async fn monitor_tick(cx: &mut gpui::AsyncApp) -> Option<Duration> {
        let work = cx.update_global::<Self, _>(|registry, cx| registry.prepare_sample_batch(cx))?;
        let (local_processes, remote_sessions, legacy_remotes, guard, limit_mb) = work;
        let sampled = cx
            .background_spawn(async move {
                let local_host = if ProcessMemory::SUPPORTED {
                    host_memory()
                } else {
                    None
                };
                let mut local_samples = Vec::with_capacity(local_processes.len());
                for (key, process) in local_processes {
                    if let Some(mem) = process.sample() {
                        local_samples.push((key, process, mem));
                    }
                }
                let mut remote_hosts = Vec::with_capacity(remote_sessions.len());
                let mut remote_samples = Vec::new();
                for (domain, ssh, id_map) in remote_sessions {
                    if let Ok(snapshot) =
                        ssh.call::<RemoteMemorySnapshot>(Request::LspMemorySnapshot)
                    {
                        if let Some(host) = snapshot.host {
                            remote_hosts.push((domain.clone(), host));
                        }
                        for (id, mem) in snapshot.processes {
                            if let Some((key, process)) = id_map.get(&id) {
                                remote_samples.push((key.clone(), process.clone(), mem));
                            }
                        }
                    }
                }
                for (key, process) in legacy_remotes {
                    if let Some(mem) = process.sample() {
                        remote_samples.push((key, process, mem));
                    }
                }
                (local_host, local_samples, remote_hosts, remote_samples)
            })
            .await;

        let (local_host, local_samples, remote_hosts, remote_samples) = sampled;
        cx.update_global::<Self, _>(|registry, cx| {
            let recency = AppCoordinator::workspace_recency_map(cx);
            registry.apply_samples_and_evaluate(
                local_host,
                local_samples,
                remote_hosts,
                remote_samples,
                guard,
                limit_mb,
                &recency,
                cx,
            )
        })
    }

    fn prepare_sample_batch(
        &self,
        cx: &App,
    ) -> Option<(
        Vec<(RegistryKey, LanguageProcess)>,
        Vec<(
            MemoryDomain,
            SshSession,
            HashMap<u64, (RegistryKey, LanguageProcess)>,
        )>,
        Vec<(RegistryKey, LanguageProcess)>,
        LspMemoryGuard,
        Option<u64>,
    )> {
        if !self.has_live_sessions() {
            return None;
        }
        let lsp = AppCoordinator::config(cx)
            .map(|c| c.current().lsp.clone())
            .unwrap_or_default();
        let mut local = Vec::new();
        let mut remote_batches: HashMap<
            MemoryDomain,
            (SshSession, HashMap<u64, (RegistryKey, LanguageProcess)>),
        > = HashMap::new();
        let mut legacy_remotes = Vec::new();

        for (key, entry) in &self.entries {
            let Some(client) = entry.service.client() else {
                continue;
            };
            let Some(process) = client.memory_process() else {
                continue;
            };
            match &process {
                LanguageProcess::Local(_) => local.push((key.clone(), process)),
                LanguageProcess::Remote(remote) => {
                    if remote.supports_guard()
                        && let Some(id) = remote.id()
                    {
                        let batch = remote_batches
                            .entry(key.domain.clone())
                            .or_insert_with(|| (remote.ssh().clone(), HashMap::new()));
                        batch.1.insert(id, (key.clone(), process));
                    } else {
                        legacy_remotes.push((key.clone(), process));
                    }
                }
            }
        }
        let remote_sessions = remote_batches
            .into_iter()
            .map(|(domain, (ssh, map))| (domain, ssh, map))
            .collect();
        Some((
            local,
            remote_sessions,
            legacy_remotes,
            lsp.memory_guard,
            lsp.memory_limit_mb,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_samples_and_evaluate(
        &mut self,
        local_host: Option<HostMemory>,
        local_samples: Vec<(RegistryKey, LanguageProcess, ProcessMemory)>,
        remote_hosts: Vec<(MemoryDomain, HostMemory)>,
        remote_samples: Vec<(RegistryKey, LanguageProcess, ProcessMemory)>,
        guard: LspMemoryGuard,
        limit_mb: Option<u64>,
        recency: &HashMap<EntityId, (bool, u64)>,
        cx: &mut App,
    ) -> Option<Duration> {
        let now = Instant::now();
        let mut changed_any = false;

        if let Some(host) = local_host {
            self.domains
                .entry(MemoryDomain::Local)
                .or_default()
                .last_host = Some(host);
        }
        for (domain, host) in remote_hosts {
            self.domains.entry(domain).or_default().last_host = Some(host);
        }

        for (key, process, sample) in local_samples.into_iter().chain(remote_samples) {
            if let Some(entry) = self.entries.get_mut(&key) {
                let prev_bytes = entry.memory.as_ref().map(|(_, m)| m.bytes);
                if prev_bytes != Some(sample.bytes) {
                    changed_any = true;
                }
                if let Some((prev_time, prev_val)) = entry.prev_sample {
                    let dt = now.saturating_duration_since(prev_time).as_secs_f64();
                    if dt > 0.05 {
                        let rate = sample.bytes.saturating_sub(prev_val) as f64 / dt;
                        entry.fast_growth = rate >= FAST_GROWTH_BYTES_PER_SEC as f64;
                    }
                }
                entry.prev_sample = Some((now, sample.bytes));
                entry.peak_memory = entry.peak_memory.max(sample.bytes);
                entry.memory = Some((process, sample));
            }
        }

        #[cfg(test)]
        for (domain, host) in &self.host_memory_overrides {
            self.domains.entry(domain.clone()).or_default().last_host = Some(*host);
        }

        let domains: Vec<MemoryDomain> = self
            .entries
            .keys()
            .map(|k| k.domain.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let mut reconnect_workspaces: Vec<WeakEntity<Workspace>> = Vec::new();
        let mut active_toast_alerts: Vec<(
            AnyWindowHandle,
            WeakEntity<Workspace>,
            RegistryKey,
            String,
            u64,
        )> = Vec::new();
        let mut any_fast = false;

        for domain in domains {
            let budget = self.domain_budget(&domain, guard, limit_mb);
            let samples = self.domain_samples(&domain, recency);
            let plan = evaluate_guard(&budget, &samples, now, guard);
            let state = self.domains.entry(domain.clone()).or_default();
            if state.budget != budget {
                changed_any = true;
            }
            state.budget = budget;
            if budget.level != GuardLevel::Normal {
                any_fast = true;
            }

            for decision in plan.evict {
                let Some(entry_key) = self
                    .entries
                    .iter()
                    .find_map(|(k, e)| (e.id == decision.id).then(|| k.clone()))
                else {
                    continue;
                };
                let (program_name, active_target) = {
                    let entry = &self.entries[&entry_key];
                    let name = std::path::Path::new(&entry.program)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&entry.program)
                        .to_owned();
                    let active_target = entry.attachments.values().find_map(|att| {
                        let (active_win, _) = recency
                            .get(&att.workspace.entity_id())
                            .copied()
                            .unwrap_or((att.is_active_window, att.recency_seq));
                        (active_win && att.has_active_file)
                            .then(|| (att.window_handle, att.workspace.clone()))
                    });
                    (name, active_target)
                };
                let peak_bytes = match &decision.reason {
                    PauseReason::MemoryGuard { peak_bytes, .. } => *peak_bytes,
                    _ => self.memory_for(&entry_key).map_or(0, |m| m.bytes),
                };
                let show_toast = matches!(decision.reason, PauseReason::MemoryGuard { .. })
                    && active_target.is_some()
                    && self
                        .domains
                        .get(&domain)
                        .and_then(|s| s.last_toast_at)
                        .is_none_or(|t| now.saturating_duration_since(t) >= TOAST_COOLDOWN);

                if let Some((evicted_key, workspaces)) =
                    self.pause_entry(&entry_key, decision.reason)
                {
                    changed_any = true;
                    reconnect_workspaces.extend(workspaces);
                    if show_toast && let Some((handle, ws)) = active_target {
                        self.domains
                            .entry(domain.clone())
                            .or_default()
                            .last_toast_at = Some(now);
                        active_toast_alerts.push((
                            handle,
                            ws,
                            evicted_key,
                            program_name,
                            peak_bytes,
                        ));
                    }
                }
            }
            let updated_budget = self.domain_budget(&domain, guard, limit_mb);
            self.domains.entry(domain).or_default().budget = updated_budget;
        }

        for entry in self.entries.values() {
            if entry.fast_growth
                || entry
                    .service
                    .client()
                    .is_some_and(|c| c.state() == SessionState::Starting)
            {
                any_fast = true;
            }
        }

        if changed_any || !reconnect_workspaces.is_empty() {
            let mut seen_ws = HashSet::new();
            let all_ws: Vec<_> = reconnect_workspaces
                .into_iter()
                .chain(
                    self.entries
                        .values()
                        .flat_map(|e| e.attachments.values().map(|a| a.workspace.clone())),
                )
                .filter(|ws| seen_ws.insert(ws.entity_id()))
                .collect();
            cx.defer(move |cx| {
                for ws in all_ws {
                    _ = ws.update(cx, |this, cx| {
                        this.on_lsp_registry_changed(cx);
                    });
                }
                for (handle, ws, key, program, peak) in active_toast_alerts {
                    post_memory_guard_toast(handle, ws, key, program, peak, cx);
                }
            });
        }

        if !self.has_live_sessions() {
            return None;
        }
        Some(if any_fast {
            FAST_POLL_INTERVAL
        } else {
            NORMAL_POLL_INTERVAL
        })
    }

    pub(super) fn evaluate_now(&mut self, cx: &mut App) {
        let Some((local_processes, _, _, guard, limit_mb)) = self.prepare_sample_batch(cx) else {
            return;
        };
        let local_host = if ProcessMemory::SUPPORTED {
            host_memory()
        } else {
            None
        };
        let mut local_samples = Vec::new();
        for (key, process) in local_processes {
            if let Some(mem) = process.sample() {
                local_samples.push((key, process, mem));
            }
        }
        let recency = AppCoordinator::workspace_recency_map(cx);
        _ = self.apply_samples_and_evaluate(
            local_host,
            local_samples,
            Vec::new(),
            Vec::new(),
            guard,
            limit_mb,
            &recency,
            cx,
        );
    }
}

fn post_memory_guard_toast(
    handle: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    key: RegistryKey,
    program: String,
    peak_bytes: u64,
    cx: &mut App,
) {
    let size = crate::workspace::format_binary_size(peak_bytes);
    let text = t!("lsp.guard_paused_toast", server = program, size = size).into_owned();
    let toast_key: SharedString = format!("lsp-memory-guard:{}", key.key.server_id()).into();
    let view_ws = workspace.clone();
    let resume_ws = workspace;
    let view_key = key.clone();
    let resume_key = key.key;
    _ = handle.update(cx, |_, window, cx| {
        let message = Message::new(NotificationType::Warning, text)
            .key(toast_key.clone())
            .actions(vec![
                MessageAction::new(
                    "lsp-guard-view-usage",
                    t!("lsp.guard_view_usage"),
                    false,
                    move |_, window, cx| {
                        toast::remove_key(&toast_key, window, cx);
                        _ = view_ws.update(cx, |this, cx| {
                            this.open_language_service_panel(Some(view_key.clone()), cx);
                            cx.notify();
                        });
                    },
                ),
                MessageAction::new(
                    "lsp-guard-resume",
                    t!("lsp.resume"),
                    true,
                    move |_, _, cx| {
                        _ = resume_ws.update(cx, |this, cx| {
                            this.control_language_service(&resume_key, true, cx);
                        });
                    },
                ),
            ]);
        toast::post(message, window, cx);
    });
}
