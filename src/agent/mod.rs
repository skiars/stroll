pub(crate) mod agy_bridge;
pub(crate) mod discovery;

#[cfg(feature = "desktop")]
pub(crate) mod acp;
#[cfg(feature = "desktop")]
pub(crate) mod pi;
#[cfg(feature = "desktop")]
pub(crate) mod protocol;
#[cfg(feature = "desktop")]
pub(crate) mod session_index;
#[cfg(feature = "desktop")]
pub(crate) mod transport;

#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, path::PathBuf};

#[cfg(feature = "desktop")]
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(feature = "desktop")]
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Protocol spoken by a configured coding agent backend.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentProtocol {
    #[default]
    PiRpc,
    Acp,
}

/// Configured coding agent profile.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct AgentProfile {
    pub id: String,
    pub label: String,
    pub protocol: AgentProtocol,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[allow(dead_code)]
impl AgentProfile {
    /// Built-in default profile for `pi --mode rpc`.
    pub(crate) fn builtin_pi() -> Self {
        Self {
            id: "pi".into(),
            label: "Pi".into(),
            protocol: AgentProtocol::PiRpc,
            command: "pi".into(),
            args: vec!["--mode".into(), "rpc".into()],
            env: BTreeMap::new(),
        }
    }

    /// Preset ACP profile for Antigravity (`agy acp`).
    pub(crate) fn preset_antigravity() -> Self {
        Self {
            id: "agy".into(),
            label: "Antigravity".into(),
            protocol: AgentProtocol::Acp,
            command: "agy".into(),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
        }
    }

    /// Preset ACP profile for Codex (`codex-acp`).
    pub(crate) fn preset_codex() -> Self {
        Self {
            id: "codex".into(),
            label: "Codex".into(),
            protocol: AgentProtocol::Acp,
            command: "codex-acp".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    /// Returns all built-in ACP preset profiles.
    pub(crate) fn acp_presets() -> Vec<Self> {
        vec![Self::preset_antigravity(), Self::preset_codex()]
    }
}

/// `[agent]` configuration section in `config.toml`.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct AgentSettings {
    pub default: String,
    pub font_size: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, AgentProfile>,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            default: "pi".into(),
            font_size: 13.,
            profiles: BTreeMap::new(),
        }
    }
}

#[allow(dead_code)]
impl AgentSettings {
    /// Returns whether profile definitions or the default profile selection changed.
    pub(crate) fn profiles_changed(&self, other: &Self) -> bool {
        self.default != other.default || self.profiles != other.profiles
    }

    /// Returns the effective agent profiles, always including the built-in `pi` profile
    /// unless explicitly overridden under `profiles["pi"]`.
    pub(crate) fn effective_profiles(&self) -> Vec<AgentProfile> {
        let mut merged = BTreeMap::new();
        merged.insert("pi".to_owned(), AgentProfile::builtin_pi());

        for (key, configured) in &self.profiles {
            let mut profile = configured.clone();
            if profile.id.trim().is_empty() {
                profile.id = key.clone();
            }
            if profile.label.trim().is_empty() {
                profile.label = profile.id.clone();
            }
            if key == "pi" && profile.command.trim().is_empty() {
                profile.command = "pi".into();
                if profile.args.is_empty() {
                    profile.args = vec!["--mode".into(), "rpc".into()];
                }
            }
            merged.insert(key.clone(), profile);
        }

        merged.into_values().collect()
    }

    pub(crate) fn profile(&self, id: &str) -> Option<AgentProfile> {
        self.effective_profiles()
            .into_iter()
            .find(|profile| profile.id == id)
    }

    pub(crate) fn default_profile(&self) -> AgentProfile {
        self.profile(&self.default)
            .or_else(|| self.effective_profiles().into_iter().next())
            .unwrap_or_else(AgentProfile::builtin_pi)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn for_remote(&self, remote: &RemoteAgentConfig) -> Self {
        let mut resolved = Self {
            default: String::new(),
            font_size: self.font_size,
            profiles: remote.profiles.clone(),
        };
        let default = remote
            .default
            .as_deref()
            .filter(|id| resolved.profile(id).is_some())
            .or_else(|| {
                resolved
                    .profile(&self.default)
                    .map(|_| self.default.as_str())
            })
            .unwrap_or("pi")
            .to_owned();
        resolved.default = default;
        resolved
    }
}

/// `[agent]` configuration fetched from a remote SSH host's `config.toml`.
#[cfg(feature = "desktop")]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RemoteAgentConfig {
    pub default: Option<String>,
    pub profiles: BTreeMap<String, AgentProfile>,
}

/// Probe result describing whether an agent executable is available on a host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct AgentProbeResult {
    pub profile_id: String,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Lightweight summary of a persisted agent session discovered on disk.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct AgentSessionSummary {
    pub id: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub title: String,
    pub updated_at_ms: u64,
    pub message_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_name: Option<String>,
    pub is_main_worktree: bool,
}

/// Launch specification for starting a local or remote agent session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct AgentLaunch {
    pub repository: PathBuf,
    pub cwd: PathBuf,
    pub profile: AgentProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_path: Option<PathBuf>,
}

/// Computes effective CLI arguments for `launch`, ensuring `--mode rpc` and
/// `--session <path>` for Pi RPC profiles.
pub(crate) fn launch_args(launch: &AgentLaunch) -> Vec<String> {
    let mut args = launch.profile.args.clone();
    if launch.profile.protocol == AgentProtocol::PiRpc {
        if !args
            .iter()
            .any(|arg| arg == "--mode" || arg.starts_with("--mode="))
        {
            args.push("--mode".into());
            args.push("rpc".into());
        }
        if let Some(session_path) = &launch.session_path
            && !args
                .iter()
                .any(|arg| arg == "--session" || arg.starts_with("--session="))
        {
            args.push("--session".into());
            args.push(session_path.to_string_lossy().into_owned());
        }
    }
    args
}

/// Execution boundary ensuring remote repositories never probe, list, or spawn locally.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) enum AgentEndpoint {
    Local,
    Remote(Arc<crate::remote::SshSession>),
}

#[cfg(feature = "desktop")]
#[allow(dead_code)]
impl AgentEndpoint {
    pub(crate) fn from_repository(repository: &crate::repository::Repository) -> Self {
        match &repository.ssh {
            Some(ssh) => Self::Remote(Arc::new(ssh.clone())),
            None => Self::Local,
        }
    }

    pub(crate) fn probe_profiles(
        &self,
        profiles: &[AgentProfile],
    ) -> Result<Vec<AgentProbeResult>> {
        match self {
            Self::Local => {
                let env = crate::process::shell_environment();
                Ok(discovery::probe_profiles(profiles, env.as_deref()))
            }
            Self::Remote(ssh) => ssh.probe_agents(profiles),
        }
    }

    pub(crate) fn list_sessions(
        &self,
        worktree_roots: &[(PathBuf, Option<String>, bool)],
    ) -> Result<Vec<AgentSessionSummary>> {
        match self {
            Self::Local => {
                let env = crate::process::shell_environment();
                Ok(discovery::list_pi_sessions(worktree_roots, env.as_deref()))
            }
            Self::Remote(ssh) => {
                let remote_roots: Vec<(PathBuf, Option<String>, bool)> = worktree_roots
                    .iter()
                    .map(|(root, name, is_main)| {
                        let remote_path = crate::remote::SshTarget::parse(root)
                            .ok()
                            .flatten()
                            .map_or_else(|| root.clone(), |target| target.path);
                        (remote_path, name.clone(), *is_main)
                    })
                    .collect();
                ssh.list_agent_sessions(&remote_roots)
            }
        }
    }

    pub(crate) fn delete_session(&self, path: &Path) -> Result<()> {
        match self {
            Self::Local => {
                let env = crate::process::shell_environment();
                discovery::delete_pi_session_file(path, env.as_deref())
            }
            // Remote SSH helper deletion is omitted to preserve stroll-remote wire compatibility.
            Self::Remote(_) => Ok(()),
        }
    }

    pub(crate) fn start_driver(
        &self,
        launch: AgentLaunch,
    ) -> Result<Arc<dyn protocol::AgentDriver>> {
        let launch = match self {
            Self::Local => launch,
            Self::Remote(_) => normalize_remote_launch(launch),
        };
        match launch.profile.protocol {
            AgentProtocol::PiRpc => Ok(Arc::new(pi::PiDriver::start(self.clone(), launch)?)),
            AgentProtocol::Acp => Ok(Arc::new(acp::AcpDriver::start(self.clone(), launch)?)),
        }
    }
}

#[cfg(feature = "desktop")]
pub(super) fn normalize_remote_launch(mut launch: AgentLaunch) -> AgentLaunch {
    if let Ok(Some(target)) = crate::remote::SshTarget::parse(&launch.repository) {
        launch.repository = target.path;
    }
    if let Ok(Some(target)) = crate::remote::SshTarget::parse(&launch.cwd) {
        launch.cwd = target.path;
    }
    launch
}

/// Handle to a running agent session owned by `ProjectAgentHub`.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct AgentSessionHandle {
    pub id: u64,
    pub project_key: PathBuf,
    pub worktree_root: PathBuf,
    pub profile: AgentProfile,
    pub endpoint: AgentEndpoint,
    pub driver: Arc<dyn protocol::AgentDriver>,
}

/// Project-scoped registry keeping agent sessions alive across worktree and view switches.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
#[derive(Clone, Default)]
pub(crate) struct ProjectAgentHub {
    inner: Arc<Mutex<BTreeMap<u64, AgentSessionHandle>>>,
    next_id: Arc<AtomicU64>,
    acp_pool: Arc<acp::AcpProcessPool>,
}

#[cfg(feature = "desktop")]
#[allow(dead_code)]
impl ProjectAgentHub {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn acp_pool(&self) -> &Arc<acp::AcpProcessPool> {
        &self.acp_pool
    }

    pub(crate) fn shutdown_pooled_processes(&self) {
        self.acp_pool.shutdown_all();
    }

    /// Canonical project key (`common_dir`) shared across all worktrees of a repository.
    pub(crate) fn project_key(repository: &crate::repository::Repository) -> PathBuf {
        repository.common_dir.clone()
    }

    pub(crate) fn start_session(
        &self,
        project_key: PathBuf,
        endpoint: AgentEndpoint,
        launch: AgentLaunch,
    ) -> Result<AgentSessionHandle> {
        let worktree_root = launch.cwd.clone();
        let profile = launch.profile.clone();
        let driver: Arc<dyn protocol::AgentDriver> = match profile.protocol {
            AgentProtocol::PiRpc => endpoint.start_driver(launch)?,
            AgentProtocol::Acp => Arc::new(self.acp_pool.start_session(endpoint.clone(), launch)?),
        };
        Ok(self.insert(project_key, worktree_root, profile, endpoint, driver))
    }

    pub(crate) fn insert(
        &self,
        project_key: PathBuf,
        worktree_root: PathBuf,
        profile: AgentProfile,
        endpoint: AgentEndpoint,
        driver: Arc<dyn protocol::AgentDriver>,
    ) -> AgentSessionHandle {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let handle = AgentSessionHandle {
            id,
            project_key,
            worktree_root,
            profile,
            endpoint,
            driver,
        };
        self.inner.lock().unwrap().insert(id, handle.clone());
        handle
    }

    pub(crate) fn get(&self, id: u64) -> Option<AgentSessionHandle> {
        self.inner.lock().unwrap().get(&id).cloned()
    }

    pub(crate) fn sessions_for_project(&self, project_key: &Path) -> Vec<AgentSessionHandle> {
        self.inner
            .lock()
            .unwrap()
            .values()
            .filter(|handle| handle.project_key == project_key)
            .cloned()
            .collect()
    }

    pub(crate) fn remove(&self, id: u64) -> Option<AgentSessionHandle> {
        self.inner.lock().unwrap().remove(&id)
    }

    pub(crate) fn remove_project(&self, project_key: &Path) -> Vec<AgentSessionHandle> {
        let mut sessions = self.inner.lock().unwrap();
        let ids: Vec<u64> = sessions
            .iter()
            .filter_map(|(id, handle)| (handle.project_key == project_key).then_some(*id))
            .collect();
        ids.into_iter()
            .filter_map(|id| sessions.remove(&id))
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }
}
