use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use super::{AgentProfile, AgentProtocol, AgentSettings, discovery};

#[test]
fn effective_profiles_includes_builtin_pi_and_applies_overrides() {
    let defaults = AgentSettings::default();
    assert_eq!(defaults.default, "pi");
    assert_eq!(defaults.font_size, 13.0);
    let mut font_only = defaults.clone();
    font_only.font_size = 18.0;
    assert!(!defaults.profiles_changed(&font_only));
    let profiles = defaults.effective_profiles();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0], AgentProfile::builtin_pi());

    let mut custom = AgentSettings::default();
    custom.profiles.insert(
        "pi".into(),
        AgentProfile {
            command: "/opt/bin/pi".into(),
            ..Default::default()
        },
    );
    custom.profiles.insert(
        "codex-acp".into(),
        AgentProfile {
            protocol: AgentProtocol::Acp,
            command: "codex-acp".into(),
            args: vec!["--stdio".into()],
            ..Default::default()
        },
    );
    let profiles = custom.effective_profiles();
    assert_eq!(profiles.len(), 2);

    let codex = custom.profile("codex-acp").unwrap();
    assert_eq!(codex.id, "codex-acp");
    assert_eq!(codex.label, "codex-acp");
    assert_eq!(codex.protocol, AgentProtocol::Acp);

    let pi = custom.profile("pi").unwrap();
    assert_eq!(pi.id, "pi");
    assert_eq!(pi.command, "/opt/bin/pi");
    assert_eq!(
        super::launch_args(&super::AgentLaunch {
            repository: PathBuf::from("/repo"),
            cwd: PathBuf::from("/repo"),
            profile: pi,
            session_path: Some(PathBuf::from("/tmp/sess.jsonl")),
        }),
        vec!["--mode", "rpc", "--session", "/tmp/sess.jsonl"]
    );
}

#[test]
fn encode_pi_cwd_matches_pi_session_directory_rule() {
    assert_eq!(
        discovery::encode_pi_cwd(Path::new("/home/gwl/Documents/code/repo-reader")),
        "--home-gwl-Documents-code-repo-reader--"
    );
    assert_eq!(
        discovery::encode_pi_cwd(Path::new(r"C:\Users\dev\repo")),
        "--C--Users-dev-repo--"
    );
    assert_eq!(discovery::encode_pi_cwd(Path::new("/")), "----");
}

#[test]
fn pi_sessions_root_respects_env_precedence() {
    let mut env = HashMap::new();
    env.insert(OsString::from("HOME"), OsString::from("/tmp/home"));
    assert_eq!(
        discovery::pi_sessions_root(Some(&env)),
        Some(PathBuf::from("/tmp/home/.pi/agent/sessions"))
    );

    env.insert(
        OsString::from("PI_CODING_AGENT_DIR"),
        OsString::from("/tmp/agent-dir"),
    );
    assert_eq!(
        discovery::pi_sessions_root(Some(&env)),
        Some(PathBuf::from("/tmp/agent-dir/sessions"))
    );

    env.insert(
        OsString::from("PI_CODING_AGENT_SESSION_DIR"),
        OsString::from("/tmp/custom-sessions"),
    );
    assert_eq!(
        discovery::pi_sessions_root(Some(&env)),
        Some(PathBuf::from("/tmp/custom-sessions"))
    );
}

#[test]
fn agent_settings_for_remote_replaces_profiles_and_resolves_default() {
    let mut local = AgentSettings {
        default: "local_only".into(),
        font_size: 16.5,
        profiles: BTreeMap::new(),
    };
    local.profiles.insert(
        "local_only".into(),
        AgentProfile {
            id: "local_only".into(),
            label: "Local Only".into(),
            protocol: AgentProtocol::Acp,
            command: "/local/bin/agent".into(),
            ..Default::default()
        },
    );
    local.profiles.insert(
        "shared".into(),
        AgentProfile {
            id: "shared".into(),
            label: "Local Shared".into(),
            protocol: AgentProtocol::Acp,
            command: "local-shared".into(),
            ..Default::default()
        },
    );

    // 1. Remote explicit default wins; local custom profiles are ignored; built-in pi is kept; local font_size preserved.
    let mut remote_profiles = BTreeMap::new();
    remote_profiles.insert(
        "remote_acp".into(),
        AgentProfile {
            id: "remote_acp".into(),
            label: "Remote ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "remote-acp".into(),
            ..Default::default()
        },
    );
    remote_profiles.insert(
        "pi".into(),
        AgentProfile {
            command: "/remote/bin/pi".into(),
            ..Default::default()
        },
    );
    let remote = super::RemoteAgentConfig {
        default: Some("remote_acp".into()),
        profiles: remote_profiles,
    };
    let resolved = local.for_remote(&remote);
    assert_eq!(resolved.font_size, 16.5);
    assert_eq!(resolved.default, "remote_acp");
    assert!(resolved.profile("local_only").is_none());
    assert!(resolved.profile("shared").is_none());
    assert_eq!(resolved.profile("pi").unwrap().command, "/remote/bin/pi");
    assert_eq!(
        resolved.profile("remote_acp").unwrap().command,
        "remote-acp"
    );

    // 2. Remote explicit default = "pi" takes priority even if local default exists in remote profiles.
    let mut local_shared_default = local.clone();
    local_shared_default.default = "shared".into();
    let mut remote_with_shared = BTreeMap::new();
    remote_with_shared.insert(
        "shared".into(),
        AgentProfile {
            id: "shared".into(),
            label: "Remote Shared".into(),
            protocol: AgentProtocol::Acp,
            command: "remote-shared".into(),
            ..Default::default()
        },
    );
    let explicit_pi_remote = super::RemoteAgentConfig {
        default: Some("pi".into()),
        profiles: remote_with_shared.clone(),
    };
    assert_eq!(
        local_shared_default.for_remote(&explicit_pi_remote).default,
        "pi"
    );

    // 3. When remote omits default, fall back to local default if present in remote profiles, else "pi".
    let omitted_default_remote = super::RemoteAgentConfig {
        default: None,
        profiles: remote_with_shared,
    };
    assert_eq!(
        local_shared_default
            .for_remote(&omitted_default_remote)
            .default,
        "shared"
    );
    assert_eq!(local.for_remote(&omitted_default_remote).default, "pi");
}

#[test]
fn list_pi_sessions_aggregates_and_sorts_across_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let sessions_root = dir.path().join("sessions");
    let main_wt = dir.path().join("repo");
    let linked_wt = dir.path().join("repo-feature");
    fs::create_dir_all(&main_wt).unwrap();
    fs::create_dir_all(&linked_wt).unwrap();

    let main_dir = sessions_root.join(discovery::encode_pi_cwd(&main_wt));
    let linked_dir = sessions_root.join(discovery::encode_pi_cwd(&linked_wt));
    fs::create_dir_all(&main_dir).unwrap();
    fs::create_dir_all(&linked_dir).unwrap();

    let older_path = main_dir.join("2026-01-01_older.jsonl");
    fs::write(
        &older_path,
        format!(
            concat!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-older\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n",
                "{{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"message\":{{\"role\":\"system\",\"content\":\"sys\",\"timestamp\":1}}}}\n",
                "{{\"type\":\"message\",\"id\":\"m2\",\"parentId\":\"m1\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"message\":{{\"role\":\"user\",\"content\":\"First user prompt with   extra   whitespace that should become the fallback title\",\"timestamp\":2}}}}\n",
                "{{\"type\":\"message\",\"id\":\"m3\",\"parentId\":\"m2\",\"timestamp\":\"2026-01-01T00:00:03Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"ok\"}}],\"timestamp\":3}}}}\n",
            ),
            serde_json::to_string(&main_wt).unwrap()
        ),
    )
    .unwrap();

    // Ensure mtime ordering is distinct across filesystems with coarse mtime granularity.
    thread::sleep(Duration::from_millis(25));

    let newer_path = linked_dir.join("2026-01-02_newer.jsonl");
    fs::write(
        &newer_path,
        format!(
            concat!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-newer\",\"timestamp\":\"2026-01-02T00:00:00Z\",\"cwd\":{}}}\n",
                "{{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-01-02T00:00:01Z\",\"message\":{{\"role\":\"user\",\"content\":\"Initial prompt\",\"timestamp\":1}}}}\n",
                "{{\"type\":\"session_info\",\"id\":\"m2\",\"parentId\":\"m1\",\"timestamp\":\"2026-01-02T00:00:02Z\",\"name\":\"Refactor auth flow\"}}\n",
            ),
            serde_json::to_string(&linked_wt).unwrap()
        ),
    )
    .unwrap();

    // Non-session file should be ignored cleanly.
    fs::write(linked_dir.join("broken.jsonl"), "not json\n").unwrap();

    let mut env = HashMap::new();
    env.insert(
        OsString::from("PI_CODING_AGENT_SESSION_DIR"),
        sessions_root.as_os_str().to_os_string(),
    );

    let sessions = discovery::list_pi_sessions(
        &[
            (main_wt.clone(), Some("main".into()), true),
            (linked_wt.clone(), Some("feature/auth".into()), false),
        ],
        Some(&env),
    );

    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].id, "sess-newer");
    assert_eq!(sessions[0].title, "Refactor auth flow");
    assert_eq!(sessions[0].message_count, 1);
    assert_eq!(sessions[0].worktree_name.as_deref(), Some("feature/auth"));
    assert!(!sessions[0].is_main_worktree);

    assert_eq!(sessions[1].id, "sess-older");
    assert_eq!(
        sessions[1].title,
        "First user prompt with extra whitespace that should become the fallback title"
    );
    assert_eq!(sessions[1].message_count, 2);
    assert_eq!(sessions[1].worktree_name.as_deref(), Some("main"));
    assert!(sessions[1].is_main_worktree);
    assert!(sessions[0].updated_at_ms >= sessions[1].updated_at_ms);
}

#[cfg(unix)]
#[test]
fn probe_profiles_finds_executables_and_reports_versions() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let fake_pi = bin_dir.join("fake-pi");
    fs::write(&fake_pi, "#!/bin/sh\necho 'pi 1.10.0'\n").unwrap();
    fs::set_permissions(&fake_pi, fs::Permissions::from_mode(0o755)).unwrap();

    let failing = bin_dir.join("failing-agent");
    fs::write(&failing, "#!/bin/sh\necho 'bad flag' >&2\nexit 2\n").unwrap();
    fs::set_permissions(&failing, fs::Permissions::from_mode(0o755)).unwrap();

    let mut env = HashMap::new();
    env.insert(OsString::from("PATH"), bin_dir.as_os_str().to_os_string());

    let profiles = vec![
        AgentProfile {
            id: "pi".into(),
            label: "Pi".into(),
            protocol: AgentProtocol::PiRpc,
            command: "fake-pi".into(),
            args: vec!["--mode".into(), "rpc".into()],
            env: BTreeMap::new(),
        },
        AgentProfile {
            id: "missing".into(),
            label: "Missing".into(),
            protocol: AgentProtocol::PiRpc,
            command: "no-such-agent-binary".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
        AgentProfile {
            id: "broken".into(),
            label: "Broken".into(),
            protocol: AgentProtocol::Acp,
            command: failing.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
        AgentProfile {
            id: "empty".into(),
            label: "Empty".into(),
            protocol: AgentProtocol::PiRpc,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    ];

    let results = discovery::probe_profiles(&profiles, Some(&env));
    assert_eq!(results.len(), 4);

    assert!(results[0].available);
    assert_eq!(
        results[0].executable_path.as_deref(),
        Some(fake_pi.as_path())
    );
    assert_eq!(results[0].version.as_deref(), Some("pi 1.10.0"));
    assert!(results[0].error.is_none());

    assert!(!results[1].available);
    assert!(results[1].executable_path.is_none());
    assert!(results[1].error.is_some());

    assert!(!results[2].available);
    assert_eq!(
        results[2].executable_path.as_deref(),
        Some(failing.as_path())
    );
    assert!(results[2].error.as_deref().unwrap().contains("bad flag"));

    assert!(!results[3].available);
    assert!(results[3].error.is_some());
}

#[cfg(unix)]
#[test]
fn probe_acp_falls_back_to_help_when_version_exits_nonzero() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let help_only = bin_dir.join("acp-help-only");
    fs::write(
        &help_only,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then echo 'usage: acp'; exit 0; fi\necho 'unknown --version' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&help_only, fs::Permissions::from_mode(0o755)).unwrap();

    let mut env = HashMap::new();
    env.insert(OsString::from("PATH"), bin_dir.as_os_str().to_os_string());

    let results = discovery::probe_profiles(
        &[AgentProfile {
            id: "agy".into(),
            label: "Antigravity".into(),
            protocol: AgentProtocol::Acp,
            command: "acp-help-only".into(),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
        }],
        Some(&env),
    );
    assert_eq!(results.len(), 1);
    assert!(results[0].available, "{results:?}");
    assert_eq!(
        results[0].executable_path.as_deref(),
        Some(help_only.as_path())
    );
    assert_eq!(results[0].version, None);
    assert_eq!(results[0].error, None);
}

#[cfg(unix)]
#[test]
fn probe_profiles_runs_concurrently_and_preserves_order() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    for (name, delay, ver) in [
        ("slow-first", "0.22", "v1"),
        ("fast-second", "0.01", "v2"),
        ("med-third", "0.18", "v3"),
        ("fast-fourth", "0.01", "v4"),
    ] {
        let bin = bin_dir.join(name);
        fs::write(&bin, format!("#!/bin/sh\nsleep {delay}\necho '{ver}'\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut env = HashMap::new();
    env.insert(OsString::from("PATH"), bin_dir.as_os_str().to_os_string());

    let profiles: Vec<AgentProfile> = ["slow-first", "fast-second", "med-third", "fast-fourth"]
        .into_iter()
        .map(|id| AgentProfile {
            id: id.into(),
            label: id.into(),
            protocol: AgentProtocol::PiRpc,
            command: id.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        })
        .collect();

    let start = std::time::Instant::now();
    let results = discovery::probe_profiles(&profiles, Some(&env));
    let elapsed = start.elapsed();

    assert_eq!(results.len(), 4);
    assert_eq!(results[0].profile_id, "slow-first");
    assert_eq!(results[0].version.as_deref(), Some("v1"));
    assert_eq!(results[1].profile_id, "fast-second");
    assert_eq!(results[1].version.as_deref(), Some("v2"));
    assert_eq!(results[2].profile_id, "med-third");
    assert_eq!(results[2].version.as_deref(), Some("v3"));
    assert_eq!(results[3].profile_id, "fast-fourth");
    assert_eq!(results[3].version.as_deref(), Some("v4"));
    // Sequential would take >= 0.42s; concurrent takes ~0.22s.
    assert!(elapsed < Duration::from_millis(390), "took {elapsed:?}");
}

#[cfg(feature = "desktop")]
mod desktop_tests {
    use std::{
        io::{BufReader, Cursor},
        process::{Command, Stdio},
        sync::Arc,
        time::{Duration, Instant},
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::agent::{
        AgentEndpoint, AgentLaunch, ProjectAgentHub,
        acp::{
            AcpClientCapabilities, AcpClientSessionCapabilities, AcpDriver,
            AcpElicitationCapabilities, AcpFsCapabilities, AcpInitializeParams, JsonRpcRequest,
        },
        launch_args,
        pi::normalize_repo_path,
        protocol::{
            AgentCommand, AgentConfigChoice, AgentEvent, AgentRunState, AssistantBlock,
            DeliveryMode, InteractionRequest, InteractionResponse, NotifyLevel,
            PermissionOptionKind, ToolCallStatus, TranscriptItem, WidgetPlacement,
        },
        transport::read_lf_record,
    };

    #[test]
    fn lf_framing_preserves_unicode_line_and_paragraph_separators() {
        let payload = concat!(
            "{\"text\":\"line1\u{2028}line2\u{2029}end\"}\r\n",
            "{\"ok\":true}\n"
        );
        let mut reader = BufReader::new(Cursor::new(payload.as_bytes()));
        let mut buf = Vec::new();

        let first = read_lf_record(&mut reader, &mut buf).unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(parsed["text"], "line1\u{2028}line2\u{2029}end");

        let second = read_lf_record(&mut reader, &mut buf).unwrap().unwrap();
        assert_eq!(second, "{\"ok\":true}");

        assert!(read_lf_record(&mut reader, &mut buf).unwrap().is_none());
    }

    #[test]
    fn repo_path_normalization_handles_local_and_remote_roots() {
        let local_root = Path::new("/home/dev/work/app");
        assert_eq!(
            normalize_repo_path("/home/dev/work/app/src/main.rs", local_root).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            normalize_repo_path("/home/dev/work/app", local_root).as_deref(),
            Some(".")
        );
        assert_eq!(
            normalize_repo_path("./src/lib.rs", local_root).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(normalize_repo_path("/etc/passwd", local_root), None);
        assert_eq!(normalize_repo_path("../outside", local_root), None);

        let remote_root = Path::new("/srv/repos/project");
        assert_eq!(
            normalize_repo_path("/srv/repos/project/docs/guide.md", remote_root).as_deref(),
            Some("docs/guide.md")
        );
    }

    #[test]
    fn acp_extracts_pascal_case_path_input() {
        let root = Path::new("/home/dev/work/app");
        let update = json!({
            "rawInput": {
                "Path": "/home/dev/work/app/docs/plan.md",
                "StartLine": 12
            }
        });
        assert_eq!(
            crate::agent::acp::extract_acp_repo_paths(&update, root),
            vec!["docs/plan.md"]
        );
    }

    #[test]
    fn launch_args_omits_session_flag_for_acp() {
        let caps = AcpDriver::capabilities_spec();
        assert!(!caps.supports_steering);
        assert!(!caps.supports_follow_up);
        assert!(!caps.supports_compaction);
        assert!(!caps.supports_bash);
        assert!(!caps.supports_fork);
        assert!(caps.supports_model_selection);
        assert!(caps.supports_thinking_level);
        assert!(caps.supports_session_switching);
        assert!(caps.supports_extension_ui);

        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: json!(1),
            method: "initialize".into(),
            params: Some(
                serde_json::to_value(AcpInitializeParams {
                    protocol_version: 1,
                    client_capabilities: AcpClientCapabilities {
                        fs: AcpFsCapabilities {
                            read_text_file: false,
                            write_text_file: false,
                        },
                        terminal: false,
                        session: Some(AcpClientSessionCapabilities {
                            cursors: json!({}),
                            compaction: json!({}),
                            notices: json!({}),
                        }),
                        subagents: Some(json!({})),
                        elicitation: Some(AcpElicitationCapabilities {
                            form: Some(json!({})),
                            url: None,
                        }),
                    },
                    client_info: None,
                })
                .unwrap(),
            ),
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: JsonRpcRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, req);

        let presets = AgentProfile::acp_presets();
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0], AgentProfile::preset_antigravity());
        assert_eq!(presets[1], AgentProfile::preset_codex());
        assert_eq!(presets[0].command, "agy");
        assert_eq!(presets[0].args, vec!["acp"]);
        assert_eq!(presets[1].command, "codex-acp");
        assert!(presets[1].args.is_empty());

        for profile in presets {
            let launch = AgentLaunch {
                repository: PathBuf::from("/tmp/repo"),
                cwd: PathBuf::from("/tmp/repo"),
                profile: profile.clone(),
                session_path: Some(PathBuf::from("acp-session-123")),
            };
            assert_eq!(launch_args(&launch), profile.args);
        }
    }

    fn write_mock_acp_script(dir: &Path) -> PathBuf {
        let script_path = dir.join("mock_acp.py");
        let script = r#"#!/usr/bin/env python3
import json
import os
import sys

if "--version" in sys.argv:
    if os.environ.get("MOCK_ACP_NO_VERSION") == "1":
        print("unknown flag --version", file=sys.stderr)
        sys.exit(2)
    print("acp-mock 0.2.0")
    sys.exit(0)

if "--help" in sys.argv:
    print("usage: mock-acp")
    sys.exit(0)

if "--session" in sys.argv or any(a.startswith("--session=") for a in sys.argv):
    print("ACP must not receive --session CLI arg", file=sys.stderr)
    sys.exit(3)

log_path = os.environ.get("MOCK_ACP_LOG")
repo_root = os.environ.get("MOCK_ACP_ROOT", os.getcwd())
use_legacy_models = os.environ.get("MOCK_ACP_LEGACY_MODELS") == "1"

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

def log(obj):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

def session_config_payload():
    if use_legacy_models:
        return {
            "models": {
                "currentModelId": "legacy-model-a",
                "availableModels": [
                    {"modelId": "legacy-model-a", "name": "Legacy Model A"},
                    {"modelId": "legacy-model-b", "name": "Legacy Model B"},
                ],
            }
        }
    return {
        "configOptions": [
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "claude-sonnet",
                "options": [
                    {"value": "claude-sonnet", "name": "Claude Sonnet"},
                    {
                        "group": "openai",
                        "name": "OpenAI",
                        "options": [
                            {"value": "gpt-5", "name": "GPT-5"}
                        ],
                    },
                ],
            },
            {
                "id": "thought_level",
                "name": "Thinking",
                "category": "thought_level",
                "type": "select",
                "currentValue": "medium",
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "medium", "name": "Medium"},
                    {"value": "high", "name": "High"},
                ],
            },
        ]
    }

active_session = "acp-sess-1"
session_seq = 1
pending_prompt_id = None
pending_prompt_mode = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "promptCapabilities": {"image": True, "audio": False, "embeddedContext": True},
                    "sessionCapabilities": {"list": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        session_seq += 1
        active_session = f"acp-sess-{session_seq}"
        res = {"sessionId": active_session}
        res.update(session_config_payload())
        emit({"jsonrpc": "2.0", "id": req_id, "result": res})
    elif method == "session/load":
        sid = params.get("sessionId", "acp-loaded")
        active_session = sid
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Replay user question"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "Replay thought"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Replay assistant answer"},
                },
            },
        })
        res = {"sessionId": sid}
        res.update(session_config_payload())
        emit({"jsonrpc": "2.0", "id": req_id, "result": res})
    elif method == "session/list":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessions": [
                    {
                        "sessionId": "acp-old-1",
                        "cwd": repo_root,
                        "title": "Older ACP Task",
                        "updatedAt": "2026-01-01T10:00:00Z",
                    },
                    {
                        "sessionId": "acp-old-2",
                        "cwd": repo_root,
                        "title": "Newer ACP Task",
                        "updatedAt": "2026-01-02T12:00:00Z",
                    },
                ]
            },
        })
    elif method == "session/set_config_option":
        cid = params.get("configId")
        val = params.get("value")
        payload = session_config_payload()
        for opt in payload.get("configOptions", []):
            if opt["id"] == cid:
                opt["currentValue"] = val
        emit({"jsonrpc": "2.0", "id": req_id, "result": payload})
    elif method == "session/set_model":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        prompt_blocks = params.get("prompt", [])
        text = " ".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        sid = params.get("sessionId", active_session)
        target_file = os.path.join(repo_root, "src", "lib.rs")

        if "ask-permission-allow" in text or "ask-permission-cancel" in text:
            pending_prompt_id = req_id
            pending_prompt_mode = text
            emit({
                "jsonrpc": "2.0",
                "id": "perm-rpc-1",
                "method": "session/request_permission",
                "params": {
                    "sessionId": sid,
                    "toolCall": {
                        "toolCallId": "acp-tc-perm",
                        "title": "Edit src/lib.rs",
                        "kind": "edit",
                    },
                    "options": [
                        {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
                    ],
                },
            })
        elif "stay-streaming" in text:
            pending_prompt_id = req_id
            pending_prompt_mode = "cancel"
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Working..."},
                    },
                },
            })
        else:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_thought_chunk",
                        "content": {"type": "text", "text": "Thinking about repo"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "acp-tc-1",
                        "title": "Edit src/lib.rs",
                        "kind": "edit",
                        "status": "in_progress",
                        "rawInput": {"path": target_file},
                        "locations": [{"path": target_file, "line": 1}],
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "acp-tc-1",
                        "status": "completed",
                        "content": [
                            {
                                "type": "diff",
                                "path": target_file,
                                "oldText": "41",
                                "newText": "42",
                            }
                        ],
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Done editing src/lib.rs."},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "usage_update",
                        "used": 1200,
                        "size": 100000,
                        "cost": {"amount": 0.02, "currency": "USD"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "session_info_update",
                        "title": "ACP Edited Lib",
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "stopReason": "end_turn",
                    "usage": {"inputTokens": 50, "outputTokens": 25, "totalTokens": 75},
                },
            })
    elif method == "session/cancel":
        if pending_prompt_id is not None:
            pid = pending_prompt_id
            pending_prompt_id = None
            emit({
                "jsonrpc": "2.0",
                "id": pid,
                "result": {"stopReason": "cancelled"},
            })
    elif method is None and req_id == "perm-rpc-1":
        outcome = (msg.get("result") or {}).get("outcome") or {}
        if pending_prompt_id is not None:
            pid = pending_prompt_id
            pending_prompt_id = None
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": active_session,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"Permission outcome: {outcome.get('outcome')}"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": pid, "result": {"stopReason": "end_turn"}})
    elif method is not None and req_id is not None:
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": "Method not found"},
        })
"#;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::write(&script_path, script).unwrap();
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        fs::write(&script_path, script).unwrap();
        script_path
    }

    #[test]
    fn local_acp_e2e_streaming_tools_permissions_models_sessions_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n").unwrap();
        let log_path = dir.path().join("acp-commands.jsonl");
        let mock_acp = write_mock_acp_script(dir.path());

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_ACP_ROOT".into(), repo.to_string_lossy().into_owned());

        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo.clone(),
            profile: AgentProfile {
                id: "agy".into(),
                label: "Antigravity".into(),
                protocol: AgentProtocol::Acp,
                command: mock_acp.to_string_lossy().into_owned(),
                args: vec!["acp".into()],
                env,
            },
            session_path: None,
        };

        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        let events = driver.events();

        let (state, models, levels) = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state,
                models,
                thinking_levels,
                ..
            } => Some((state.clone(), models.clone(), thinking_levels.clone())),
            AgentEvent::Error(err) => panic!("unexpected ACP error: {err}"),
            _ => None,
        });
        assert!(state.session_id.is_some());
        assert_eq!(state.session_file, None);
        assert_eq!(
            state.model.as_ref().map(|m| m.id.as_str()),
            Some("claude-sonnet")
        );
        assert_eq!(models.len(), 2);
        assert_eq!(models[1].provider, "openai");
        assert_eq!(models[1].id, "gpt-5");
        assert_eq!(levels, vec!["low", "medium", "high"]);
        assert_eq!(state.thinking_level.as_deref(), Some("medium"));

        // 1. Streaming thought + text + tool_call + tool_call_update + usage + session_info_update.
        driver
            .send(AgentCommand::Prompt {
                text: "edit lib".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut saw_tool_start = false;
        let mut saw_tool_end = false;
        let mut saw_usage = false;
        let mut saw_session_title = false;
        let mut ended_assistant = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::ToolExecutionStarted {
                    tool_name,
                    args,
                    repo_paths,
                    ..
                } => {
                    assert_eq!(tool_name, "Edit src/lib.rs");
                    assert_eq!(repo_paths, vec!["src/lib.rs"]);
                    assert_eq!(args["line"], 1);
                    saw_tool_start = true;
                }
                AgentEvent::ToolExecutionEnded {
                    output, is_error, ..
                } => {
                    assert!(!is_error);
                    let out = output.expect("diff tool output");
                    assert!(out.contains("- 41") && out.contains("+ 42"), "{out}");
                    saw_tool_end = true;
                }
                AgentEvent::UsageUpdated(u) => {
                    if u.context_tokens == Some(1200) {
                        assert_eq!(u.context_window, Some(100_000));
                        saw_usage = true;
                    }
                }
                AgentEvent::SessionInfoChanged { name, .. }
                    if name.as_deref() == Some("ACP Edited Lib") =>
                {
                    saw_session_title = true;
                }
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant { blocks, .. },
                } => {
                    ended_assistant = Some(blocks);
                }
                AgentEvent::AgentSettled { aborted: false } => break,
                _ => {}
            }
        }
        assert!(saw_tool_start && saw_tool_end && saw_usage && saw_session_title);
        let blocks = ended_assistant.expect("assistant message ended");
        assert!(blocks.iter().any(|b| matches!(b, AssistantBlock::Thinking { thinking, .. } if thinking == "Thinking about repo")));
        assert!(blocks.iter().any(
            |b| matches!(b, AssistantBlock::Text { text } if text == "Done editing src/lib.rs.")
        ));
        assert!(blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::ToolCall {
                status: ToolCallStatus::Completed,
                ..
            }
        )));

        // 2. Permission request: select & cancel.
        driver
            .send(AgentCommand::Prompt {
                text: "ask-permission-allow".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let req_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Permission {
                id,
                options,
                ..
            }) => {
                assert_eq!(options.len(), 2);
                assert_eq!(options[0].label, "Allow once");
                assert_eq!(options[1].label, "Reject");
                Some(id.clone())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: req_id,
                    value: "Allow once".into(),
                },
            ))
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "ask-permission-cancel".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let req_id2 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Permission { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Cancel { id: req_id2 },
            ))
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // 3. Model & thinking level switching via session/set_config_option.
        driver
            .send(AgentCommand::SetModel {
                provider: "openai".into(),
                model_id: "gpt-5".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ModelChanged { model: Some(m) } if m.id == "gpt-5" => Some(()),
            _ => None,
        });
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "high".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level } if level.as_deref() == Some("high") => {
                Some(())
            }
            _ => None,
        });

        // 4. session/list and session/load replay.
        driver.send(AgentCommand::ListSessions).unwrap();
        let listed = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "acp-old-2");
        assert_eq!(listed[0].title, "Newer ACP Task");
        assert!(listed[0].updated_at_ms > listed[1].updated_at_ms);

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("acp-old-2"),
            })
            .unwrap();
        let replayed = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state, messages, ..
            } if state.session_id.as_deref() == Some("acp-old-2") => Some(messages.clone()),
            _ => None,
        });
        assert_eq!(replayed.len(), 2);
        assert!(
            matches!(&replayed[0], TranscriptItem::User { text, .. } if text == "Replay user question")
        );
        assert!(matches!(
            &replayed[1],
            TranscriptItem::Assistant { blocks, streaming: false, .. }
            if blocks.iter().any(|b| matches!(b, AssistantBlock::Thinking { thinking, .. } if thinking == "Replay thought"))
                && blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text == "Replay assistant answer"))
        ));

        // 5. Abort / session/cancel.
        driver
            .send(AgentCommand::Prompt {
                text: "stay-streaming".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::RunStateChanged(AgentRunState::Streaming) => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::Abort).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: true } => Some(()),
            _ => None,
        });

        // 6. Orderly shutdown.
        driver.send(AgentCommand::Shutdown).unwrap();
        drop(driver);
        thread::sleep(Duration::from_millis(100));

        let logged_records: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let init = logged_records
            .iter()
            .find(|r| r["method"] == "initialize")
            .expect("initialize logged");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["readTextFile"],
            false
        );
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["writeTextFile"],
            false
        );
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);
        assert_eq!(init["params"]["clientInfo"]["name"], "stroll");
        assert!(logged_records.iter().any(|r| {
            r["id"] == "perm-rpc-1"
                && r["result"]["outcome"]["outcome"] == "selected"
                && r["result"]["outcome"]["optionId"] == "allow_once"
        }));
        assert!(logged_records.iter().any(|r| {
            r["id"] == "perm-rpc-1" && r["result"]["outcome"]["outcome"] == "cancelled"
        }));
        assert!(logged_records.iter().any(|r| {
            r["method"] == "session/set_config_option"
                && r["params"]["configId"] == "model"
                && r["params"]["value"] == "gpt-5"
        }));
        assert!(
            logged_records
                .iter()
                .any(|r| r["method"] == "session/cancel")
        );

        // 7. Legacy `models` field fallback when `configOptions` is omitted.
        let mut legacy_env = BTreeMap::new();
        legacy_env.insert("MOCK_ACP_LEGACY_MODELS".into(), "1".into());
        legacy_env.insert("MOCK_ACP_ROOT".into(), repo.to_string_lossy().into_owned());
        let legacy_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "agy-legacy".into(),
                    label: "Antigravity Legacy".into(),
                    protocol: AgentProtocol::Acp,
                    command: mock_acp.to_string_lossy().into_owned(),
                    args: vec!["acp".into()],
                    env: legacy_env,
                },
                session_path: None,
            })
            .unwrap();
        let legacy_events = legacy_driver.events();
        let (legacy_state, legacy_models) =
            recv_until(&legacy_events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::Ready { state, models, .. } => Some((state.clone(), models.clone())),
                _ => None,
            });
        assert_eq!(
            legacy_state.model.as_ref().map(|m| m.id.as_str()),
            Some("legacy-model-a")
        );
        assert_eq!(legacy_models.len(), 2);
        assert_eq!(legacy_models[1].id, "legacy-model-b");
        legacy_driver
            .send(AgentCommand::SetModel {
                provider: String::new(),
                model_id: "legacy-model-b".into(),
            })
            .unwrap();
        recv_until(&legacy_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ModelChanged { model: Some(m) } if m.id == "legacy-model-b" => Some(()),
            _ => None,
        });
        drop(legacy_driver);
    }

    #[cfg(unix)]
    #[test]
    fn remote_acp_e2e_through_stroll_remote_binary() {
        use std::os::unix::fs::PermissionsExt as _;

        let Some(stroll_remote) = find_stroll_remote_binary() else {
            let status = Command::new("cargo")
                .args([
                    "build",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "stroll-remote",
                ])
                .args(if cfg!(debug_assertions) {
                    &[][..]
                } else {
                    &["--release"][..]
                })
                .status()
                .unwrap();
            assert!(status.success(), "building stroll-remote failed");
            return remote_acp_e2e_through_stroll_remote_binary();
        };

        let dir = tempfile::tempdir().unwrap();
        let raw_repo = dir.path().join("remote-repo");
        fs::create_dir_all(raw_repo.join("src")).unwrap();
        init_git_repo(&raw_repo);
        let repo = raw_repo.canonicalize().unwrap();

        let log_path = dir.path().join("remote-acp.jsonl");
        let mock_acp = write_mock_acp_script(dir.path());

        let login_shell = dir.path().join("login-sh");
        let bin_dir = dir.path().join("remote-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let acp_in_path = bin_dir.join("agy");
        fs::copy(&mock_acp, &acp_in_path).unwrap();
        fs::set_permissions(&acp_in_path, fs::Permissions::from_mode(0o755)).unwrap();

        fs::write(
            &login_shell,
            format!(
                "#!/bin/sh\nexport PATH=\"{}:$PATH\"\nexport MOCK_ACP_NO_VERSION=1\nprintf '\\0stroll-env\\0'\nexec env -0\n",
                bin_dir.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755)).unwrap();

        let wrapper = dir.path().join("stroll-remote-wrap");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport SHELL=\"{}\"\nexec \"{}\" \"$@\"\n",
                login_shell.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let target = crate::remote::SshTarget {
            host: "fixture".into(),
            port: None,
            path: repo.clone(),
        };
        let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)
            .unwrap();
        let _info: crate::repository::RepositoryInfo = ssh
            .call(crate::remote::Request::OpenWorkspace(repo.clone()))
            .unwrap();

        let endpoint = AgentEndpoint::Remote(Arc::new(ssh));
        let probes = endpoint
            .probe_profiles(&[AgentProfile::preset_antigravity()])
            .unwrap();
        assert_eq!(probes.len(), 1);
        assert!(probes[0].available, "{probes:?}");
        assert_eq!(probes[0].version, None);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_ACP_ROOT".into(), repo.to_string_lossy().into_owned());
        let mut profile = AgentProfile::preset_antigravity();
        profile.env = env;

        let launch = AgentLaunch {
            repository: target.locator(&repo),
            cwd: target.locator(&repo),
            profile,
            session_path: None,
        };
        let driver = endpoint.start_driver(launch).unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => {
                assert!(state.session_id.is_some());
                Some(())
            }
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "hello remote acp".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut normalized_path = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::ToolExecutionStarted { repo_paths, .. } => {
                    assert_eq!(repo_paths, vec!["src/lib.rs"]);
                    normalized_path = true;
                }
                AgentEvent::AgentSettled { .. } => break,
                _ => {}
            }
        }
        assert!(normalized_path);

        driver.send(AgentCommand::ListSessions).unwrap();
        let sessions = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert_eq!(sessions.len(), 2);

        drop(driver);
    }

    fn write_mock_pi_script(dir: &Path, log_path: &Path) -> PathBuf {
        let script_path = dir.join("mock_pi.py");
        let script = r#"#!/usr/bin/env python3
import json
import os
import sys

if "--version" in sys.argv:
    print("pi 1.10.0-mock")
    sys.exit(0)

if "--mode" not in sys.argv or "rpc" not in sys.argv:
    print("Expected --mode rpc", file=sys.stderr)
    sys.exit(2)

log_path = os.environ.get("MOCK_PI_LOG")
repo_root = os.environ.get("MOCK_PI_ROOT", os.getcwd())
is_streaming = False

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

def log(obj):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    log(cmd)
    ctype = cmd.get("type")
    cid = cmd.get("id")

    if ctype == "get_state":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_state",
            "success": True,
            "data": {
                "model": {"provider": "anthropic", "id": "claude-sonnet-4-5", "name": "Sonnet 4.5", "reasoning": True, "contextWindow": 200000},
                "thinkingLevel": "medium",
                "isStreaming": False,
                "isCompacting": False,
                "steeringMode": "one-at-a-time",
                "followUpMode": "one-at-a-time",
                "sessionFile": os.path.join(repo_root, "session.jsonl"),
                "sessionId": "sess-mock-1",
                "sessionName": "Mock Session",
                "autoCompactionEnabled": True,
                "messageCount": 0,
                "pendingMessageCount": 0
            }
        })
    elif ctype == "get_messages":
        if os.environ.get("MOCK_PI_WITH_HISTORY") == "1":
            emit({
                "id": cid,
                "type": "response",
                "command": "get_messages",
                "success": True,
                "data": {"messages": [
                    {"role": "user", "content": "Inspect lib.rs", "timestamp": 100},
                    {
                        "role": "assistant",
                        "content": [
                            {"type": "toolCall", "id": "hist-call-1", "name": "read", "arguments": {"path": "src/lib.rs"}},
                            {"type": "toolCall", "id": "hist-call-2", "name": "bash", "arguments": {"command": "false"}},
                            {"type": "text", "text": "Done inspecting."}
                        ],
                        "timestamp": 101
                    },
                    {"role": "toolResult", "toolCallId": "hist-call-1", "content": [{"type": "text", "text": "pub mod agent;"}], "isError": False},
                    {"role": "toolResult", "toolCallId": "hist-call-2", "content": "exit 1", "isError": True}
                ]}
            })
        else:
            emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_available_models",
            "success": True,
            "data": {"models": [
                {"provider": "anthropic", "id": "claude-sonnet-4-5", "name": "Sonnet 4.5", "reasoning": True, "contextWindow": 200000},
                {"provider": "openai", "id": "gpt-5", "name": "GPT-5", "reasoning": True, "contextWindow": 128000}
            ]}
        })
    elif ctype == "get_available_thinking_levels":
        levels = ["off", "high"] if os.environ.get("MOCK_PI_MODEL_CHANGED") == "1" else ["off", "low", "medium", "high"]
        emit({
            "id": cid,
            "type": "response",
            "command": "get_available_thinking_levels",
            "success": True,
            "data": {"levels": levels}
        })
    elif ctype == "get_fork_messages":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_fork_messages",
            "success": True,
            "data": {"messages": [{"entryId": "entry-u1", "text": "First prompt"}]}
        })
    elif ctype == "fork":
        if cmd.get("entryId") == "entry-cancel":
            emit({"id": cid, "type": "response", "command": "fork", "success": True, "data": {"cancelled": True}})
        else:
            emit({"id": cid, "type": "response", "command": "fork", "success": True, "data": {"text": "First prompt", "cancelled": False}})
    elif ctype == "get_session_stats":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_session_stats",
            "success": True,
            "data": {
                "tokens": {"input": 10, "output": 5, "cacheRead": 2, "cacheWrite": 1, "total": 18},
                "cost": 0.01,
                "contextUsage": {"tokens": 4200, "contextWindow": 200000, "percent": 2.1}
            }
        })
    elif ctype == "get_commands":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_commands",
            "success": True,
            "data": {
                "commands": [
                    {"name": "/compact", "description": "Compact context", "source": "builtin"},
                    {"name": "skill:deploy", "description": "Deploy service", "source": "skill"}
                ]
            }
        })
    elif ctype == "prompt":
        msg = cmd.get("message", "")
        if msg == "/handled":
            emit({"id": cid, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "handled"}})
            continue
        if cmd.get("streamingBehavior") in ("steer", "followUp"):
            emit({"id": cid, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "queued"}})
            emit({"type": "queue_update", "steering": [msg] if cmd.get("streamingBehavior") == "steer" else [], "followUp": [msg] if cmd.get("streamingBehavior") == "followUp" else []})
            continue
        is_streaming = True
        emit({"id": cid, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
        emit({"type": "agent_start"})
        emit({"type": "message_start", "message": {"role": "user", "content": msg, "timestamp": 1000}})
        emit({"type": "message_end", "message": {"role": "user", "content": msg, "timestamp": 1000}})
        emit({"type": "message_start", "message": {"role": "assistant", "content": [], "provider": "anthropic", "model": "claude-sonnet-4-5", "stopReason": "pending", "timestamp": 1001}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 14, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "thinking_start", "contentIndex": 0}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 4, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 16, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "thinking_delta", "contentIndex": 0, "delta": "Plan "}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 17, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "thinking_end", "contentIndex": 0, "content": "Plan carefully"}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 6, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 18, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "text_start", "contentIndex": 1}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 7, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 19, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "text_delta", "contentIndex": 1, "delta": "Line1\u2028"}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 8, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 20, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "text_end", "contentIndex": 1, "content": "Line1\u2028Line2"}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 9, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 21, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "toolcall_start", "contentIndex": 2, "id": "call-1", "toolName": "read"}})
        target_path = os.path.join(repo_root, "src", "lib.rs")
        emit({"type": "message_update", "usage": {"input": 12, "output": 10, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 22, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "toolcall_delta", "contentIndex": 2, "delta": "{\"path\":\""}})
        emit({"type": "message_update", "usage": {"input": 12, "output": 11, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 23, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.001}}, "assistantMessageEvent": {"type": "toolcall_end", "contentIndex": 2, "toolCall": {"type": "toolCall", "id": "call-1", "name": "read", "arguments": {"path": target_path}}}})
        emit({"type": "tool_execution_start", "toolCallId": "call-1", "toolName": "read", "args": {"path": target_path}})
        emit({"type": "tool_execution_update", "toolCallId": "call-1", "toolName": "read", "args": {"path": target_path}, "partialResult": {"content": [{"type": "text", "text": "reading..."}]}})
        emit({"type": "tool_execution_end", "toolCallId": "call-1", "toolName": "read", "result": {"content": [{"type": "text", "text": "pub mod agent;"}]}, "isError": False, "durationMs": 4})
        emit({"type": "message_end", "message": {
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "Plan carefully"},
                {"type": "text", "text": "Line1\u2028Line2"},
                {"type": "toolCall", "id": "call-1", "name": "read", "arguments": {"path": target_path}}
            ],
            "provider": "anthropic",
            "model": "claude-sonnet-4-5",
            "stopReason": "stop",
            "usage": {"input": 12, "output": 11, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 23, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.002}},
            "timestamp": 1002
        }})
        if msg == "trigger-ui":
            emit({"type": "extension_ui_request", "id": "ui-1", "method": "notify", "message": "Careful!", "notifyType": "warning"})
            emit({"type": "extension_ui_request", "id": "ui-2", "method": "setStatus", "statusKey": "ext", "statusText": "Working"})
            emit({"type": "extension_ui_request", "id": "ui-3", "method": "setWidget", "widgetKey": "w1", "widgetLines": ["Line A", "Line B"], "widgetPlacement": "belowEditor"})
            emit({"type": "extension_ui_request", "id": "ui-4", "method": "setTitle", "title": "Pi - Custom"})
            emit({"type": "extension_ui_request", "id": "ui-5", "method": "set_editor_text", "text": "prefilled"})
            emit({"type": "extension_ui_request", "id": "ui-6", "method": "select", "title": "Choose", "options": ["Allow", "Deny"], "timeout": 5000})
            emit({"type": "extension_ui_request", "id": "ui-7", "method": "confirm", "title": "Proceed", "message": "Sure?"})
            emit({"type": "extension_ui_request", "id": "ui-8", "method": "input", "title": "Name", "placeholder": "enter"})
            emit({"type": "extension_ui_request", "id": "ui-9", "method": "editor", "title": "Edit", "prefill": "abc"})
            emit({"type": "session_info_changed", "name": "Renamed Session"})
            emit({"type": "thinking_level_changed", "level": "high"})
            emit({"type": "compaction_start", "reason": "threshold"})
            emit({"type": "compaction_end", "reason": "threshold", "result": {"summary": "Compacted"}, "aborted": False, "willRetry": False})
            emit({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 100, "errorMessage": "rate limit"})
            emit({"type": "auto_retry_end", "success": True, "attempt": 2})
        if msg != "stay-streaming":
            is_streaming = False
            emit({"type": "agent_end", "messages": [], "willRetry": False})
            emit({"type": "agent_settled", "aborted": False})
    elif ctype == "clear_queue":
        emit({"id": cid, "type": "response", "command": "clear_queue", "success": True, "data": {"steering": ["steer 1"], "followUp": ["follow 1"]}})
    elif ctype == "abort":
        is_streaming = False
        emit({"id": cid, "type": "response", "command": "abort", "success": True})
        emit({"type": "agent_settled", "aborted": True})
    elif ctype == "set_model":
        os.environ["MOCK_PI_MODEL_CHANGED"] = "1"
        emit({"id": cid, "type": "response", "command": "set_model", "success": True, "data": {"provider": cmd["provider"], "id": cmd["modelId"], "name": "GPT-5"}})
    elif ctype == "set_thinking_level":
        emit({"id": cid, "type": "response", "command": "set_thinking_level", "success": True})
    elif ctype == "switch_session":
        emit({"id": cid, "type": "response", "command": "switch_session", "success": True, "data": {"cancelled": False}})
    elif ctype == "new_session":
        emit({"id": cid, "type": "response", "command": "new_session", "success": True, "data": {"cancelled": False}})
    elif ctype == "extension_ui_response":
        pass
"#;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::write(&script_path, script).unwrap();
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        fs::write(&script_path, script).unwrap();
        let _ = log_path;
        script_path
    }

    fn recv_until<T>(
        rx: &async_channel::Receiver<AgentEvent>,
        timeout: Duration,
        mut matcher: impl FnMut(&AgentEvent) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(event) => {
                    if let Some(found) = matcher(&event) {
                        return found;
                    }
                    seen.push(event);
                }
                Err(async_channel::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        panic!("Timed out waiting for agent event; seen={seen:?}");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(async_channel::TryRecvError::Closed) => {
                    panic!("Channel closed before expected event; seen={seen:?}")
                }
            }
        }
    }

    #[test]
    fn local_pi_e2e_streaming_extension_ui_queue_and_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-commands.jsonl");
        let mock_pi = write_mock_pi_script(dir.path(), &log_path);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_PI_ROOT".into(), repo.to_string_lossy().into_owned());

        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo.clone(),
            profile: AgentProfile {
                id: "pi".into(),
                label: "Pi".into(),
                protocol: AgentProtocol::PiRpc,
                command: mock_pi.to_string_lossy().into_owned(),
                args: Vec::new(),
                env,
            },
            session_path: None,
        };

        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        assert!(driver.capabilities().supports_steering);
        assert!(driver.capabilities().supports_extension_ui);
        assert!(driver.capabilities().supports_session_rename);
        let events = driver.events();

        let (models, levels) = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state,
                models,
                thinking_levels,
                ..
            } => {
                assert_eq!(state.session_id.as_deref(), Some("sess-mock-1"));
                assert_eq!(state.session_name.as_deref(), Some("Mock Session"));
                Some((models.clone(), thinking_levels.clone()))
            }
            _ => None,
        });
        assert_eq!(models.len(), 2);
        assert_eq!(levels, vec!["off", "low", "medium", "high"]);
        let cmds = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AvailableCommandsUpdated(cmds) => Some(cmds.clone()),
            _ => None,
        });
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "compact");
        assert!(!cmds[0].is_skill);
        assert_eq!(cmds[1].name, "skill:deploy");
        assert!(cmds[1].is_skill);

        // 1. Handled extension command does not emit AgentSettled.
        driver
            .send(AgentCommand::Prompt {
                text: "/handled".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptHandled { message } if message == "/handled" => Some(()),
            _ => None,
        });

        // 2. Full streaming reconstruction, tool path normalization, Extension UI, compaction & retry.
        driver
            .send(AgentCommand::Prompt {
                text: "trigger-ui".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut saw_unicode_text_update = false;
        let mut saw_tool_repo_path = false;
        let mut saw_notify = false;
        let mut saw_status = false;
        let mut saw_widget = false;
        let mut saw_title = false;
        let mut saw_editor_text = false;
        let mut saw_select = false;
        let mut saw_confirm = false;
        let mut saw_input = false;
        let mut saw_editor = false;
        let mut saw_compaction = false;
        let mut saw_retry = false;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let ev = events.recv_blocking().unwrap();
            match ev {
                AgentEvent::MessageUpdated { blocks, .. } => {
                    for block in blocks {
                        if let AssistantBlock::Text { text } = block
                            && text == "Line1\u{2028}Line2"
                        {
                            saw_unicode_text_update = true;
                        }
                    }
                }
                AgentEvent::ToolExecutionStarted {
                    tool_name,
                    repo_paths,
                    ..
                } => {
                    assert_eq!(tool_name, "read");
                    assert_eq!(repo_paths, vec!["src/lib.rs"]);
                    saw_tool_repo_path = true;
                }
                AgentEvent::Notification {
                    message,
                    level: NotifyLevel::Warning,
                } if message == "Careful!" => saw_notify = true,
                AgentEvent::StatusUpdated(status)
                    if status.key == "ext" && status.text.as_deref() == Some("Working") =>
                {
                    saw_status = true;
                }
                AgentEvent::WidgetUpdated {
                    key,
                    widget: Some(w),
                } if key == "w1"
                    && w.lines == vec!["Line A", "Line B"]
                    && w.placement == WidgetPlacement::BelowEditor =>
                {
                    saw_widget = true;
                }
                AgentEvent::TitleChanged(t) if t == "Pi - Custom" => saw_title = true,
                AgentEvent::EditorTextRequested(t) if t == "prefilled" => saw_editor_text = true,
                AgentEvent::InteractionRequested(InteractionRequest::Select { id, .. }) => {
                    saw_select = true;
                    driver
                        .send(AgentCommand::RespondInteraction(
                            InteractionResponse::Value {
                                id,
                                value: "Allow".into(),
                            },
                        ))
                        .unwrap();
                }
                AgentEvent::InteractionRequested(InteractionRequest::Confirm { id, .. }) => {
                    saw_confirm = true;
                    driver
                        .send(AgentCommand::RespondInteraction(
                            InteractionResponse::Confirm {
                                id,
                                confirmed: true,
                            },
                        ))
                        .unwrap();
                }
                AgentEvent::InteractionRequested(InteractionRequest::Input { id, .. }) => {
                    saw_input = true;
                    driver
                        .send(AgentCommand::RespondInteraction(
                            InteractionResponse::Cancel { id },
                        ))
                        .unwrap();
                }
                AgentEvent::InteractionRequested(InteractionRequest::Editor { id, .. }) => {
                    saw_editor = true;
                    driver
                        .send(AgentCommand::RespondInteraction(
                            InteractionResponse::Value {
                                id,
                                value: "edited".into(),
                            },
                        ))
                        .unwrap();
                }
                AgentEvent::CompactionEnded {
                    summary: Some(s), ..
                } if s == "Compacted" => saw_compaction = true,
                AgentEvent::AutoRetryEnded {
                    success: true,
                    attempt: 2,
                    ..
                } => saw_retry = true,
                AgentEvent::AgentSettled { aborted: false } => break,
                _ => {}
            }
        }

        assert!(saw_unicode_text_update);
        assert!(saw_tool_repo_path);
        assert!(saw_notify);
        assert!(saw_status);
        assert!(saw_widget);
        assert!(saw_title);
        assert!(saw_editor_text);
        assert!(saw_select && saw_confirm && saw_input && saw_editor);
        assert!(saw_compaction);
        assert!(saw_retry);

        // 3. Streaming steer/followUp + clear_queue + abort restores queued text.
        driver
            .send(AgentCommand::Prompt {
                text: "stay-streaming".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::RunStateChanged(AgentRunState::Streaming) => Some(()),
            _ => None,
        });
        driver
            .send(AgentCommand::Prompt {
                text: "steer me".into(),
                delivery: DeliveryMode::Steer,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::QueueUpdated { steering, .. } if *steering == ["steer me"] => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::ClearQueue).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::QueueClearedRestored {
                steering,
                follow_up,
            } => {
                assert_eq!(steering.as_slice(), ["steer 1"]);
                assert_eq!(follow_up.as_slice(), ["follow 1"]);
                Some(())
            }
            _ => None,
        });
        let pre_abort_log: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        assert!(
            pre_abort_log
                .iter()
                .any(|entry| entry["type"] == "clear_queue"),
            "expected clear_queue command to be sent"
        );
        assert!(
            !pre_abort_log.iter().any(|entry| entry["type"] == "abort"),
            "ClearQueue must not send abort"
        );
        driver.send(AgentCommand::Abort).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::QueueClearedRestored {
                steering,
                follow_up,
            } => {
                assert_eq!(steering.as_slice(), ["steer 1"]);
                assert_eq!(follow_up.as_slice(), ["follow 1"]);
                Some(())
            }
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: true } => Some(()),
            _ => None,
        });

        // 4. Model, thinking level, switch/new session.
        driver
            .send(AgentCommand::SetModel {
                provider: "openai".into(),
                model_id: "gpt-5".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ModelChanged { model: Some(m) } if m.id == "gpt-5" => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelsUpdated(levels) if levels == &["off", "high"] => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "high".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level } if level.as_deref() == Some("high") => {
                Some(())
            }
            _ => None,
        });

        driver
            .send(AgentCommand::Fork {
                entry_id: "entry-u1".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "First prompt" => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs)
                if msgs.len() == 1 && msgs[0].entry_id == "entry-u1" =>
            {
                Some(())
            }
            _ => None,
        });

        driver.send(AgentCommand::NewSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::TranscriptReplaced(items) if items.is_empty() => Some(()),
            _ => None,
        });

        // Orderly shutdown on drop.
        drop(driver);
        thread::sleep(Duration::from_millis(100));

        let logged_records: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        assert!(logged_records.iter().any(|entry| {
            entry["type"] == "extension_ui_response"
                && entry["id"] == "ui-6"
                && entry["value"] == "Allow"
        }));
        assert!(logged_records.iter().any(|entry| {
            entry["type"] == "extension_ui_response"
                && entry["id"] == "ui-7"
                && entry["confirmed"] == true
        }));
        assert!(logged_records.iter().any(|entry| {
            entry["type"] == "extension_ui_response"
                && entry["id"] == "ui-8"
                && entry["cancelled"] == true
        }));
        assert!(
            logged_records.iter().any(|entry| {
                entry["type"] == "prompt" && entry["streamingBehavior"] == "steer"
            })
        );
    }

    #[test]
    fn pi_get_messages_backfills_tool_results_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-history-commands.jsonl");
        let mock_pi = write_mock_pi_script(dir.path(), &log_path);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_PI_ROOT".into(), repo.to_string_lossy().into_owned());
        env.insert("MOCK_PI_WITH_HISTORY".into(), "1".into());

        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo,
            profile: AgentProfile {
                id: "pi".into(),
                label: "Pi".into(),
                protocol: AgentProtocol::PiRpc,
                command: mock_pi.to_string_lossy().into_owned(),
                args: Vec::new(),
                env,
            },
            session_path: None,
        };

        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        assert!(driver.capabilities().supports_fork);
        let events = driver.events();

        let messages = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => Some(messages.clone()),
            _ => None,
        });

        assert_eq!(messages.len(), 2);
        let TranscriptItem::Assistant { blocks, .. } = &messages[1] else {
            panic!("expected assistant item, got {:?}", messages[1]);
        };
        assert!(matches!(
            &blocks[0],
            AssistantBlock::ToolCall {
                id,
                status: crate::agent::protocol::ToolCallStatus::Completed,
                output: Some(out),
                is_error: false,
                ..
            } if id == "hist-call-1" && out == "pub mod agent;"
        ));
        assert!(matches!(
            &blocks[1],
            AssistantBlock::ToolCall {
                id,
                status: crate::agent::protocol::ToolCallStatus::Error,
                output: Some(out),
                is_error: true,
                ..
            } if id == "hist-call-2" && out == "exit 1"
        ));
    }

    fn init_git_repo(root: &Path) {
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Stroll Test"]);
        run(&["config", "user.email", "test@example.com"]);
        fs::write(root.join("README.md"), "# Test\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
    }

    fn find_stroll_remote_binary() -> Option<PathBuf> {
        if let Some(path) = option_env!("CARGO_BIN_EXE_stroll-remote") {
            let p = PathBuf::from(path);
            if p.is_file() {
                return Some(p);
            }
        }
        let exe = std::env::current_exe().ok()?;
        let target_profile_dir = exe.parent()?.parent()?;
        let candidate = target_profile_dir.join(if cfg!(windows) {
            "stroll-remote.exe"
        } else {
            "stroll-remote"
        });
        if candidate.is_file() {
            return Some(candidate);
        }
        None
    }

    #[test]
    fn remote_endpoint_fails_cleanly_when_helper_predates_agent_version() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let mut helper = Command::new("python3");
        helper.arg("-c").arg(
            r#"import json, struct, sys
reader = sys.stdin.buffer
writer = sys.stdout.buffer
while True:
    hdr = reader.read(4)
    if not hdr:
        break
    (n,) = struct.unpack(">I", hdr)
    call = json.loads(reader.read(n))
    req = call["request"]
    if isinstance(req, dict) and "Hello" in req:
        ver = req["Hello"]
        if ver >= 58:
            reply = {"Err": "SSH workspace protocol version mismatch"}
        else:
            reply = {"Ok": ver}
    else:
        reply = {"Err": f"Unexpected request {req}"}
    out = json.dumps({"id": call["id"], "result": reply}).encode()
    writer.write(struct.pack(">I", len(out)) + out)
    writer.flush()
"#,
        );
        let ssh = crate::remote::SshSession::connect_test_helper(
            crate::remote::SshTarget {
                host: "old-host".into(),
                port: None,
                path: repo.clone(),
            },
            helper,
        )
        .unwrap();

        let endpoint = AgentEndpoint::Remote(Arc::new(ssh));
        let err = endpoint
            .probe_profiles(&[AgentProfile::builtin_pi()])
            .unwrap_err();
        assert!(err.to_string().contains("protocol version 58"), "{err}");

        let err = endpoint
            .list_sessions(&[(repo.clone(), Some("main".into()), true)])
            .unwrap_err();
        assert!(err.to_string().contains("protocol version 58"), "{err}");

        let err = endpoint
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile::builtin_pi(),
                session_path: None,
            })
            .err()
            .unwrap();
        assert!(err.to_string().contains("protocol version 58"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn remote_agent_config_e2e_through_stroll_remote_binary() {
        use std::os::unix::fs::PermissionsExt as _;

        let Some(stroll_remote) = find_stroll_remote_binary() else {
            let status = Command::new("cargo")
                .args([
                    "build",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "stroll-remote",
                ])
                .args(if cfg!(debug_assertions) {
                    &[][..]
                } else {
                    &["--release"][..]
                })
                .status()
                .unwrap();
            assert!(status.success(), "building stroll-remote failed");
            return remote_agent_config_e2e_through_stroll_remote_binary();
        };

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("remote-repo");
        fs::create_dir_all(&repo).unwrap();
        let target = crate::remote::SshTarget {
            host: "fixture".into(),
            port: None,
            path: repo.clone(),
        };

        // 1. When remote STROLL_CONFIG exists, SshSession::remote_agent_config() parses [agent].
        let remote_config = dir.path().join("remote-config.toml");
        fs::write(
            &remote_config,
            r#"version = 1
[agent]
default = "remote_acp"
font_size = 24

[agent.profiles.remote_acp]
label = "Remote ACP"
protocol = "acp"
command = "remote-acp-bin"
args = ["--stdio"]
"#,
        )
        .unwrap();
        let wrapper_with_config = dir.path().join("stroll-remote-with-config");
        fs::write(
            &wrapper_with_config,
            format!(
                "#!/bin/sh\nexport STROLL_CONFIG=\"{}\"\nexec \"{}\" \"$@\"\n",
                remote_config.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper_with_config, fs::Permissions::from_mode(0o755)).unwrap();
        let ssh = crate::remote::SshSession::connect_test_helper_program(
            target.clone(),
            &wrapper_with_config,
        )
        .unwrap();
        let loaded = ssh.remote_agent_config().unwrap().expect("supported");
        assert_eq!(loaded.default.as_deref(), Some("remote_acp"));
        assert_eq!(
            loaded
                .profiles
                .get("remote_acp")
                .map(|p| p.command.as_str()),
            Some("remote-acp-bin")
        );

        // 2. When remote STROLL_CONFIG does not exist, returns Some(RemoteAgentConfig::default()).
        let missing_config = dir.path().join("missing-config.toml");
        let wrapper_missing = dir.path().join("stroll-remote-missing-config");
        fs::write(
            &wrapper_missing,
            format!(
                "#!/bin/sh\nexport STROLL_CONFIG=\"{}\"\nexec \"{}\" \"$@\"\n",
                missing_config.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper_missing, fs::Permissions::from_mode(0o755)).unwrap();
        let ssh_missing = crate::remote::SshSession::connect_test_helper_program(
            target.clone(),
            &wrapper_missing,
        )
        .unwrap();
        assert_eq!(
            ssh_missing.remote_agent_config().unwrap(),
            Some(crate::agent::RemoteAgentConfig::default())
        );

        // 3. When connected to an older helper rejecting Hello(REMOTE_AGENT_CONFIG_VERSION), returns None.
        let mut old_helper = Command::new("python3");
        old_helper.arg("-c").arg(
            r#"import json, struct, sys
reader = sys.stdin.buffer
writer = sys.stdout.buffer
while True:
    hdr = reader.read(4)
    if not hdr:
        break
    (n,) = struct.unpack(">I", hdr)
    call = json.loads(reader.read(n))
    req = call["request"]
    if isinstance(req, dict) and "Hello" in req:
        ver = req["Hello"]
        if ver >= 60:
            reply = {"Err": "SSH workspace protocol version mismatch"}
        else:
            reply = {"Ok": ver}
    else:
        reply = {"Err": f"Unexpected request {req}"}
    out = json.dumps({"id": call["id"], "result": reply}).encode()
    writer.write(struct.pack(">I", len(out)) + out)
    writer.flush()
"#,
        );
        let old_ssh = crate::remote::SshSession::connect_test_helper(target, old_helper).unwrap();
        assert_eq!(old_ssh.remote_agent_config().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn remote_agent_proxy_slims_history_and_truncates_live_output_through_stroll_remote_binary() {
        use std::os::unix::fs::PermissionsExt as _;

        let Some(stroll_remote) = find_stroll_remote_binary() else {
            let status = Command::new("cargo")
                .args([
                    "build",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "stroll-remote",
                ])
                .args(if cfg!(debug_assertions) {
                    &[][..]
                } else {
                    &["--release"][..]
                })
                .status()
                .unwrap();
            assert!(status.success(), "building stroll-remote failed");
            return remote_agent_proxy_slims_history_and_truncates_live_output_through_stroll_remote_binary();
        };

        let dir = tempfile::tempdir().unwrap();
        let raw_repo = dir.path().join("remote-repo");
        fs::create_dir_all(raw_repo.join("src")).unwrap();
        init_git_repo(&raw_repo);
        let repo = raw_repo.canonicalize().unwrap();

        let bin_dir = dir.path().join("remote-bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let mock_acp_path = bin_dir.join("agy");
        let mock_acp_script = format!(
            r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("agy 1.0.0-proxy-test")
    sys.exit(0)

repo_file = {repo_file:?}

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        emit({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{ "loadSession": True }},
                "agentInfo": {{ "name": "agy", "version": "1.0" }}
            }}
        }})
    elif method == "session/load":
        sid = msg["params"]["sessionId"]
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "user_message_chunk",
                    "content": {{ "type": "text", "text": "please inspect" }}
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {{ "type": "text", "text": "history secret thinking" }}
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "hist-tc",
                    "title": "Read File",
                    "kind": "read",
                    "status": "completed",
                    "locations": [{{ "path": repo_file, "line": 1 }}],
                    "rawInput": {{ "path": repo_file, "content": "H" * 40000 }},
                    "rawOutput": "H" * 40000
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{ "type": "text", "text": "history answer" }}
                }}
            }}
        }})
        emit({{ "jsonrpc": "2.0", "id": mid, "result": {{ "sessionId": sid }} }})
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {{ "type": "text", "text": "live thinking" }}
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "live-tc",
                    "title": "Run Tool",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": {{ "command": "echo hi" }}
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "live-tc",
                    "status": "completed",
                    "rawOutput": "L" * 40000
                }}
            }}
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{ "type": "text", "text": "live answer" }}
                }}
            }}
        }})
        emit({{ "jsonrpc": "2.0", "id": mid, "result": {{ "stopReason": "end_turn" }} }})
    elif mid is not None:
        emit({{ "jsonrpc": "2.0", "id": mid, "result": {{}} }})
"#,
            repo_file = repo.join("src/lib.rs").to_string_lossy(),
        );
        fs::write(&mock_acp_path, mock_acp_script).unwrap();
        fs::set_permissions(&mock_acp_path, fs::Permissions::from_mode(0o755)).unwrap();

        let mock_pi_path = bin_dir.join("pi");
        let mock_pi_script = format!(
            r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv:
    print("pi 1.10.0-proxy-test")
    sys.exit(0)

repo_file = {repo_file:?}

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({{
            "id": cid, "type": "response", "command": "get_state", "success": True,
            "data": {{ "sessionId": "pi-s1", "isStreaming": False, "isCompacting": False }}
        }})
    elif ctype == "get_messages":
        emit({{
            "id": cid, "type": "response", "command": "get_messages", "success": True,
            "data": {{
                "messages": [
                    {{ "role": "user", "content": "pi prompt" }},
                    {{
                        "role": "assistant",
                        "content": [
                            {{ "type": "thinking", "thinking": "pi secret thought" }},
                            {{ "type": "text", "text": "pi answer" }},
                            {{
                                "type": "toolCall",
                                "id": "call-1",
                                "name": "read",
                                "arguments": {{ "path": repo_file, "content": "P" * 40000 }}
                            }}
                        ]
                    }},
                    {{
                        "role": "toolResult",
                        "toolCallId": "call-1",
                        "isError": False,
                        "content": [{{ "type": "text", "text": "P" * 40000 }}]
                    }}
                ]
            }}
        }})
    elif ctype in ("get_available_models", "get_available_thinking_levels", "get_session_stats"):
        emit({{ "id": cid, "type": "response", "command": ctype, "success": True, "data": {{}} }})
"#,
            repo_file = repo.join("src/lib.rs").to_string_lossy(),
        );
        fs::write(&mock_pi_path, mock_pi_script).unwrap();
        fs::set_permissions(&mock_pi_path, fs::Permissions::from_mode(0o755)).unwrap();

        let login_shell = dir.path().join("login-sh");
        fs::write(
            &login_shell,
            format!(
                "#!/bin/sh\nexport PATH=\"{}:$PATH\"\nprintf '\\0stroll-env\\0'\nexec env -0\n",
                bin_dir.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755)).unwrap();

        let wrapper = dir.path().join("stroll-remote-wrap");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport SHELL=\"{}\"\nexec \"{}\" \"$@\"\n",
                login_shell.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let target = crate::remote::SshTarget {
            host: "fixture".into(),
            port: None,
            path: repo.clone(),
        };
        let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)
            .unwrap();
        let _info: crate::repository::RepositoryInfo = ssh
            .call(crate::remote::Request::OpenWorkspace(repo.clone()))
            .unwrap();
        let endpoint = AgentEndpoint::Remote(Arc::new(ssh));

        // 1. Verify ACP proxy slims history replay and truncates live tool output.
        let acp_driver = endpoint
            .start_driver(AgentLaunch {
                repository: target.locator(&repo),
                cwd: target.locator(&repo),
                profile: AgentProfile::preset_antigravity(),
                session_path: Some(PathBuf::from("hist-1")),
            })
            .unwrap();
        let acp_events = acp_driver.events();
        let replayed = recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => Some(messages.clone()),
            _ => None,
        });
        assert!(replayed.iter().any(|m| matches!(
            m,
            TranscriptItem::User { text, .. } if text == "please inspect"
        )));
        let hist_assistant = replayed
            .iter()
            .find_map(|m| match m {
                TranscriptItem::Assistant { blocks, .. } => Some(blocks),
                _ => None,
            })
            .expect("history assistant");
        assert!(
            !hist_assistant
                .iter()
                .any(|b| matches!(b, AssistantBlock::Thinking { .. })),
            "history thinking should be omitted: {hist_assistant:?}"
        );
        assert!(hist_assistant.iter().any(|b| matches!(
            b,
            AssistantBlock::Text { text } if text == "history answer"
        )));
        assert!(hist_assistant.iter().any(|b| matches!(
            b,
            AssistantBlock::ToolCall { id, output, repo_paths, .. }
            if id == "hist-tc" && output.is_none() && repo_paths == &vec!["src/lib.rs".to_owned()]
        )));

        acp_driver
            .send(AgentCommand::Prompt {
                text: "live go".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut live_tool_output = None;
        let mut live_blocks = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match acp_events.recv_blocking().unwrap() {
                AgentEvent::ToolExecutionEnded {
                    tool_call_id,
                    output,
                    ..
                } if tool_call_id == "live-tc" => {
                    live_tool_output = output;
                }
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant { blocks, .. },
                } => {
                    live_blocks = Some(blocks);
                }
                AgentEvent::AgentSettled { .. } => break,
                _ => {}
            }
        }
        let live_blocks = live_blocks.expect("live assistant message");
        assert!(live_blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::Thinking { thinking, .. } if thinking == "live thinking"
        )));
        assert!(live_blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::Text { text } if text == "live answer"
        )));
        let live_output = live_tool_output.expect("live tool output");
        assert!(live_output.len() < 17_000);
        assert!(live_output.contains("truncated in remote transport"));
        drop(acp_driver);

        // 2. Verify Pi RPC proxy slims `get_messages` history.
        let pi_driver = endpoint
            .start_driver(AgentLaunch {
                repository: target.locator(&repo),
                cwd: target.locator(&repo),
                profile: AgentProfile::builtin_pi(),
                session_path: None,
            })
            .unwrap();
        let pi_events = pi_driver.events();
        let pi_messages = recv_until(&pi_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => Some(messages.clone()),
            _ => None,
        });
        assert!(pi_messages.iter().any(|m| matches!(
            m,
            TranscriptItem::User { text, .. } if text == "pi prompt"
        )));
        let pi_assistant = pi_messages
            .iter()
            .find_map(|m| match m {
                TranscriptItem::Assistant { blocks, .. } => Some(blocks),
                _ => None,
            })
            .expect("pi history assistant");
        assert!(
            !pi_assistant
                .iter()
                .any(|b| matches!(b, AssistantBlock::Thinking { .. })),
            "pi history thinking should be omitted: {pi_assistant:?}"
        );
        assert!(pi_assistant.iter().any(|b| matches!(
            b,
            AssistantBlock::Text { text } if text == "pi answer"
        )));
        assert!(pi_assistant.iter().any(|b| matches!(
            b,
            AssistantBlock::ToolCall { id, output, repo_paths, .. }
            if id == "call-1" && output.is_none() && repo_paths == &vec!["src/lib.rs".to_owned()]
        )));
        drop(pi_driver);
    }

    #[cfg(unix)]
    #[test]
    fn remote_pi_e2e_through_stroll_remote_binary() {
        use std::os::unix::fs::PermissionsExt as _;

        let Some(stroll_remote) = find_stroll_remote_binary() else {
            // Ensure stroll-remote is built if test was invoked standalone without prebuilding it.
            let status = Command::new("cargo")
                .args([
                    "build",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "stroll-remote",
                ])
                .args(if cfg!(debug_assertions) {
                    &[][..]
                } else {
                    &["--release"][..]
                })
                .status()
                .unwrap();
            assert!(status.success(), "building stroll-remote failed");
            return remote_pi_e2e_through_stroll_remote_binary();
        };

        let dir = tempfile::tempdir().unwrap();
        let raw_repo = dir.path().join("remote-repo");
        fs::create_dir_all(&raw_repo).unwrap();
        init_git_repo(&raw_repo);
        let repo = raw_repo.canonicalize().unwrap();

        let log_path = dir.path().join("remote-pi.jsonl");
        let mock_pi = write_mock_pi_script(dir.path(), &log_path);

        // Provide a deterministic login shell script for `login_environment(&cwd)`.
        let sessions_dir = dir.path().join("remote-sessions");
        let encoded_dir = sessions_dir.join(discovery::encode_pi_cwd(&repo));
        fs::create_dir_all(&encoded_dir).unwrap();
        fs::write(
            encoded_dir.join("sess-remote.jsonl"),
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"remote-s1\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"name\":\"Remote Session\"}}\n",
                serde_json::to_string(&repo).unwrap()
            ),
        )
        .unwrap();

        let login_shell = dir.path().join("login-sh");
        let bin_dir = dir.path().join("remote-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let pi_in_path = bin_dir.join("pi");
        fs::copy(&mock_pi, &pi_in_path).unwrap();
        fs::set_permissions(&pi_in_path, fs::Permissions::from_mode(0o755)).unwrap();

        fs::write(
            &login_shell,
            format!(
                "#!/bin/sh\nexport PATH=\"{}:$PATH\"\nexport PI_CODING_AGENT_SESSION_DIR=\"{}\"\nprintf '\\0stroll-env\\0'\nexec env -0\n",
                bin_dir.display(),
                sessions_dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755)).unwrap();

        // Point SHELL to our deterministic login shell for `stroll-remote` child processes.
        // We wrap `stroll-remote` via a tiny wrapper script so process-global env isn't mutated.
        let wrapper = dir.path().join("stroll-remote-wrap");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport SHELL=\"{}\"\nexec \"{}\" \"$@\"\n",
                login_shell.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let target = crate::remote::SshTarget {
            host: "fixture".into(),
            port: None,
            path: repo.clone(),
        };
        let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)
            .unwrap();
        let _info: crate::repository::RepositoryInfo = ssh
            .call(crate::remote::Request::OpenWorkspace(repo.clone()))
            .unwrap();

        let endpoint = AgentEndpoint::Remote(Arc::new(ssh));
        let probes = endpoint
            .probe_profiles(&[AgentProfile::builtin_pi()])
            .unwrap();
        assert_eq!(probes.len(), 1);
        assert!(probes[0].available, "{probes:?}");
        assert_eq!(probes[0].version.as_deref(), Some("pi 1.10.0-mock"));

        let sessions = endpoint
            .list_sessions(&[(target.locator(&repo), Some("main".into()), true)])
            .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "remote-s1");
        assert_eq!(sessions[0].title, "Remote Session");
        assert!(sessions[0].is_main_worktree);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_PI_ROOT".into(), repo.to_string_lossy().into_owned());
        let profile = AgentProfile {
            id: "pi".into(),
            label: "Pi".into(),
            protocol: AgentProtocol::PiRpc,
            command: "pi".into(),
            args: vec!["--mode".into(), "rpc".into()],
            env,
        };
        let launch = AgentLaunch {
            repository: target.locator(&repo),
            cwd: target.locator(&repo),
            profile,
            session_path: None,
        };
        let driver = endpoint.start_driver(launch).unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => {
                assert_eq!(state.session_id.as_deref(), Some("sess-mock-1"));
                Some(())
            }
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "hello remote".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut normalized_path = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::ToolExecutionStarted { repo_paths, .. } => {
                    assert_eq!(repo_paths, vec!["src/lib.rs"]);
                    normalized_path = true;
                }
                AgentEvent::AgentSettled { .. } => break,
                _ => {}
            }
        }
        assert!(normalized_path);
        drop(driver);
    }

    #[test]
    fn project_agent_hub_persists_sessions_across_worktree_switches() {
        let dir = tempfile::tempdir().unwrap();
        let main_wt = dir.path().join("repo");
        let wt2 = dir.path().join("repo-wt2");
        fs::create_dir_all(&main_wt).unwrap();
        init_git_repo(&main_wt);
        let status = Command::new("git")
            .args(["worktree", "add", "-b", "feature", wt2.to_str().unwrap()])
            .current_dir(&main_wt)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());

        let repo_main = crate::repository::Repository::open(&main_wt).unwrap();
        let repo_wt2 = crate::repository::Repository::open(&wt2).unwrap();
        assert_eq!(
            ProjectAgentHub::project_key(&repo_main),
            ProjectAgentHub::project_key(&repo_wt2)
        );

        let log_path = dir.path().join("hub-pi.jsonl");
        let mock_pi = write_mock_pi_script(dir.path(), &log_path);
        let hub = ProjectAgentHub::new();
        let handle = hub
            .start_session(
                ProjectAgentHub::project_key(&repo_main),
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo_main.root.clone(),
                    cwd: repo_main.root.clone(),
                    profile: AgentProfile {
                        id: "pi".into(),
                        label: "Pi".into(),
                        protocol: AgentProtocol::PiRpc,
                        command: mock_pi.to_string_lossy().into_owned(),
                        args: vec!["--mode".into(), "rpc".into()],
                        env: BTreeMap::new(),
                    },
                    session_path: None,
                },
            )
            .unwrap();

        // Simulate switching to the second worktree and back; session stays alive in the hub.
        let sessions = hub.sessions_for_project(&ProjectAgentHub::project_key(&repo_wt2));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, handle.id);
        recv_until(&sessions[0].driver.events(), Duration::from_secs(5), |ev| {
            matches!(ev, AgentEvent::Ready { .. }).then_some(())
        });

        assert_eq!(hub.len(), 1);
        assert!(hub.remove(handle.id).is_some());
        assert_eq!(hub.len(), 0);
    }

    #[test]
    fn pi_driver_parses_context_usage_and_deletes_only_session_files() {
        let dir = tempfile::tempdir().unwrap();
        let sessions_dir = dir.path().join("sessions");
        let repo_sessions = sessions_dir.join("--repo--");
        fs::create_dir_all(&repo_sessions).unwrap();

        let valid_session = repo_sessions.join("sess-1.jsonl");
        fs::write(&valid_session, "{\"type\":\"session\",\"id\":\"s1\"}\n").unwrap();
        let non_jsonl = repo_sessions.join("notes.txt");
        fs::write(&non_jsonl, "keep").unwrap();
        let outside = dir.path().join("outside.jsonl");
        fs::write(&outside, "keep").unwrap();

        let mut env = HashMap::new();
        env.insert(
            OsString::from("PI_CODING_AGENT_SESSION_DIR"),
            sessions_dir.as_os_str().to_os_string(),
        );

        discovery::delete_pi_session_file(&valid_session, Some(&env)).unwrap();
        assert!(!valid_session.exists());
        assert!(discovery::delete_pi_session_file(&non_jsonl, Some(&env)).is_err());
        assert!(non_jsonl.exists());
        assert!(discovery::delete_pi_session_file(&outside, Some(&env)).is_err());
        assert!(outside.exists());

        let log_path = dir.path().join("pi-log.jsonl");
        let mock_pi = write_mock_pi_script(dir.path(), &log_path);
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: dir.path().to_path_buf(),
                cwd: dir.path().to_path_buf(),
                profile: AgentProfile {
                    id: "pi".into(),
                    label: "Pi".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: mock_pi.to_string_lossy().into_owned(),
                    args: vec!["--mode".into(), "rpc".into()],
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        let usage = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::UsageUpdated(u) if u.context_tokens.is_some() => Some(u.clone()),
            _ => None,
        });
        assert_eq!(usage.context_tokens, Some(4200));
        assert_eq!(usage.context_window, Some(200_000));
        assert_eq!(usage.context_percent, Some(2.1));
        assert_eq!(usage.cache_read, 2);
        assert_eq!(usage.cache_write, 1);
    }

    #[test]
    #[ignore = "requires local pi CLI and live LLM provider"]
    fn real_pi_e2e_probe_prompt_tool_and_session_discovery() {
        let probes = AgentEndpoint::Local
            .probe_profiles(&[AgentProfile::builtin_pi()])
            .unwrap();
        assert_eq!(probes.len(), 1);
        assert!(probes[0].available, "pi probe failed: {probes:?}");
        eprintln!(
            "Probed real pi: path={:?} version={:?}",
            probes[0].executable_path, probes[0].version
        );

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("stroll-copy");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);
        let readme = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
            .unwrap_or_else(|_| {
                "# Stroll\n\nStroll is a desktop code and repository reader.\n".into()
            });
        fs::write(repo.join("README.md"), readme).unwrap();
        assert!(
            Command::new("git")
                .args(["add", "README.md"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-q", "-m", "readme"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );

        struct CleanupSessionDir(Option<PathBuf>);
        impl Drop for CleanupSessionDir {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _ = fs::remove_dir_all(path);
                }
            }
        }
        let encoded_dir = discovery::pi_sessions_root(None)
            .map(|root| root.join(discovery::encode_pi_cwd(&repo)));
        let _cleanup = CleanupSessionDir(encoded_dir);

        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo.clone(),
            profile: AgentProfile::builtin_pi(),
            session_path: None,
        };

        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        let events = driver.events();

        let (snapshot, models, levels) =
            recv_until(&events, Duration::from_secs(20), |ev| match ev {
                AgentEvent::Ready {
                    state,
                    models,
                    thinking_levels,
                    ..
                } => Some((state.clone(), models.clone(), thinking_levels.clone())),
                AgentEvent::Exited { stderr_tail } => {
                    panic!("real pi exited before Ready: {stderr_tail}");
                }
                _ => None,
            });
        eprintln!(
            "Real pi Ready: session_id={:?}, session_file={:?}, models={}, levels={:?}",
            snapshot.session_id,
            snapshot.session_file,
            models.len(),
            levels
        );
        assert!(!models.is_empty(), "expected non-empty models from real pi");
        assert!(
            !levels.is_empty(),
            "expected non-empty thinking levels from real pi"
        );

        driver
            .send(AgentCommand::Prompt {
                text: "Read README.md and reply with one short sentence stating what Stroll is."
                    .into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut saw_text = false;
        let mut saw_read_start = false;
        let mut saw_read_end = false;
        let mut settled_aborted = None;
        let mut last_text = String::new();
        let deadline = Instant::now() + Duration::from_secs(90);

        while Instant::now() < deadline {
            match events.recv_blocking() {
                Ok(AgentEvent::MessageUpdated { blocks, .. }) => {
                    for block in &blocks {
                        if let AssistantBlock::Text { text } = block
                            && !text.trim().is_empty()
                        {
                            saw_text = true;
                            last_text = text.clone();
                        }
                    }
                }
                Ok(AgentEvent::MessageEnded {
                    item:
                        TranscriptItem::Assistant {
                            blocks,
                            error_message,
                            stop_reason,
                            ..
                        },
                }) => {
                    if let Some(err) = error_message {
                        eprintln!("Assistant message error (stop_reason={stop_reason:?}): {err}");
                    }
                    for block in &blocks {
                        if let AssistantBlock::Text { text } = block
                            && !text.trim().is_empty()
                        {
                            saw_text = true;
                            last_text = text.clone();
                        }
                    }
                }
                Ok(AgentEvent::AutoRetryStarted {
                    attempt,
                    max_attempts,
                    error_message,
                    ..
                }) => {
                    eprintln!("AutoRetry {attempt}/{max_attempts}: {error_message}");
                }
                Ok(AgentEvent::AutoRetryEnded {
                    success,
                    attempt,
                    final_error,
                }) => {
                    eprintln!(
                        "AutoRetryEnded success={success} attempt={attempt} err={final_error:?}"
                    );
                }
                Ok(AgentEvent::ToolExecutionStarted {
                    tool_name,
                    repo_paths,
                    ..
                }) => {
                    eprintln!("Tool started: {tool_name} paths={repo_paths:?}");
                    if tool_name.eq_ignore_ascii_case("read") {
                        saw_read_start = true;
                    }
                }
                Ok(AgentEvent::ToolExecutionEnded {
                    tool_name,
                    is_error,
                    duration_ms,
                    ..
                }) => {
                    eprintln!(
                        "Tool ended: {tool_name} is_error={is_error} duration_ms={duration_ms:?}"
                    );
                    if tool_name.eq_ignore_ascii_case("read") {
                        assert!(!is_error, "read tool failed");
                        saw_read_end = true;
                    }
                }
                Ok(AgentEvent::AgentSettled { aborted }) => {
                    settled_aborted = Some(aborted);
                    break;
                }
                Ok(AgentEvent::Error(err)) => {
                    panic!("real pi emitted error: {err}");
                }
                Ok(AgentEvent::Exited { stderr_tail }) => {
                    panic!("real pi exited mid-turn: {stderr_tail}");
                }
                Ok(_) => {}
                Err(err) => panic!("event channel closed: {err}"),
            }
        }

        eprintln!("Real pi final text: {last_text:?}");
        assert_eq!(
            settled_aborted,
            Some(false),
            "expected Settled(aborted: false)"
        );
        assert!(saw_text, "expected assistant text from real pi");
        assert!(saw_read_start, "expected read ToolExecutionStarted");
        assert!(saw_read_end, "expected read ToolExecutionEnded");

        if let Some(session_file) = snapshot.session_file.as_ref() {
            assert!(
                session_file.is_file(),
                "expected session file on disk at {}",
                session_file.display()
            );
        }

        let discovered = AgentEndpoint::Local
            .list_sessions(&[(repo.clone(), Some("main".into()), true)])
            .unwrap();
        eprintln!("Discovered real pi sessions: {discovered:?}");
        assert!(
            !discovered.is_empty(),
            "expected AgentEndpoint::Local.list_sessions to discover the real .jsonl session"
        );
        assert!(discovered[0].path.is_file());
        assert!(discovered[0].message_count >= 2);

        _ = driver.send(AgentCommand::Shutdown);
        drop(driver);
    }

    #[test]
    fn scan_local_skills_parses_yaml_and_prefers_repo_over_home() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let home = dir.path().join("home");

        fs::create_dir_all(repo.join(".agents/skills/shared")).unwrap();
        fs::write(
            repo.join(".agents/skills/shared/SKILL.md"),
            "---\nname: shared-skill\ndescription: \"Repo agents version\"\n---\n# Body\n",
        )
        .unwrap();

        fs::create_dir_all(repo.join(".codex/skills/fallback-dir")).unwrap();
        fs::write(
            repo.join(".codex/skills/fallback-dir/SKILL.md"),
            "---\ndescription: 'Codex repo skill'\n---\n",
        )
        .unwrap();

        fs::create_dir_all(home.join(".agents/skills/shared")).unwrap();
        fs::write(
            home.join(".agents/skills/shared/SKILL.md"),
            "---\nname: shared-skill\ndescription: Home version should lose\n---\n",
        )
        .unwrap();

        fs::create_dir_all(home.join(".codex/skills/home-only")).unwrap();
        fs::write(
            home.join(".codex/skills/home-only/SKILL.md"),
            "---\nname: custom-home\ndescription: Home codex skill\n---\n",
        )
        .unwrap();

        // Subdir without SKILL.md should be ignored.
        fs::create_dir_all(repo.join(".agents/skills/not-a-skill")).unwrap();

        let skills = discovery::scan_local_skills_with_home(&repo, Some(&home));
        assert_eq!(skills.len(), 3);
        assert_eq!(skills[0].name, "shared-skill");
        assert_eq!(skills[0].description, "Repo agents version");
        assert!(skills[0].is_skill);

        assert_eq!(skills[1].name, "fallback-dir");
        assert_eq!(skills[1].description, "Codex repo skill");
        assert!(skills[1].is_skill);

        assert_eq!(skills[2].name, "custom-home");
        assert_eq!(skills[2].description, "Home codex skill");
        assert!(skills[2].is_skill);
    }

    #[test]
    fn acp_extended_capabilities_modes_fork_rewind_pagination_and_stale_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        let log_path = dir.path().join("acp-ext.jsonl");
        let script_path = dir.path().join("mock_acp_ext.py");

        let script = r#"#!/usr/bin/env python3
import json
import os
import sys
import time

log_path = os.environ["MOCK_ACP_EXT_LOG"]
repo_root = os.environ["MOCK_ACP_EXT_ROOT"]
mode_flag = os.environ.get("MOCK_ACP_EXT_MODE", "fork")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

def config_payload(sandbox_val="read-only"):
    return {
        "modes": {
            "availableModes": [
                {"id": "code", "name": "Code", "description": "Write code"},
                {"id": "architect", "name": "Architect", "description": "Plan only"}
            ],
            "currentModeId": "code"
        },
        "configOptions": [
            {
                "id": "model",
                "category": "model",
                "currentValue": "gpt-5",
                "options": [{"value": "gpt-5", "name": "GPT-5", "provider": "openai"}]
            },
            {
                "id": "sandbox",
                "name": "Sandbox",
                "category": "sandbox",
                "description": "Execution policy",
                "currentValue": sandbox_val,
                "options": [
                    {"value": "read-only", "name": "Read Only"},
                    {"value": "workspace-write", "name": "Workspace Write"}
                ]
            }
        ]
    }

seq = 1
turn = 0
pending_perm_prompt = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        if mode_flag == "rewind":
            caps = {
                "loadSession": True,
                "sessionCapabilities": {
                    "list": {},
                    "_meta": {"jetbrains.air.rewind": True}
                }
            }
        else:
            caps = {
                "loadSession": True,
                "promptCapabilities": {"image": True},
                "sessionCapabilities": {
                    "list": {},
                    "fork": {},
                    "title": {},
                    "_meta": {"jetbrains": {"air": {"fork": True}}}
                }
            }
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": caps}
        })
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid == "stale-missing":
            time.sleep(0.05)
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32002, "message": "Session not found"}})
        elif sid == "replay-msgid":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "user_message_chunk", "messageId": "ru-0", "content": {"type": "text", "text": "Replay turn 0"}}
                }
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "agent_message_chunk", "messageId": "ra-0", "content": {"type": "text", "text": "Replay ans 0"}}
                }
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "user_message_chunk", "messageId": "ru-1", "content": {"type": "text", "text": "Replay turn 1"}}
                }
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "agent_message_chunk", "messageId": "ra-1", "content": {"type": "text", "text": "Replay ans 1"}}
                }
            })
            res = {"sessionId": sid}
            res.update(config_payload())
            emit({"jsonrpc": "2.0", "id": req_id, "result": res})
    elif method == "session/new":
        seq += 1
        res = {"sessionId": f"new-{seq}"}
        res.update(config_payload())
        emit({"jsonrpc": "2.0", "id": req_id, "result": res})
    elif method == "session/list":
        cursor = params.get("cursor")
        if cursor == "page-2":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [{"sessionId": "s-2", "cwd": repo_root, "title": "Page 2", "updatedAt": "2026-01-01T00:00:00Z"}]
                }
            })
        else:
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [{"sessionId": "s-1", "title": "No CWD", "updatedAt": "2026-01-02T00:00:00Z"}],
                    "nextCursor": "page-2"
                }
            })
    elif method == "session/set_mode":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"update": {"sessionUpdate": "current_mode_update", "currentModeId": params.get("modeId")}}
        })
    elif method == "session/set_config_option":
        emit({"jsonrpc": "2.0", "id": req_id, "result": config_payload(params.get("value", "read-only"))})
    elif method == "session/set_title":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/fork":
        seq += 1
        res = {"sessionId": f"fork-{seq}"}
        res.update(config_payload())
        emit({"jsonrpc": "2.0", "id": req_id, "result": res})
    elif method == "_session/rewind":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        turn += 1
        text = " ".join(b.get("text", "") for b in params.get("prompt", []) if b.get("type") == "text")
        if "with-extras" in text:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "available_commands_update",
                        "availableCommands": [
                            {"name": "/review", "description": "Review code", "input": {"hint": "<branch>"}},
                            {"name": "skill:lint", "description": "Run linter", "category": "skill"}
                        ]
                    }
                }
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "plan",
                        "entries": [
                            {"content": "Inspect files", "status": "completed", "priority": "high"},
                            {"content": "Apply patch", "status": "in_progress"}
                        ]
                    }
                }
            })
            pending_perm_prompt = (req_id, turn)
            emit({
                "jsonrpc": "2.0",
                "id": "perm-ext-1",
                "method": "session/request_permission",
                "params": {
                    "toolCall": {
                        "toolCallId": "tc-perm",
                        "title": "Run cargo test",
                        "rawInput": {"command": "cargo test --lib"},
                        "locations": [{"path": os.path.join(repo_root, "src", "lib.rs"), "line": 3}]
                    },
                    "options": [
                        {"optionId": "allow_always", "name": "Always Allow", "kind": "allow_always"},
                        {"optionId": "allow_once", "name": "Allow Once", "kind": "allow_once"},
                        {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
                    ]
                }
            })
        else:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"update": {"sessionUpdate": "cursor_update", "cursorId": f"cur-{turn}"}}
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"update": {"sessionUpdate": "agent_message_chunk", "messageId": f"amsg-{turn}", "content": {"type": "text", "text": f"Reply {turn}"}}}
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn", "userMessageId": f"umsg-{turn}"}})
    elif method is None and req_id == "perm-ext-1":
        pid, pturn = pending_perm_prompt
        pending_perm_prompt = None
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"update": {"sessionUpdate": "cursor_update", "cursorId": f"cur-{pturn}"}}
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"update": {"sessionUpdate": "agent_message_chunk", "messageId": f"amsg-{pturn}", "content": {"type": "text", "text": f"Perm ok"}}}
        })
        emit({"jsonrpc": "2.0", "id": pid, "result": {"stopReason": "end_turn", "userMessageId": f"umsg-{pturn}"}})
"#;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::write(&script_path, script).unwrap();
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        fs::write(&script_path, script).unwrap();

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_EXT_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert(
            "MOCK_ACP_EXT_ROOT".into(),
            repo.to_string_lossy().into_owned(),
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "acp-ext".into(),
                    label: "ACP Ext".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: env.clone(),
                },
                session_path: Some(PathBuf::from("stale-missing")),
            })
            .unwrap();
        let events = driver.events();
        let mut buffered: Vec<AgentEvent> = Vec::new();
        fn take_event<T>(
            events: &async_channel::Receiver<AgentEvent>,
            buffered: &mut Vec<AgentEvent>,
            mut matcher: impl FnMut(&AgentEvent) -> Option<T>,
        ) -> T {
            for idx in 0..buffered.len() {
                if let Some(val) = matcher(&buffered[idx]) {
                    buffered.remove(idx);
                    return val;
                }
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                while let Ok(ev) = events.try_recv() {
                    if let Some(val) = matcher(&ev) {
                        return val;
                    }
                    buffered.push(ev);
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("Timed out waiting for agent event; buffered={buffered:?}");
        }

        // Send ListSessions immediately before Ready arrives; should run right after initialize!
        driver.send(AgentCommand::ListSessions).unwrap();

        let init_caps = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) => Some(caps.clone()),
            _ => None,
        });
        assert!(init_caps.supports_fork);
        assert!(init_caps.supports_session_fork);
        assert!(init_caps.supports_session_rename);

        let (page1, cursor1, append1) = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::SessionsListed {
                sessions,
                next_cursor,
                append,
            } => Some((sessions.clone(), next_cursor.clone(), *append)),
            _ => None,
        });
        assert!(!append1);
        assert_eq!(cursor1.as_deref(), Some("page-2"));
        assert_eq!(page1.len(), 1);
        assert_eq!(page1[0].cwd, PathBuf::new());

        driver
            .send(AgentCommand::ListSessionsMore {
                cursor: "page-2".into(),
            })
            .unwrap();
        let (page2, cursor2, append2) = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::SessionsListed {
                sessions,
                next_cursor,
                append,
            } => Some((sessions.clone(), next_cursor.clone(), *append)),
            _ => None,
        });
        assert!(append2);
        assert_eq!(cursor2, None);
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].id, "s-2");

        // Stale session/load notification + fallback to session/new + Ready + Modes + ConfigOptions.
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::Notification {
                level: NotifyLevel::Info,
                message,
            } if message.contains("not found") => Some(()),
            _ => None,
        });
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("new-2") => {
                Some(())
            }
            _ => None,
        });
        let (modes, cur_mode) = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ModesUpdated {
                modes,
                current_mode_id,
            } => Some((modes.clone(), current_mode_id.clone())),
            _ => None,
        });
        assert_eq!(modes.len(), 2);
        assert_eq!(cur_mode.as_deref(), Some("code"));
        let extra_cfg = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ConfigOptionsUpdated(opts) => Some(opts.clone()),
            _ => None,
        });
        assert_eq!(extra_cfg.len(), 1);
        assert_eq!(extra_cfg[0].id, "sandbox");
        assert_eq!(extra_cfg[0].current_value, "read-only");

        let ready_caps = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) => Some(caps.clone()),
            _ => None,
        });
        assert!(ready_caps.supports_modes);

        // SetMode + SetConfigOption.
        driver
            .send(AgentCommand::SetMode {
                mode_id: "architect".into(),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ModeChanged { mode_id } if mode_id == "architect" => Some(()),
            _ => None,
        });
        driver
            .send(AgentCommand::SetConfigOption {
                config_id: "sandbox".into(),
                value: "workspace-write".into(),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ConfigOptionsUpdated(opts)
                if opts.first().map(|o| o.current_value.as_str()) == Some("workspace-write") =>
            {
                Some(())
            }
            _ => None,
        });

        // Prompt 1: commands, plan, rich permission.
        driver
            .send(AgentCommand::Prompt {
                text: "with-extras".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let cmds = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::AvailableCommandsUpdated(cmds) => Some(cmds.clone()),
            _ => None,
        });
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "review");
        assert_eq!(cmds[0].input_hint.as_deref(), Some("<branch>"));
        assert!(!cmds[0].is_skill);
        assert_eq!(cmds[1].name, "skill:lint");
        assert!(cmds[1].is_skill);

        let plan = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::PlanUpdated(entries) => Some(entries.clone()),
            _ => None,
        });
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].priority.as_deref(), Some("high"));

        let perm_id = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Permission {
                id,
                title,
                detail,
                locations,
                options,
                ..
            }) => {
                assert_eq!(title, "Run cargo test");
                assert_eq!(detail.as_deref(), Some("cargo test --lib"));
                assert_eq!(locations, &["src/lib.rs"]);
                assert_eq!(options[0].kind, PermissionOptionKind::AllowAlways);
                assert_eq!(options[1].kind, PermissionOptionKind::AllowOnce);
                assert_eq!(options[2].kind, PermissionOptionKind::RejectOnce);
                Some(id.clone())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: perm_id,
                    value: "allow_always".into(),
                },
            ))
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // SetSessionName + ForkSession + second turn + Fork via cursorId.
        driver
            .send(AgentCommand::SetSessionName {
                name: "Renamed ACP".into(),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::SessionInfoChanged {
                name: Some(name), ..
            } if name == "Renamed ACP" => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::ForkSession).unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::SessionForked { session_id, .. } if session_id == "fork-3" => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "second turn".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let fork_msgs = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs) if msgs.len() == 2 => Some(msgs.clone()),
            _ => None,
        });
        assert_eq!(fork_msgs[0].entry_id, "acp-turn-0");
        assert_eq!(fork_msgs[1].entry_id, "acp-turn-1");

        // Fork at turn 1 (uses cursorId: "cur-1").
        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-1".into(),
            })
            .unwrap();
        let truncated = take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::TranscriptReplaced(items) => Some(items.clone()),
            _ => None,
        });
        assert_eq!(truncated.len(), 2);
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "second turn" => Some(()),
            _ => None,
        });

        // SwitchSession to replay-msgid (no cursorId, only messageId) -> Fork turn 1 via jetbrains.air.fork, then turn 0 via session/new.
        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("replay-msgid"),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::PlanUpdated(entries) if entries.is_empty() => Some(()),
            _ => None,
        });
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs) if msgs.len() == 2 => Some(msgs.clone()),
            _ => None,
        });
        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-1".into(),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "Replay turn 1" => Some(()),
            _ => None,
        });
        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-0".into(),
            })
            .unwrap();
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::TranscriptReplaced(items) if items.is_empty() => Some(()),
            _ => None,
        });
        take_event(&events, &mut buffered, |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "Replay turn 0" => Some(()),
            _ => None,
        });
        drop(driver);

        // Verify rewind mode (_session/rewind).
        let mut rewind_env = env;
        rewind_env.insert("MOCK_ACP_EXT_MODE".into(), "rewind".into());
        let rewind_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-rewind".into(),
                    label: "ACP Rewind".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: rewind_env,
                },
                session_path: None,
            })
            .unwrap();
        let rewind_events = rewind_driver.events();
        recv_until(&rewind_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        for prompt in ["t0", "t1"] {
            rewind_driver
                .send(AgentCommand::Prompt {
                    text: prompt.into(),
                    delivery: DeliveryMode::Normal,
                    images: Vec::new(),
                })
                .unwrap();
            recv_until(&rewind_events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::AgentSettled { .. } => Some(()),
                _ => None,
            });
        }
        rewind_driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-1".into(),
            })
            .unwrap();
        recv_until(&rewind_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "t1" => Some(()),
            _ => None,
        });
        drop(rewind_driver);
        thread::sleep(Duration::from_millis(50));

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(logged.iter().any(|r| {
            r["method"] == "session/set_title" && r["params"]["title"] == "Renamed ACP"
        }));
        assert!(
            logged
                .iter()
                .any(|r| { r["method"] == "session/fork" && r["params"]["cursorId"] == "cur-1" })
        );
        assert!(logged.iter().any(|r| {
            r["method"] == "session/fork"
                && r["params"]["_meta"]["jetbrains.air.fork"]["messageId"] == "ra-0"
                && r["params"]["_meta"]["jetbrains"]["air"]["fork"]["messageId"] == "ra-0"
                && r["params"]["_meta"]["jetbrains"]["air"]["fork"]["inclusive"] == true
        }));
        assert!(
            logged.iter().any(|r| {
                r["method"] == "_session/rewind" && r["params"]["messageId"] == "umsg-2"
            })
        );
    }

    fn write_python_script(dir: &Path, name: &str, script: &str) -> PathBuf {
        let script_path = dir.join(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::write(&script_path, script).unwrap();
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        fs::write(&script_path, script).unwrap();
        script_path
    }

    #[test]
    fn acp_refresh_state_preserves_streaming_assistant_and_last_usage() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_refresh.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

pending_prompt_id = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"sessionId": "acp-refresh-1"},
        })
    elif method == "session/prompt":
        pending_prompt_id = req_id
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-refresh-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Partial reply"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-refresh-1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 500,
                    "size": 10000,
                    "cost": {"amount": 0.01, "currency": "USD"},
                },
            },
        })
    elif method == "session/cancel" and pending_prompt_id is not None:
        pid = pending_prompt_id
        pending_prompt_id = None
        emit({"jsonrpc": "2.0", "id": pid, "result": {"stopReason": "cancelled"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-refresh".into(),
                    label: "ACP Refresh".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "hello".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let streaming_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageStarted {
                item:
                    TranscriptItem::Assistant {
                        id,
                        streaming: true,
                        ..
                    },
            } => Some(id.clone()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::UsageUpdated(u) if u.context_tokens == Some(500) => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::RefreshState).unwrap();
        let refreshed_messages = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state, messages, ..
            } => {
                assert!(state.is_streaming);
                Some(messages.clone())
            }
            _ => None,
        });
        match refreshed_messages.last() {
            Some(TranscriptItem::Assistant {
                id,
                blocks,
                usage,
                streaming,
                ..
            }) => {
                assert_eq!(id, &streaming_id);
                assert!(*streaming);
                assert!(matches!(
                    blocks.as_slice(),
                    [AssistantBlock::Text { text }] if text == "Partial reply"
                ));
                assert_eq!(usage.as_ref().and_then(|u| u.context_tokens), Some(500));
            }
            other => panic!("Expected streaming assistant item, got {other:?}"),
        }
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::UsageUpdated(u) if u.context_tokens == Some(500) => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::Abort).unwrap();
        let ended_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { id, .. },
            } => Some(id.clone()),
            _ => None,
        });
        assert_eq!(ended_id, streaming_id);
    }

    #[test]
    fn acp_session_load_replay_drops_foreign_session_updates() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_replay_filter.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-init"}})
    elif method == "session/load":
        sid = params.get("sessionId")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-foreign",
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Foreign user"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-foreign",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Foreign assistant"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Target user"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Target assistant"},
                },
            },
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-replay".into(),
                    label: "ACP Replay".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("acp-target"),
            })
            .unwrap();
        let messages = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state, messages, ..
            } if state.session_id.as_deref() == Some("acp-target") => Some(messages.clone()),
            _ => None,
        });

        assert_eq!(messages.len(), 2);
        assert!(matches!(
            &messages[0],
            TranscriptItem::User { text, .. } if text == "Target user"
        ));
        assert!(matches!(
            &messages[1],
            TranscriptItem::Assistant { blocks, .. }
                if matches!(blocks.as_slice(), [AssistantBlock::Text { text }] if text == "Target assistant")
        ));
    }

    #[test]
    fn acp_stale_prompt_response_ignored_after_session_switch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_stale_prompt.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

stale_prompt_id = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-s1"}})
    elif method == "session/load":
        sid = params.get("sessionId")
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/prompt":
        sid = params.get("sessionId")
        if sid == "acp-s1":
            stale_prompt_id = req_id
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-s1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "s1 partial"},
                    },
                },
            })
        elif sid == "acp-s2":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-s2",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "s2 part1 "},
                    },
                },
            })
            if stale_prompt_id is not None:
                emit({
                    "jsonrpc": "2.0",
                    "id": stale_prompt_id,
                    "result": {"stopReason": "end_turn"},
                })
                stale_prompt_id = None
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-s2",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "s2 part2"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-stale".into(),
                    label: "ACP Stale".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("acp-s1") => {
                Some(())
            }
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "first".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageUpdated { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("acp-s2"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("acp-s2") => {
                Some(())
            }
            _ => None,
        });
        // Drain RunStateChanged(Idle) from finish_session_start before sending s2 prompt.
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::RunStateChanged(AgentRunState::Idle) => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "second".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let mut settled_count = 0usize;
        let mut ended_text = None;
        let mut saw_idle_before_ended = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Idle) if ended_text.is_none() => {
                    saw_idle_before_ended = true;
                }
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant { blocks, .. },
                } => {
                    if let [AssistantBlock::Text { text }] = blocks.as_slice() {
                        ended_text = Some(text.clone());
                    }
                }
                AgentEvent::AgentSettled { .. } => {
                    settled_count += 1;
                    break;
                }
                AgentEvent::Error(err) => panic!("unexpected error: {err}"),
                _ => {}
            }
        }
        assert!(!saw_idle_before_ended);
        assert_eq!(settled_count, 1);
        assert_eq!(ended_text.as_deref(), Some("s2 part1 s2 part2"));
    }

    #[test]
    fn acp_thinking_level_choices_preserves_name_and_description() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_thinking_choices.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []},
        })
    elif method == "session/new":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "acp-tc-1",
                "configOptions": [
                    {
                        "id": "thought_level",
                        "name": "Thinking",
                        "category": "thought_level",
                        "type": "select",
                        "currentValue": "low",
                        "options": [
                            {"value": "low", "name": "Low Effort", "description": "Fast responses"},
                            {"value": "high", "name": "Deep Reasoning", "description": "Thorough thinking"},
                        ],
                    }
                ],
            },
        })
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-choices".into(),
                    label: "ACP Choices".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        let levels = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                thinking_levels, ..
            } => Some(thinking_levels.clone()),
            _ => None,
        });
        assert_eq!(levels, vec!["low", "high"]);

        let expected = vec![
            AgentConfigChoice {
                value: "low".into(),
                name: "Low Effort".into(),
                description: Some("Fast responses".into()),
            },
            AgentConfigChoice {
                value: "high".into(),
                name: "Deep Reasoning".into(),
                description: Some("Thorough thinking".into()),
            },
        ];
        let choices = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChoicesUpdated(choices) => Some(choices.clone()),
            _ => None,
        });
        assert_eq!(choices, expected);

        driver.send(AgentCommand::RefreshState).unwrap();
        let refreshed_choices = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChoicesUpdated(choices) => Some(choices.clone()),
            _ => None,
        });
        assert_eq!(refreshed_choices, expected);
    }

    #[test]
    fn pi_refresh_messages_while_streaming_preserves_id_and_deduplicates_stats() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-refresh.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_refresh.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_PI_REFRESH_LOG"]

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

is_streaming = False

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    log(cmd)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_state",
            "success": True,
            "data": {"isStreaming": is_streaming, "isCompacting": False},
        })
    elif ctype == "get_messages":
        messages = []
        if is_streaming:
            messages = [
                {"role": "user", "content": "stay-streaming", "timestamp": 1},
                {"role": "assistant", "content": [{"type": "text", "text": "Hello "}], "timestamp": 2},
            ]
        emit({
            "id": cid,
            "type": "response",
            "command": "get_messages",
            "success": True,
            "data": {"messages": messages},
        })
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {"tokens": {"input": 1, "output": 1, "total": 2}}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": "get_fork_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
    elif ctype == "prompt":
        is_streaming = True
        emit({"id": cid, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
        emit({"type": "agent_start"})
        emit({"type": "message_start", "message": {"role": "user", "content": "stay-streaming", "timestamp": 1}})
        emit({"type": "message_end", "message": {"role": "user", "content": "stay-streaming", "timestamp": 1}})
        emit({"type": "message_start", "message": {"role": "assistant", "content": [], "timestamp": 2}})
        emit({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "Hello "}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_REFRESH_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-refresh".into(),
                    label: "Pi Refresh".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "stay-streaming".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let streaming_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageStarted {
                item:
                    TranscriptItem::Assistant {
                        id,
                        streaming: true,
                        ..
                    },
            } => Some(id.clone()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageUpdated { id, .. } if id == &streaming_id => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::RefreshState).unwrap();
        let messages = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::TranscriptReplaced(messages) => Some(messages.clone()),
            _ => None,
        });
        match messages.last() {
            Some(TranscriptItem::Assistant { id, streaming, .. }) => {
                assert_eq!(id, &streaming_id);
                assert!(*streaming);
            }
            other => panic!("Expected trailing streaming assistant, got {other:?}"),
        }
        // Wait for RefreshStats / ForkMessages to flush to mock script log.
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(_) => Some(()),
            _ => None,
        });

        drop(driver);
        thread::sleep(Duration::from_millis(50));

        let stats_count = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["type"] == "get_session_stats")
            .count();
        // 1 at startup + 1 at RefreshState (deduplicated).
        assert_eq!(stats_count, 2);
    }

    #[test]
    fn pi_switch_session_cancelled_and_failed_emit_aborted_and_refresh_state() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_switch.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_state",
            "success": True,
            "data": {"sessionId": "pi-s1", "isStreaming": False, "isCompacting": False},
        })
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": "get_fork_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
    elif ctype == "switch_session":
        path = cmd.get("sessionPath", "")
        if "cancel" in path:
            emit({"id": cid, "type": "response", "command": "switch_session", "success": True, "data": {"cancelled": True}})
        else:
            emit({"id": cid, "type": "response", "command": "switch_session", "success": False, "error": "session locked"})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-switch".into(),
                    label: "Pi Switch".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("cancel.jsonl"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SwitchSessionAborted { error: None } => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionInfoChanged {
                session_id: Some(id),
                ..
            } if id == "pi-s1" => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("fail.jsonl"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SwitchSessionAborted { error: Some(err) } if err == "session locked" => {
                Some(())
            }
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Error(err) if err == "session locked" => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionInfoChanged {
                session_id: Some(id),
                ..
            } if id == "pi-s1" => Some(()),
            _ => None,
        });
    }

    #[test]
    fn prompt_rejected_emitted_on_pi_and_acp() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let pi_script = write_python_script(
            dir.path(),
            "mock_pi_reject.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({"id": cid, "type": "response", "command": "get_state", "success": True, "data": {"isStreaming": False, "isCompacting": False}})
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
    elif ctype == "prompt":
        emit({"id": cid, "type": "response", "command": "prompt", "success": False, "error": "queue full"})
"#,
        );

        let pi_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "pi-reject".into(),
                    label: "Pi Reject".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: pi_script.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let pi_events = pi_driver.events();
        recv_until(&pi_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        pi_driver
            .send(AgentCommand::Prompt {
                text: "reject-pi".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&pi_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptRejected { message, error }
                if message == "reject-pi" && error == "queue full" =>
            {
                Some(())
            }
            _ => None,
        });
        drop(pi_driver);

        let acp_script = write_python_script(
            dir.path(),
            "mock_acp_reject.py",
            r#"#!/usr/bin/env python3
import json
import sys
import time

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        time.sleep(0.15)
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []},
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-rej-1"}})
    elif method == "session/prompt":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32602, "message": "Invalid prompt"},
        })
"#,
        );

        let acp_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-reject".into(),
                    label: "ACP Reject".into(),
                    protocol: AgentProtocol::Acp,
                    command: acp_script.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let acp_events = acp_driver.events();

        // Send before initialize finishes so session_id is still None.
        acp_driver
            .send(AgentCommand::Prompt {
                text: "too-early".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptRejected { message, error }
                if message == "too-early" && error.contains("not initialized") =>
            {
                Some(())
            }
            _ => None,
        });

        recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        acp_driver
            .send(AgentCommand::Prompt {
                text: "reject-acp".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptRejected { message, error }
                if message == "reject-acp" && error.contains("Invalid prompt") =>
            {
                Some(())
            }
            _ => None,
        });
        recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });
        recv_until(&acp_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::RunStateChanged(AgentRunState::Idle) => Some(()),
            _ => None,
        });
    }

    #[test]
    fn acp_available_commands_enables_compaction_and_handles_compaction_lifecycle_and_cancel_without_stuck_tool()
     {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-compact-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_compact.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

turn = 0
for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-c1"}})
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-c1",
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [
                        {"name": "/compact", "description": "Compact context"}
                    ],
                },
            },
        })
    elif method == "session/prompt":
        turn += 1
        prompt_text = params["prompt"][0]["text"]
        if turn == 1:
            assert prompt_text == "/compact focus on rust", prompt_text
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-c1",
                    "update": {
                        "sessionUpdate": "compaction_update",
                        "compactionId": "cmp-1",
                        "status": "in_progress",
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-c1",
                    "update": {
                        "sessionUpdate": "compaction_summary_chunk",
                        "compactionId": "cmp-1",
                        "content": {"type": "text", "text": "Summary part 1. "},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-c1",
                    "update": {
                        "sessionUpdate": "compaction_update",
                        "compactionId": "cmp-1",
                        "status": "completed",
                        "summary": "Summary part 1. Summary part 2.",
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        else:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-c1",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc-cmp-2",
                        "title": "Compact conversation",
                        "status": "in_progress",
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-c1",
                    "update": {
                        "sessionUpdate": "compaction_update",
                        "compactionId": "cmp-2",
                        "status": "in_progress",
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-compact".into(),
                    label: "ACP Compact".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_compaction => Some(()),
            AgentEvent::Error(err) => panic!("unexpected ACP error: {err}"),
            _ => None,
        });

        let logged = fs::read_to_string(&log_path).unwrap();
        let init_msg: Value = logged
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v.get("method").and_then(Value::as_str) == Some("initialize"))
            .unwrap();
        assert!(
            init_msg["params"]["clientCapabilities"]["session"]["cursors"].is_object(),
            "expected client session cursors capability: {init_msg}"
        );
        assert!(
            init_msg["params"]["clientCapabilities"]["session"]["compaction"].is_object(),
            "expected client session compaction capability: {init_msg}"
        );
        assert!(
            init_msg["params"]["clientCapabilities"]["session"]["notices"].is_object(),
            "expected client session notices capability: {init_msg}"
        );

        driver
            .send(AgentCommand::Compact {
                custom_instructions: Some("  focus on rust  ".into()),
            })
            .unwrap();

        let mut saw_compacting = false;
        let mut saw_summary_item = false;
        let mut saw_compaction_ended = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Compacting) => saw_compacting = true,
                AgentEvent::MessageStarted {
                    item: TranscriptItem::CompactionSummary { summary, .. },
                } if summary == "Summary part 1. Summary part 2." => {
                    saw_summary_item = true;
                }
                AgentEvent::CompactionEnded {
                    aborted: false,
                    summary: Some(summary),
                    ..
                } if summary == "Summary part 1. Summary part 2." => {
                    saw_compaction_ended = true;
                }
                AgentEvent::RunStateChanged(AgentRunState::Idle) if saw_compaction_ended => break,
                AgentEvent::Error(err) => panic!("unexpected ACP error: {err}"),
                _ => {}
            }
        }
        assert!(saw_compacting);
        assert!(saw_summary_item);
        assert!(saw_compaction_ended);

        // Second compaction gets cancelled while tool call is still in_progress.
        driver
            .send(AgentCommand::Compact {
                custom_instructions: None,
            })
            .unwrap();
        let mut saw_settled_tool = false;
        let mut saw_aborted_compaction = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant { blocks, .. },
                } => {
                    if let [
                        AssistantBlock::ToolCall {
                            id,
                            status,
                            is_error,
                            output,
                            ..
                        },
                    ] = blocks.as_slice()
                    {
                        assert_eq!(id, "tc-cmp-2");
                        assert_eq!(*status, ToolCallStatus::Error);
                        assert!(*is_error);
                        assert_eq!(output.as_deref(), Some("Cancelled"));
                        saw_settled_tool = true;
                    }
                }
                AgentEvent::CompactionEnded { aborted: true, .. } => {
                    saw_aborted_compaction = true;
                }
                AgentEvent::RunStateChanged(AgentRunState::Idle)
                    if saw_settled_tool && saw_aborted_compaction =>
                {
                    break;
                }
                AgentEvent::Error(err) => panic!("unexpected ACP error: {err}"),
                _ => {}
            }
        }
        assert!(saw_settled_tool);
        assert!(saw_aborted_compaction);
    }

    #[test]
    fn acp_occupied_session_emits_session_occupied_and_reads_via_session_read() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_occupied.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {
                        "fork": {},
                        "_meta": {"sessionRead": {"supported": True}},
                    },
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-initial"}})
    elif method == "session/load":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32000,
                "message": "Thread already has an active writer",
                "data": {"reason": "thread_active_writer"},
            },
        })
    elif method == "_session/read":
        sid = params.get("sessionId")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "session_info_update", "title": "Occupied Title"},
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Hello from occupied"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-ro-1",
                    "title": "Compact conversation",
                    "status": "in_progress",
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Read-only reply"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "usage_update",
                    "inputTokens": 100,
                    "outputTokens": 25,
                    "totalTokens": 125,
                },
            },
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/fork":
        sid = params.get("sessionId")
        assert sid == "occupied-s1", sid
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "forked-from-ro"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-occ".into(),
                    label: "ACP Occupied".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_read => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("occupied-s1"),
            })
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err)) => {
                    panic!("occupied session must not fail driver: {err}");
                }
                AgentEvent::SessionOccupied {
                    session_id,
                    can_read,
                    message,
                } => {
                    assert_eq!(session_id, "occupied-s1");
                    assert!(can_read);
                    assert!(message.contains("active writer"));
                    break;
                }
                _ => {}
            }
        }

        driver
            .send(AgentCommand::ReadSession {
                session_id: "occupied-s1".into(),
            })
            .unwrap();

        let (sid, title, messages, usage) =
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::SessionReadOnlyLoaded {
                    session_id,
                    title,
                    messages,
                    usage,
                } => Some((
                    session_id.clone(),
                    title.clone(),
                    messages.clone(),
                    usage.clone(),
                )),
                AgentEvent::Error(err) => panic!("unexpected read error: {err}"),
                _ => None,
            });
        assert_eq!(sid, "occupied-s1");
        assert_eq!(title.as_deref(), Some("Occupied Title"));
        assert_eq!(messages.len(), 2);
        assert!(matches!(
            &messages[0],
            TranscriptItem::User { text, .. } if text == "Hello from occupied"
        ));
        assert!(matches!(
            &messages[1],
            TranscriptItem::Assistant {
                blocks,
                streaming: false,
                ..
            } if matches!(
                blocks.as_slice(),
                [
                    AssistantBlock::ToolCall {
                        id,
                        status: ToolCallStatus::Completed,
                        ..
                    },
                    AssistantBlock::Text { text }
                ] if id == "tc-ro-1" && text == "Read-only reply"
            )
        ));
        assert_eq!(usage.as_ref().map(|u| u.total_tokens), Some(125));

        driver.send(AgentCommand::ForkSession).unwrap();
        let forked_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionForked { session_id, .. } => Some(session_id.clone()),
            AgentEvent::Error(err) => panic!("unexpected fork error: {err}"),
            _ => None,
        });
        assert_eq!(forked_id, "forked-from-ro");
    }

    #[test]
    fn acp_switch_session_error_does_not_fail_previous_session_and_closes_old_session_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-switch-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_switch.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"close": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s1"}})
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid == "bad-s2":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32002, "message": "corrupt session file"},
            })
        else:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-switch".into(),
                    label: "ACP Switch".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("s1") => {
                Some(())
            }
            _ => None,
        });

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("bad-s2"),
            })
            .unwrap();
        let mut saw_aborted = false;
        let mut saw_error = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err)) => {
                    panic!("switch error must not emit RunStateChanged(Failed): {err}");
                }
                AgentEvent::SwitchSessionAborted { error: Some(err) }
                    if err.contains("corrupt session file") =>
                {
                    saw_aborted = true;
                }
                AgentEvent::Error(err) if err.contains("corrupt session file") => {
                    saw_error = true;
                }
                _ => {}
            }
            if saw_aborted && saw_error {
                break;
            }
        }
        assert!(saw_aborted);
        assert!(saw_error);

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("good-s3"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("good-s3") => {
                Some(())
            }
            _ => None,
        });

        // Wait briefly for session/close("s1") to be written to the mock log.
        let close_deadline = Instant::now() + Duration::from_secs(2);
        let mut closed_s1 = false;
        while Instant::now() < close_deadline {
            let logged = fs::read_to_string(&log_path).unwrap_or_default();
            if logged.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v.get("method").and_then(Value::as_str) == Some("session/close")
                        && v["params"]["sessionId"].as_str() == Some("s1")
                })
            }) {
                closed_s1 = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(closed_s1, "expected session/close for s1 after switch");
    }

    #[test]
    fn acp_cursor_update_before_turn_enables_fork_even_after_interrupted_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-cursor-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_cursor.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"rewind": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-cur"}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        if text == "first prompt":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "s-cur",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "first reply"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        elif text == "second prompt":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "s-cur",
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "messageId": "u2",
                        "content": {"type": "text", "text": "second prompt"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "s-cur",
                    "update": {
                        "sessionUpdate": "cursor_update",
                        "cursorId": "before:u2",
                        "anchor": {"position": "before", "messageId": "u2"},
                        "capabilities": {"rewind": {}},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "s-cur",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "second reply"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        elif text == "/compact":
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
    elif method == "_session/rewind":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-cur".into(),
                    label: "ACP Cursor".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_in_place_rewind => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::RunStateChanged(AgentRunState::Idle) => Some(()),
            _ => None,
        });

        for prompt in ["first prompt", "second prompt"] {
            driver
                .send(AgentCommand::Prompt {
                    text: prompt.into(),
                    delivery: DeliveryMode::Normal,
                    images: Vec::new(),
                })
                .unwrap();
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::AgentSettled { .. } => Some(()),
                _ => None,
            });
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::RunStateChanged(AgentRunState::Idle) => Some(()),
                _ => None,
            });
        }

        driver
            .send(AgentCommand::Compact {
                custom_instructions: None,
            })
            .unwrap();
        let fork_msgs = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs)
                if msgs.iter().any(|m| m.entry_id == "acp-turn-1") =>
            {
                Some(msgs.clone())
            }
            _ => None,
        });
        assert!(fork_msgs.iter().any(|m| m.text == "second prompt"));

        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-1".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "second prompt" => Some(()),
            AgentEvent::Error(err) => panic!("unexpected rewind error: {err}"),
            _ => None,
        });

        let logged = fs::read_to_string(&log_path).unwrap();
        assert!(
            logged.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v.get("method").and_then(Value::as_str) == Some("_session/rewind")
                        && v["params"]["cursorId"].as_str() == Some("before:u2")
                })
            }),
            "expected _session/rewind with before:u2 cursorId, got: {logged}"
        );

        // Unknown entry_id emits ForkFailed alongside Error.
        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-999".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkFailed { error } if error.contains("unknown message") => Some(()),
            _ => None,
        });
    }

    #[test]
    fn acp_delete_session_and_close_session_commands() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-del-close-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_del_close.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"delete": {}, "close": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-del-main"}})
    elif method == "session/delete":
        sid = params.get("sessionId")
        if sid == "del-fail":
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "busy"}})
        else:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-del".into(),
                    label: "ACP Delete".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        let caps = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_delete => {
                Some(caps.clone())
            }
            _ => None,
        });
        assert!(caps.supports_session_delete);
        assert!(caps.supports_session_close);
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("del-ok"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "del-ok" => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("del-fail"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: Some(err),
            } if session_id == "del-fail" && err.contains("busy") => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::CloseSession {
                session_id: "s-del-main".into(),
            })
            .unwrap();
        let close_deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_close = false;
        while Instant::now() < close_deadline {
            let logged = fs::read_to_string(&log_path).unwrap_or_default();
            if logged.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v.get("method").and_then(Value::as_str) == Some("session/close")
                        && v["params"]["sessionId"].as_str() == Some("s-del-main")
                })
            }) {
                saw_close = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_close);
    }

    #[test]
    fn pi_compact_error_clears_compacting_state_and_emits_compaction_ended() {
        let caps = crate::agent::pi::PiDriver::capabilities_spec();
        assert!(caps.supports_session_delete);
        assert!(!caps.supports_session_close);
        assert!(!caps.supports_session_read);
        assert!(!caps.supports_in_place_rewind);

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_compact_err.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({"id": cid, "type": "response", "command": "get_state", "success": True, "data": {"isStreaming": False, "isCompacting": False}})
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": "get_fork_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
    elif ctype == "compact":
        emit({"type": "compaction_start", "reason": "manual"})
        emit({"id": cid, "type": "response", "command": "compact", "success": False, "error": "compact cancelled by user"})
    elif ctype == "fork":
        emit({"id": cid, "type": "response", "command": "fork", "success": False, "error": "entry missing"})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-cmp-err".into(),
                    label: "Pi Compact Err".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Compact {
                custom_instructions: None,
            })
            .unwrap();
        let mut saw_error = false;
        let mut saw_compaction_ended = false;
        let mut saw_idle = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.recv_blocking().unwrap() {
                AgentEvent::Error(err) if err == "compact cancelled by user" => saw_error = true,
                AgentEvent::CompactionEnded {
                    aborted: true,
                    error_message: Some(err),
                    ..
                } if err == "compact cancelled by user" => saw_compaction_ended = true,
                AgentEvent::RunStateChanged(AgentRunState::Idle) if saw_compaction_ended => {
                    saw_idle = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_error);
        assert!(saw_compaction_ended);
        assert!(saw_idle);

        driver
            .send(AgentCommand::Fork {
                entry_id: "missing".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkFailed { error } if error == "entry missing" => Some(()),
            _ => None,
        });
    }

    #[test]
    fn codex_rollout_reader_parses_messages_reasoning_tool_calls_and_usage() {
        let dir = tempfile::tempdir().unwrap();
        let codex_home = dir.path().join("codex-home");
        let sess_dir = codex_home.join("sessions/2026/05/01");
        let arch_dir = codex_home.join("archived_sessions");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::create_dir_all(&arch_dir).unwrap();

        let rollout_path = sess_dir.join("rollout-2026-05-01T10-00-00-sess-123.jsonl");
        let lines = [
            json!({
                "timestamp": "2026-05-01T10:00:00Z",
                "type": "session_meta",
                "payload": {
                    "cwd": "/tmp/codex-repo",
                    "title": "Fix Codex Rollout",
                    "git": {"branch": "main"}
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:01Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Inspect Cargo.toml"}]
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:02Z",
                "type": "response_item",
                "payload": {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "Check package dependencies"}]
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:03Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "call_id": "call-1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"/tmp/codex-repo/Cargo.toml\"}"
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:04Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call-1",
                    "output": "[package]\nname = \"stroll\""
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:05Z",
                "type": "response_item",
                "payload": {
                    "type": "custom_tool_call",
                    "call_id": "call-2",
                    "name": "shell",
                    "input": "cargo check"
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:06Z",
                "type": "response_item",
                "payload": {
                    "type": "custom_tool_call_output",
                    "call_id": "call-2",
                    "output": "{\"output\":\"build failed\",\"metadata\":{\"exit_code\":1}}"
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:07Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Build failed on check."}]
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:08Z",
                "type": "event_msg",
                "payload": {
                    "type": "context_compacted",
                    "summary": "Compacted earlier turns"
                }
            }),
            json!({
                "timestamp": "2026-05-01T10:00:09Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 800,
                            "output_tokens": 200,
                            "cached_input_tokens": 300,
                            "total_tokens": 1000
                        },
                        "model_context_window": 4000
                    }
                }
            }),
        ];
        let body = lines
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&rollout_path, body).unwrap();

        let arch_path = arch_dir.join("arch-456.jsonl");
        fs::write(
            &arch_path,
            serde_json::to_string(&json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": "archived hello"}
            }))
            .unwrap(),
        )
        .unwrap();

        let mut env = HashMap::new();
        env.insert(OsString::from("CODEX_HOME"), codex_home.into_os_string());

        let loaded = discovery::read_codex_session_rollout("sess-123", Some(&env))
            .unwrap()
            .expect("expected rollout session");
        assert_eq!(loaded.title.as_deref(), Some("Fix Codex Rollout"));
        assert_eq!(loaded.messages.len(), 3);
        assert!(matches!(
            &loaded.messages[0],
            TranscriptItem::User { text, .. } if text == "Inspect Cargo.toml"
        ));
        match &loaded.messages[1] {
            TranscriptItem::Assistant {
                blocks, streaming, ..
            } => {
                assert!(!streaming);
                assert_eq!(blocks.len(), 4);
                assert!(matches!(
                    &blocks[0],
                    AssistantBlock::Thinking { thinking, .. } if thinking == "Check package dependencies"
                ));
                assert!(matches!(
                    &blocks[1],
                    AssistantBlock::ToolCall {
                        id,
                        name,
                        status: ToolCallStatus::Completed,
                        output: Some(out),
                        is_error: false,
                        repo_paths,
                        ..
                    } if id == "call-1" && name == "read_file" && out.contains("stroll") && repo_paths == &vec!["Cargo.toml".to_owned()]
                ));
                assert!(matches!(
                    &blocks[2],
                    AssistantBlock::ToolCall {
                        id,
                        name,
                        status: ToolCallStatus::Error,
                        output: Some(out),
                        is_error: true,
                        ..
                    } if id == "call-2" && name == "shell" && out == "build failed"
                ));
                assert!(matches!(
                    &blocks[3],
                    AssistantBlock::Text { text } if text == "Build failed on check."
                ));
            }
            other => panic!("unexpected item: {other:?}"),
        }
        assert!(matches!(
            &loaded.messages[2],
            TranscriptItem::CompactionSummary { summary, .. } if summary == "Compacted earlier turns"
        ));

        let usage = loaded.usage.expect("expected usage");
        assert_eq!(usage.input, 800);
        assert_eq!(usage.output, 200);
        assert_eq!(usage.cache_read, 300);
        assert_eq!(usage.total_tokens, 1000);
        assert_eq!(usage.context_window, Some(4000));
        assert_eq!(usage.context_percent, Some(25.0));

        let archived = discovery::read_codex_session_rollout("arch-456", Some(&env))
            .unwrap()
            .expect("expected archived rollout");
        assert_eq!(archived.messages.len(), 1);
        assert!(
            discovery::read_codex_session_rollout("missing-id", Some(&env))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn acp_process_pool_multiplexes_across_cwds_and_isolates_sessions() {
        use crate::agent::acp::AcpEndpointKey;
        use crate::remote::SshTarget;

        // Verify AcpEndpointKey distinguishes distinct SSH destinations.
        let local_key = AcpEndpointKey::from_endpoint(&AgentEndpoint::Local);
        assert_eq!(local_key, AcpEndpointKey::Local);
        let target_a = SshTarget {
            host: "alice@example.com".into(),
            port: None,
            path: PathBuf::from("/repo-a"),
        };
        let target_b = SshTarget {
            host: "bob@example.com".into(),
            port: None,
            path: PathBuf::from("/repo-a"),
        };
        let target_c = SshTarget {
            host: "alice@example.com".into(),
            port: Some(2222),
            path: PathBuf::from("/repo-a"),
        };
        assert_ne!(
            AcpEndpointKey::Remote {
                user: Some("alice".into()),
                host: "example.com".into(),
                port: None,
            },
            AcpEndpointKey::Remote {
                user: Some("bob".into()),
                host: "example.com".into(),
                port: None,
            }
        );
        assert_ne!(
            AcpEndpointKey::Remote {
                user: Some("alice".into()),
                host: "example.com".into(),
                port: None,
            },
            AcpEndpointKey::Remote {
                user: Some("alice".into()),
                host: "example.com".into(),
                port: Some(2222),
            }
        );
        assert_eq!(target_a.host, "alice@example.com");
        assert_eq!(target_b.host, "bob@example.com");
        assert_eq!(target_c.port, Some(2222));

        let dir = tempfile::tempdir().unwrap();
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let log_path = dir.path().join("pool-log.jsonl");
        let pid_path = dir.path().join("pool-pids.txt");

        let script_path = write_python_script(
            dir.path(),
            "mock_acp_pool.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_POOL_LOG"]
pid_path = os.environ["MOCK_POOL_PIDS"]

with open(pid_path, "a", encoding="utf-8") as f:
    f.write(f"{os.getpid()}\n")

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

session_seq = 0
sessions = {}

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "close": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        session_seq += 1
        sid = f"pool-sess-{session_seq}"
        cwd = params.get("cwd", "")
        sessions[sid] = cwd
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/list":
        cwd = params.get("cwd", "")
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessions": [
                    {
                        "sessionId": f"listed-{os.path.basename(cwd)}",
                        "cwd": cwd,
                        "title": f"Session for {os.path.basename(cwd)}",
                        "updatedAt": "2026-01-01T10:00:00Z",
                    }
                ]
            },
        })
    elif method == "session/prompt":
        sid = params.get("sessionId")
        cwd = sessions.get(sid, "")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"reply:{sid}:{os.path.basename(cwd)}"},
                },
            },
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_POOL_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert(
            "MOCK_POOL_PIDS".into(),
            pid_path.to_string_lossy().into_owned(),
        );
        let profile = AgentProfile {
            id: "acp-pool".into(),
            label: "ACP Pool".into(),
            protocol: AgentProtocol::Acp,
            command: script_path.to_string_lossy().into_owned(),
            args: Vec::new(),
            env,
        };

        let hub = ProjectAgentHub::new();
        let handle_a = hub
            .start_session(
                repo_a.clone(),
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo_a.clone(),
                    cwd: repo_a.clone(),
                    profile: profile.clone(),
                    session_path: None,
                },
            )
            .unwrap();
        let handle_b = hub
            .start_session(
                repo_b.clone(),
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo_b.clone(),
                    cwd: repo_b.clone(),
                    profile,
                    session_path: None,
                },
            )
            .unwrap();

        let events_a = handle_a.driver.events();
        let events_b = handle_b.driver.events();

        let sid_a = recv_until(&events_a, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => state.session_id.clone(),
            _ => None,
        });
        recv_until(&events_a, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(_) => Some(()),
            _ => None,
        });
        let sid_b = recv_until(&events_b, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => state.session_id.clone(),
            _ => None,
        });
        recv_until(&events_b, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(_) => Some(()),
            _ => None,
        });
        assert_ne!(sid_a, sid_b);

        // Prompts route session/update exclusively to the matching slot.
        handle_a
            .driver
            .send(AgentCommand::Prompt {
                text: "hi a".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let reply_a = recv_until(&events_a, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { blocks, .. },
            } => blocks.iter().find_map(|b| match b {
                AssistantBlock::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(reply_a, format!("reply:{sid_a}:repo-a"));
        assert!(
            events_b.try_recv().is_err(),
            "slot B must not receive slot A updates"
        );

        // ListSessions isolates cwd per slot.
        handle_a.driver.send(AgentCommand::ListSessions).unwrap();
        handle_b.driver.send(AgentCommand::ListSessions).unwrap();
        let list_a = recv_until(&events_a, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let list_b = recv_until(&events_b, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert_eq!(list_a[0].id, "listed-repo-a");
        assert_eq!(list_b[0].id, "listed-repo-b");

        // Shutting down slot A keeps the shared host warm for slot B.
        handle_a.driver.send(AgentCommand::Shutdown).unwrap();
        drop(handle_a);

        handle_b
            .driver
            .send(AgentCommand::Prompt {
                text: "hi b".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let reply_b = recv_until(&events_b, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { blocks, .. },
            } => blocks.iter().find_map(|b| match b {
                AssistantBlock::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        });
        assert_eq!(reply_b, format!("reply:{sid_b}:repo-b"));

        // Verify only one OS process was spawned and initialize ran once.
        let pids: Vec<String> = fs::read_to_string(&pid_path)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            pids.len(),
            1,
            "expected exactly 1 pooled ACP process: {pids:?}"
        );

        hub.shutdown_pooled_processes();

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect();
        let init_count = logged
            .iter()
            .filter(|v| v.get("method").and_then(Value::as_str) == Some("initialize"))
            .count();
        assert_eq!(init_count, 1);
        let closed_sids: Vec<&str> = logged
            .iter()
            .filter(|v| v.get("method").and_then(Value::as_str) == Some("session/close"))
            .filter_map(|v| v["params"]["sessionId"].as_str())
            .collect();
        assert!(
            closed_sids.is_empty(),
            "Shutdown/shutdown_pooled_processes must not emit session/close, got {closed_sids:?}"
        );
    }

    #[test]
    fn acp_standalone_close_session_then_shutdown_delivers_close_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("close-shutdown-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_close_race.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"sessionCapabilities": {"close": {}}},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "standalone-s1"}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-close-race".into(),
                    label: "ACP Close Race".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        let sid = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => state.session_id.clone(),
            _ => None,
        });

        driver
            .send(AgentCommand::CloseSession {
                session_id: sid.clone(),
            })
            .unwrap();
        driver.send(AgentCommand::Shutdown).unwrap();
        drop(driver);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_close = false;
        while Instant::now() < deadline {
            let logged = fs::read_to_string(&log_path).unwrap_or_default();
            if logged.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v.get("method").and_then(Value::as_str) == Some("session/close")
                        && v["params"]["sessionId"].as_str() == Some(sid.as_str())
                })
            }) {
                saw_close = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_close, "expected session/close before standalone exit");
    }

    #[test]
    fn acp_prompt_rejected_rolls_back_optimistic_user_message_and_turns() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_rollback.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []},
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "rb-s1"}})
    elif method == "session/prompt":
        prompt_blocks = params.get("prompt", [])
        text = " ".join(b.get("text", "") for b in prompt_blocks if b.get("type") == "text")
        if text == "fail-me":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32602, "message": "Rejected turn"},
            })
        else:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "rb-s1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Accepted"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-rb".into(),
                    label: "ACP Rollback".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "fail-me".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let replaced_after_reject = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::TranscriptReplaced(msgs) => Some(msgs.clone()),
            _ => None,
        });
        assert!(
            replaced_after_reject.is_empty(),
            "rejected optimistic user item must emit TranscriptReplaced: {replaced_after_reject:?}"
        );
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptRejected { message, .. } if message == "fail-me" => Some(()),
            _ => None,
        });
        let fork_msgs_after_reject = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs) => Some(msgs.clone()),
            _ => None,
        });
        assert!(
            fork_msgs_after_reject.is_empty(),
            "rejected turn must be rolled back from user_turns: {fork_msgs_after_reject:?}"
        );

        driver.send(AgentCommand::RefreshState).unwrap();
        let msgs_after_reject = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => Some(messages.clone()),
            _ => None,
        });
        assert!(
            msgs_after_reject.is_empty(),
            "rejected optimistic user item must be rolled back: {msgs_after_reject:?}"
        );

        driver
            .send(AgentCommand::Prompt {
                text: "succeed-me".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::RefreshState).unwrap();
        let msgs_after_retry = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => Some(messages.clone()),
            _ => None,
        });
        assert_eq!(msgs_after_retry.len(), 2);
        assert!(matches!(
            &msgs_after_retry[0],
            TranscriptItem::User { text, .. } if text == "succeed-me"
        ));
    }

    #[test]
    fn acp_unsupported_image_prompt_rejects_without_dropping_and_supported_image_marks_transcript()
    {
        use crate::agent::protocol::AgentImage;

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("img-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_img.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_IMG_LOG"]
allow_img = os.environ.get("MOCK_ALLOW_IMAGE") == "1"

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "promptCapabilities": {"image": allow_img},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "img-s1"}})
    elif method == "session/prompt":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let mut env_no_img = BTreeMap::new();
        env_no_img.insert(
            "MOCK_IMG_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "acp-no-img".into(),
                    label: "ACP No Img".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: env_no_img,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "describe this".into(),
                delivery: DeliveryMode::Normal,
                images: vec![AgentImage {
                    data: "AAAA".into(),
                    mime_type: "image/png".into(),
                }],
            })
            .unwrap();
        let rejected_err = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::PromptRejected { message, error } if message == "describe this" => {
                Some(error.clone())
            }
            _ => None,
        });
        assert!(rejected_err.contains("image"), "{rejected_err}");
        let logged = fs::read_to_string(&log_path).unwrap();
        assert!(!logged.contains("session/prompt"), "{logged}");
        drop(driver);

        // Supported image prompt shows marker in optimistic user transcript item.
        let mut env_img = BTreeMap::new();
        env_img.insert(
            "MOCK_IMG_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env_img.insert("MOCK_ALLOW_IMAGE".into(), "1".into());
        let driver2 = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-img".into(),
                    label: "ACP Img".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: env_img,
                },
                session_path: None,
            })
            .unwrap();
        let events2 = driver2.events();
        recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        driver2
            .send(AgentCommand::Prompt {
                text: String::new(),
                delivery: DeliveryMode::Normal,
                images: vec![AgentImage {
                    data: "AAAA".into(),
                    mime_type: "image/png".into(),
                }],
            })
            .unwrap();
        let started_text = recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageStarted {
                item: TranscriptItem::User { text, .. },
            } => Some(text.clone()),
            _ => None,
        });
        assert!(started_text.contains("image"), "{started_text}");
    }

    #[test]
    fn acp_list_sessions_more_empty_cursor_or_unsupported_emits_append_result() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_no_list.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

allow_list = os.environ.get("MOCK_ALLOW_LIST") == "1"

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        caps = {"sessionCapabilities": {"list": {}}} if allow_list else {}
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": caps, "authMethods": []},
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "list-s1"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "acp-no-list".into(),
                    label: "ACP No List".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        driver
            .send(AgentCommand::ListSessionsMore {
                cursor: "cursor-1".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed {
                sessions,
                next_cursor: None,
                append: true,
            } if sessions.is_empty() => Some(()),
            _ => None,
        });
        drop(driver);

        let mut env = BTreeMap::new();
        env.insert("MOCK_ALLOW_LIST".into(), "1".into());
        let driver2 = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-empty-cursor".into(),
                    label: "ACP Empty Cursor".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events2 = driver2.events();
        recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        driver2
            .send(AgentCommand::ListSessionsMore {
                cursor: "   ".into(),
            })
            .unwrap();
        recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed {
                sessions,
                next_cursor: None,
                append: true,
            } if sessions.is_empty() => Some(()),
            _ => None,
        });
    }

    #[test]
    fn pi_refresh_state_during_startup_skips_duplicate_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-startup-refresh.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_startup_refresh.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys
import time

log_path = os.environ["MOCK_PI_LOG"]

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(cmd) + "\n")
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        time.sleep(0.15)
        emit({"id": cid, "type": "response", "command": "get_state", "success": True, "data": {"isStreaming": False, "isCompacting": False}})
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": "get_fork_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-refresh".into(),
                    label: "Pi Refresh".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        // RefreshState while startup handshake is still in flight must be ignored.
        driver.send(AgentCommand::RefreshState).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        // Give the script a brief moment in case a duplicate get_state was sent.
        thread::sleep(Duration::from_millis(100));

        let get_state_count = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter(|l| {
                serde_json::from_str::<Value>(l)
                    .is_ok_and(|v| v.get("type").and_then(Value::as_str) == Some("get_state"))
            })
            .count();
        assert_eq!(
            get_state_count, 1,
            "expected only 1 get_state during startup"
        );

        // Post-startup RefreshState still works normally.
        driver.send(AgentCommand::RefreshState).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::TranscriptReplaced(_) => Some(()),
            _ => None,
        });
        let get_state_count_after = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter(|l| {
                serde_json::from_str::<Value>(l)
                    .is_ok_and(|v| v.get("type").and_then(Value::as_str) == Some("get_state"))
            })
            .count();
        assert_eq!(get_state_count_after, 2);
    }

    #[test]
    fn acp_subagent_lifecycle_patch_routing_permissions_cancel_and_capability_prompt() {
        use crate::agent::protocol::{
            AssistantBlock, DeliveryMode, InteractionRequest, InteractionResponse, SubagentState,
            TranscriptItem,
        };

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("subagent-acp-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_subagent.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_SUB_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

prompt_req_id = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "root-1"}})
    elif method == "session/prompt":
        params = msg.get("params") or {}
        sid = params.get("sessionId")
        if sid == "root-1":
            prompt_req_id = req_id
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "root-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Delegating task"},
                    },
                },
            })
            # Initial subagent announcement
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "root-1",
                    "update": {
                        "sessionUpdate": "subagent_update",
                        "sessionId": "sub-1",
                        "title": "Explorer",
                        "description": "Search repo",
                        "capabilities": {"cancel": True},
                        "state": {"state": "running"},
                    },
                },
            })
            # Partial patch preserving title/description + nested child + child tool/message/permission
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "root-1",
                    "update": {
                        "sessionUpdate": "subagent_update",
                        "sessionId": "sub-1",
                        "state": {"state": "requires_action"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sub-1",
                    "update": {
                        "sessionUpdate": "subagent_update",
                        "sessionId": "sub-2",
                        "title": "Deep Worker",
                        "capabilities": {"cancel": True, "prompt": True},
                        "state": {"state": "running"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sub-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Inspecting module"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sub-1",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc-sub-1",
                        "title": "Delegate",
                        "status": "completed",
                        "content": [{"type": "session", "sessionId": "sub-2"}],
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sub-1",
                    "update": {
                        "sessionUpdate": "session_message",
                        "messageId": "sm-1",
                        "senderSessionId": "root-1",
                        "recipientSessionId": "sub-1",
                        "content": {"type": "text", "text": "Focus on auth"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "id": 9001,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "sub-1",
                    "toolCall": {"title": "Run check"},
                    "options": [{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}],
                },
            })
        elif sid == "sub-2":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sub-2",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "Direct prompt ack"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"stopReason": "end_turn"},
            })
    elif method is None and req_id == 9001:
        # Permission response received; null-clear description on sub-1 and finish root prompt
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-1",
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-1",
                    "description": None,
                    "state": {"state": "idle", "stopReason": "end_turn"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-1",
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-2",
                    "state": {"state": "idle", "stopReason": "end_turn"},
                },
            },
        })
        if prompt_req_id is not None:
            emit({
                "jsonrpc": "2.0",
                "id": prompt_req_id,
                "result": {"stopReason": "end_turn"},
            })
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_SUB_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-subagent".into(),
                    label: "ACP Subagent".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "Investigate".into(),
                images: Vec::new(),
                delivery: DeliveryMode::Normal,
            })
            .unwrap();

        let mut saw_requires_action_preserved_title = false;
        let mut saw_nested_sub2 = false;
        let mut saw_session_tool_content = false;
        let mut saw_session_message = false;
        let mut perm_req_id = None;

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentUpdated(info) => {
                if info.session_id == "sub-1"
                    && matches!(info.state, SubagentState::RequiresAction)
                    && info.title.as_deref() == Some("Explorer")
                    && info.description.as_deref() == Some("Search repo")
                    && info.capabilities.can_cancel
                    && !info.capabilities.can_prompt
                {
                    saw_requires_action_preserved_title = true;
                }
                if info.session_id == "sub-2" && info.parent_session_id == "sub-1" {
                    saw_nested_sub2 = true;
                }
                None
            }
            AgentEvent::SubagentEvent { session_id, event } if session_id == "sub-1" => {
                match event.as_ref() {
                    AgentEvent::MessageUpdated { blocks, .. }
                    | AgentEvent::MessageStarted {
                        item: TranscriptItem::Assistant { blocks, .. },
                    } => {
                        for b in blocks {
                            if let AssistantBlock::ToolCall {
                                output: Some(out), ..
                            } = b
                                && out.contains("sub-2")
                            {
                                saw_session_tool_content = true;
                            }
                        }
                    }
                    AgentEvent::MessageStarted {
                        item: TranscriptItem::SessionMessage { text, .. },
                    } if text == "Focus on auth" => {
                        saw_session_message = true;
                    }
                    _ => {}
                }
                None
            }
            AgentEvent::InteractionRequested(InteractionRequest::Permission {
                id,
                source_session_id,
                source_session_title,
                ..
            }) => {
                assert_eq!(source_session_id.as_deref(), Some("sub-1"));
                assert_eq!(source_session_title.as_deref(), Some("Explorer"));
                perm_req_id = Some(id.clone());
                Some(())
            }
            _ => None,
        });

        assert!(saw_requires_action_preserved_title);
        assert!(saw_nested_sub2);
        assert!(saw_session_tool_content);
        assert!(saw_session_message);

        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: perm_req_id.unwrap(),
                    value: "allow_once".into(),
                },
            ))
            .unwrap();

        let mut saw_cleared_description = false;
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentUpdated(info)
                if info.session_id == "sub-1"
                    && matches!(info.state, SubagentState::Idle { .. })
                    && info.description.is_none() =>
            {
                saw_cleared_description = true;
                None
            }
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });
        assert!(saw_cleared_description);

        // Capability gating: sub-1 does NOT support prompt -> PromptRejected locally without RPC
        driver
            .send(AgentCommand::PromptSubagent {
                session_id: "sub-1".into(),
                text: "blocked".into(),
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentEvent { session_id, event }
                if session_id == "sub-1"
                    && matches!(event.as_ref(), AgentEvent::PromptRejected { .. }) =>
            {
                Some(())
            }
            _ => None,
        });

        // CancelSubagent sends session/cancel with child sessionId
        driver
            .send(AgentCommand::CancelSubagent {
                session_id: "sub-1".into(),
            })
            .unwrap();

        // Phase 2: sub-2 supports prompt -> dispatches session/prompt to sub-2
        driver
            .send(AgentCommand::PromptSubagent {
                session_id: "sub-2".into(),
                text: "direct msg".into(),
                images: Vec::new(),
            })
            .unwrap();
        let mut saw_sub2_text = false;
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentEvent { session_id, event } if session_id == "sub-2" => {
                match event.as_ref() {
                    AgentEvent::MessageEnded {
                        item: TranscriptItem::Assistant { blocks, .. },
                    } => {
                        if blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text.contains("Direct prompt ack"))) {
                            saw_sub2_text = true;
                        }
                    }
                    AgentEvent::AgentSettled { .. } => return Some(()),
                    _ => {}
                }
                None
            }
            _ => None,
        });
        assert!(saw_sub2_text);

        // Verify logged RPCs
        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let init = logged
            .iter()
            .find(|v| v.get("method").and_then(Value::as_str) == Some("initialize"))
            .unwrap();
        assert_eq!(
            init.pointer("/params/clientCapabilities/subagents"),
            Some(&json!({}))
        );
        assert!(logged.iter().any(|v| {
            v.get("method").and_then(Value::as_str) == Some("session/cancel")
                && v.pointer("/params/sessionId").and_then(Value::as_str) == Some("sub-1")
        }));
        assert!(!logged.iter().any(|v| {
            v.get("method").and_then(Value::as_str) == Some("session/prompt")
                && v.pointer("/params/sessionId").and_then(Value::as_str) == Some("sub-1")
        }));
        assert!(logged.iter().any(|v| {
            v.get("method").and_then(Value::as_str) == Some("session/prompt")
                && v.pointer("/params/sessionId").and_then(Value::as_str) == Some("sub-2")
        }));
    }

    #[test]
    fn acp_session_load_replays_recursive_subagents() {
        use crate::agent::protocol::{AssistantBlock, SubagentState, TranscriptItem};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_subagent_load.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/load":
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-load",
                "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "Load root"}},
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-load",
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-load-1",
                    "title": "Child One",
                    "state": {"state": "idle", "stopReason": "end_turn"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sub-load-1",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Child reply"}},
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sub-load-1",
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-load-2",
                    "title": "Grandchild Two",
                    "state": {"state": "idle", "stopReason": "end_turn"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sub-load-2",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Grandchild reply"}},
            },
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "root-load"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-load-sub".into(),
                    label: "ACP Load Sub".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: Some(PathBuf::from("root-load")),
            })
            .unwrap();
        let events = driver.events();
        let mut saw_ready = false;
        let mut loaded = Vec::new();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => {
                saw_ready = true;
                None
            }
            AgentEvent::SubagentHistoryLoaded { info, messages, .. } => {
                loaded.push((info.clone(), messages.clone()));
                (saw_ready && loaded.len() >= 2).then_some(())
            }
            _ => None,
        });

        let sub1 = loaded
            .iter()
            .find(|(i, _)| i.session_id == "sub-load-1")
            .unwrap();
        assert_eq!(sub1.0.parent_session_id, "root-load");
        assert!(matches!(sub1.0.state, SubagentState::Idle { .. }));
        assert!(sub1.1.iter().any(|item| matches!(
            item,
            TranscriptItem::Assistant { blocks, .. }
            if blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text.contains("Child reply")))
        )));

        let sub2 = loaded
            .iter()
            .find(|(i, _)| i.session_id == "sub-load-2")
            .unwrap();
        assert_eq!(sub2.0.parent_session_id, "sub-load-1");
        assert!(sub2.1.iter().any(|item| matches!(
            item,
            TranscriptItem::Assistant { blocks, .. }
            if blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text.contains("Grandchild reply")))
        )));
    }

    #[test]
    fn acp_initial_load_codex_missing_rollout_falls_back_to_new_session_and_surfaces_error_details()
    {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_codex_missing_rollout.py",
            r#"#!/usr/bin/env python3
import json
import sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid in ("missing-codex-initial", "missing-codex-switch"):
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32603,
                    "message": "Internal error",
                    "data": {
                        "details": "no rollout found for thread id 01a286e5-8b3a-78a3-b949-975f5aeac136"
                    },
                },
            })
        else:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "fresh-codex-1"}})
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "codex-missing".into(),
                    label: "Codex Missing".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: Some(PathBuf::from("missing-codex-initial")),
            })
            .unwrap();
        let events = driver.events();

        let mut saw_notice = false;
        let mut saw_ready = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(saw_notice && saw_ready) {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err)) => {
                    panic!(
                        "missing rollout initial restore must fall back instead of failing: {err}"
                    );
                }
                AgentEvent::Notification {
                    level: NotifyLevel::Info,
                    message,
                } if message.contains("not found") => {
                    saw_notice = true;
                }
                AgentEvent::Ready { state, .. }
                    if state.session_id.as_deref() == Some("fresh-codex-1") =>
                {
                    saw_ready = true;
                }
                _ => {}
            }
        }
        assert!(saw_notice, "expected missing-session info notification");
        assert!(saw_ready, "expected fallback session/new Ready event");

        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("missing-codex-switch"),
            })
            .unwrap();

        let expected_detail = "Internal error: no rollout found for thread id 01a286e5-8b3a-78a3-b949-975f5aeac136 (code -32603)";
        let mut saw_aborted = false;
        let mut saw_error = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(saw_aborted && saw_error) {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err)) => {
                    panic!("switch error must not emit RunStateChanged(Failed): {err}");
                }
                AgentEvent::SwitchSessionAborted { error: Some(err) }
                    if err.contains(expected_detail) =>
                {
                    saw_aborted = true;
                }
                AgentEvent::Error(err) if err.contains(expected_detail) => {
                    saw_error = true;
                }
                _ => {}
            }
        }
        assert!(saw_aborted, "expected SwitchSessionAborted with details");
        assert!(saw_error, "expected AgentEvent::Error with details");
    }

    #[test]
    fn acp_closes_previous_session_on_new_fork_and_occupied_switch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-close-transitions.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_close_transitions.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_ACP_LOG"]
new_seq = 0
fork_seq = 0
turn = 0

def log(msg):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(msg) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"fork": {}, "close": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        new_seq += 1
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": f"new-{new_seq}"}})
    elif method == "session/prompt":
        turn += 1
        sid = params.get("sessionId")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": sid, "update": {"sessionUpdate": "cursor_update", "cursorId": f"cur-{turn}"}},
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Reply {turn}"}}},
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
    elif method == "session/fork":
        fork_seq += 1
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": f"fork-{fork_seq}"}})
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid == "occupied-s":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32002,
                    "message": "Session already has an active writer",
                    "data": {"reason": "thread_active_writer"},
                },
            })
        else:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-close-trans".into(),
                    label: "ACP Close Transitions".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("new-1") => {
                Some(())
            }
            _ => None,
        });

        // 1. NewSession closes `new-1` and opens `new-2`.
        driver.send(AgentCommand::NewSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("new-2") => {
                Some(())
            }
            _ => None,
        });

        // 2. ForkSession closes `new-2` and switches to `fork-1`.
        driver.send(AgentCommand::ForkSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionForked { session_id, .. } if session_id == "fork-1" => Some(()),
            _ => None,
        });

        // 3. Prompt twice so turn 2 has prev_cursor_id, then ForkAtMessage closes `fork-1` -> `fork-2`.
        for text in ["turn 1", "turn 2"] {
            driver
                .send(AgentCommand::Prompt {
                    text: text.into(),
                    delivery: DeliveryMode::Normal,
                    images: Vec::new(),
                })
                .unwrap();
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::AgentSettled { .. } => Some(()),
                _ => None,
            });
        }
        driver
            .send(AgentCommand::Fork {
                entry_id: "acp-turn-1".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "turn 2" => Some(()),
            _ => None,
        });

        // 4. Switching to an occupied session closes `fork-2`.
        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("occupied-s"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionOccupied { session_id, .. } if session_id == "occupied-s" => {
                Some(())
            }
            _ => None,
        });

        // Give the driver loop a brief moment to flush the log entries.
        let expected_closed = ["new-1", "new-2", "fork-1", "fork-2"];
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut closed_ids = Vec::new();
        while Instant::now() < deadline {
            closed_ids = fs::read_to_string(&log_path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|v| v.get("method").and_then(Value::as_str) == Some("session/close"))
                .filter_map(|v| {
                    v.get("params")
                        .and_then(|p| p.get("sessionId"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .collect();
            if expected_closed
                .iter()
                .all(|sid| closed_ids.iter().any(|c| c == sid))
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        for sid in expected_closed {
            assert!(
                closed_ids.iter().any(|c| c == sid),
                "expected session/close for {sid}, got {closed_ids:?}"
            );
        }
    }

    #[test]
    fn pi_new_session_errors_and_missing_startup_session_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-fallback-log.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_fallback.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_PI_LOG"]
with open(log_path, "a", encoding="utf-8") as f:
    f.write(json.dumps({"argv": sys.argv[1:]}) + "\n")

if "--session" in sys.argv[1:]:
    sys.stderr.write("ENOENT: no such file or directory, open missing.jsonl\n")
    sys.stderr.flush()
    sys.exit(1)

new_mode = os.environ.get("MOCK_PI_NEW_MODE", "ok")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    cid = cmd.get("id")
    if ctype == "get_state":
        emit({
            "id": cid,
            "type": "response",
            "command": "get_state",
            "success": True,
            "data": {"sessionId": "pi-fresh-1", "isStreaming": False, "isCompacting": False},
        })
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": "get_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": "get_available_models", "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": "get_session_stats", "success": True, "data": {}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": "get_fork_messages", "success": True, "data": {"messages": []}})
    elif ctype == "get_commands":
        emit({"id": cid, "type": "response", "command": "get_commands", "success": True, "data": {"commands": []}})
    elif ctype == "new_session":
        if new_mode == "cancel":
            emit({"id": cid, "type": "response", "command": "new_session", "success": True, "data": {"cancelled": True}})
            new_mode = "fail"
        else:
            emit({"id": cid, "type": "response", "command": "new_session", "success": False, "error": "new session rejected"})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_PI_NEW_MODE".into(), "cancel".into());

        // 1. Missing --session startup file automatically falls back to a fresh launch without --session.
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-fallback".into(),
                    label: "Pi Fallback".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: Some(PathBuf::from("/nonexistent/missing.jsonl")),
            })
            .unwrap();
        let events = driver.events();

        let mut saw_notice = false;
        let mut saw_ready = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(saw_notice && saw_ready) {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err)) => {
                    panic!("missing Pi session startup must fall back instead of failing: {err}");
                }
                AgentEvent::Notification {
                    level: NotifyLevel::Info,
                    message,
                } if message.contains("not found") => {
                    saw_notice = true;
                }
                AgentEvent::Ready { state, .. }
                    if state.session_id.as_deref() == Some("pi-fresh-1") =>
                {
                    saw_ready = true;
                }
                _ => {}
            }
        }
        assert!(saw_notice, "expected missing-session info notification");
        assert!(saw_ready, "expected fallback Pi Ready event");

        // 2. Cancelled NewSession triggers RefreshState -> SessionInfoChanged so UI leaves Starting.
        driver.send(AgentCommand::NewSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionInfoChanged {
                session_id: Some(id),
                ..
            } if id == "pi-fresh-1" => Some(()),
            _ => None,
        });

        // 3. Failed NewSession emits RunStateChanged(Failed) alongside Error.
        driver.send(AgentCommand::NewSession).unwrap();
        let mut saw_failed = false;
        let mut saw_error = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !(saw_failed && saw_error) {
            match events.recv_blocking().unwrap() {
                AgentEvent::RunStateChanged(AgentRunState::Failed(err))
                    if err == "new session rejected" =>
                {
                    saw_failed = true;
                }
                AgentEvent::Error(err) if err == "new session rejected" => {
                    saw_error = true;
                }
                _ => {}
            }
        }
        assert!(saw_failed);
        assert!(saw_error);

        let log_contents = fs::read_to_string(&log_path).unwrap();
        let spawns: Vec<Value> = log_contents
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        assert_eq!(
            spawns.len(),
            2,
            "expected initial + fallback spawn: {spawns:?}"
        );
    }

    #[test]
    fn acp_list_sessions_skips_empty_pages_and_stops_on_repeated_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_list_skip_empty.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

repo_root = os.environ["MOCK_ACP_ROOT"]

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "acp-cur"}})
    elif method == "session/list":
        cursor = params.get("cursor")
        if cursor is None:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": [], "nextCursor": "empty-1"}})
        elif cursor == "empty-1":
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": [], "nextCursor": "empty-2"}})
        elif cursor == "empty-2":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [
                        {
                            "sessionId": "codex-p3-1",
                            "cwd": repo_root,
                            "title": "Page 3 Hit",
                            "updatedAt": "2026-12-18T00:00:00Z",
                        }
                    ],
                    "nextCursor": "repeat-cur",
                },
            })
        elif cursor == "repeat-cur":
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": [], "nextCursor": "repeat-cur"}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert("MOCK_ACP_ROOT".into(), repo.to_string_lossy().into_owned());
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-list-empty".into(),
                    label: "ACP List Empty".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::ListSessions).unwrap();
        let (sessions, next_cursor, append) =
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::SessionsListed {
                    sessions,
                    next_cursor,
                    append,
                } => Some((sessions.clone(), next_cursor.clone(), *append)),
                _ => None,
            });
        assert!(!append);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "codex-p3-1");
        assert_eq!(next_cursor.as_deref(), Some("repeat-cur"));

        // Repeated cursor stops immediately without infinite recursion and clears next_cursor.
        driver
            .send(AgentCommand::ListSessionsMore {
                cursor: "repeat-cur".into(),
            })
            .unwrap();
        let (more_sessions, more_cursor, more_append) =
            recv_until(&events, Duration::from_secs(5), |ev| match ev {
                AgentEvent::SessionsListed {
                    sessions,
                    next_cursor,
                    append,
                } => Some((sessions.clone(), next_cursor.clone(), *append)),
                _ => None,
            });
        assert!(more_append);
        assert!(more_sessions.is_empty());
        assert_eq!(more_cursor, None);
    }

    #[test]
    fn agy_cli_delete_profile_eligibility_and_not_found_matching() {
        use crate::agent::acp::{
            is_agy_conversation_not_found, profile_eligible_for_agy_cli_delete,
        };

        let make_profile = |command: &str, args: &[&str]| AgentProfile {
            id: "test".into(),
            label: "Test".into(),
            protocol: AgentProtocol::Acp,
            command: command.into(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            env: BTreeMap::new(),
        };

        assert!(profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp"]
        )));
        assert!(profile_eligible_for_agy_cli_delete(&make_profile(
            "/usr/local/bin/agy",
            &["acp", "--dangerously-skip-permissions"]
        )));
        assert!(profile_eligible_for_agy_cli_delete(&make_profile(
            "AGY.EXE",
            &["acp"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "codex-acp",
            &[]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "--app-data-dir", "/tmp/custom"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "--app-data-dir=/tmp/custom"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "--app_data_dir", "/tmp/custom"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "-app-data-dir", "/tmp/custom"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "--gemini-dir", "/tmp/gem"]
        )));
        assert!(!profile_eligible_for_agy_cli_delete(&make_profile(
            "agy",
            &["acp", "--gemini_dir=/tmp/gem"]
        )));

        assert!(is_agy_conversation_not_found(
            r#"Error: conversation "abc-123" not found"#
        ));
        assert!(!is_agy_conversation_not_found("sh: agy: command not found"));
        assert!(!is_agy_conversation_not_found("Error: permission denied"));
    }

    fn write_mock_agy_binary(dir: &Path) -> PathBuf {
        write_python_script(
            dir,
            "agy",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ.get("MOCK_AGY_LOG")
repo_root = os.environ.get("MOCK_AGY_ROOT", os.getcwd())
native_delete = os.environ.get("MOCK_AGY_NATIVE_DELETE") == "1"

def log(obj):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

if len(sys.argv) >= 3 and sys.argv[1] == "conversations" and sys.argv[2] == "clean":
    args = sys.argv[3:]
    log({"kind": "cli_clean", "argv": sys.argv[1:]})
    sid = args[-1] if args else ""
    if sid == "already-gone":
        sys.stderr.write(f'Error: conversation "{sid}" not found\n')
        sys.exit(1)
    if sid == "perm-fail":
        sys.stderr.write("Error: permission denied\n")
        sys.exit(1)
    sys.stdout.write(f"Deleted 1 conversation(s): {sid}\n")
    sys.exit(0)

if "--version" in sys.argv:
    print("agy 1.5.32")
    sys.exit(0)

if "--help" in sys.argv:
    print("usage: agy")
    sys.exit(0)

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log({"kind": "rpc", "msg": msg})
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        sc = {"list": {}, "close": {}, "fork": {}}
        if native_delete:
            sc["delete"] = {}
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.32"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": sc,
                    "_meta": {"antigravity": {"tier": True}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "agy-active-1"}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/delete":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/list":
        # Intentionally return all IDs every time to simulate agy acp's in-memory session/list cache.
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessions": [
                    {"sessionId": "agy-active-1", "cwd": repo_root, "title": "Active"},
                    {"sessionId": "agy-inactive-2", "cwd": repo_root, "title": "Inactive"},
                    {"sessionId": "already-gone", "cwd": repo_root, "title": "Already Gone"},
                    {"sessionId": "perm-fail", "cwd": repo_root, "title": "Perm Fail"},
                ],
            },
        })
"#,
        )
    }

    #[test]
    fn acp_agy_cli_delete_fallback_closes_cleans_and_filters_cached_list() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("agy-delete-log.jsonl");
        let agy_bin = write_mock_agy_binary(dir.path());

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_AGY_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_AGY_ROOT".into(), repo.to_string_lossy().into_owned());

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "agy".into(),
                    label: "Antigravity".into(),
                    protocol: AgentProtocol::Acp,
                    command: agy_bin.to_string_lossy().into_owned(),
                    args: vec!["acp".into()],
                    env: env.clone(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        let caps = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_delete => {
                Some(caps.clone())
            }
            _ => None,
        });
        assert!(caps.supports_session_delete);
        assert!(caps.supports_session_close);
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. }
                if state.session_id.as_deref() == Some("agy-active-1") =>
            {
                Some(())
            }
            _ => None,
        });

        // 1. Delete active session: must close before CLI clean and omit from cached session/list.
        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-active-1"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-active-1" => Some(()),
            _ => None,
        });

        // 2. Delete inactive session: CLI clean runs without session/close.
        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-inactive-2"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-inactive-2" => Some(()),
            _ => None,
        });

        // 3. Delete missing conversation: treated as idempotent success.
        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("already-gone"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "already-gone" => Some(()),
            _ => None,
        });

        // 4. Delete failing with permission error: surfaces error and keeps session listed.
        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("perm-fail"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: Some(err),
            } if session_id == "perm-fail" && err.contains("permission denied") => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::ListSessions).unwrap();
        let listed = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let listed_ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(listed_ids, vec!["perm-fail"]);

        let entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let close_active_pos = entries
            .iter()
            .position(|v| {
                v["kind"] == "rpc"
                    && v["msg"]["method"] == "session/close"
                    && v["msg"]["params"]["sessionId"] == "agy-active-1"
            })
            .expect("expected session/close for active session");
        let clean_active_pos = entries
            .iter()
            .position(|v| {
                v["kind"] == "cli_clean"
                    && v["argv"] == json!(["conversations", "clean", "-y", "--", "agy-active-1"])
            })
            .expect("expected CLI clean for active session");
        assert!(
            close_active_pos < clean_active_pos,
            "session/close must precede CLI clean: {entries:?}"
        );
        assert!(
            !entries.iter().any(|v| {
                v["kind"] == "rpc"
                    && v["msg"]["method"] == "session/close"
                    && v["msg"]["params"]["sessionId"] == "agy-inactive-2"
            }),
            "inactive session must not trigger session/close"
        );
        drop(driver);

        // Custom data-dir override disables agy CLI delete fallback.
        let custom_dir_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "agy-custom".into(),
                    label: "Antigravity Custom".into(),
                    protocol: AgentProtocol::Acp,
                    command: agy_bin.to_string_lossy().into_owned(),
                    args: vec!["acp".into(), "--app-data-dir".into(), "/tmp/custom".into()],
                    env: env.clone(),
                },
                session_path: None,
            })
            .unwrap();
        let custom_events = custom_dir_driver.events();
        let custom_caps = recv_until(&custom_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) => Some(caps.clone()),
            _ => None,
        });
        assert!(!custom_caps.supports_session_delete);
        drop(custom_dir_driver);

        // Native sessionCapabilities.delete takes precedence over CLI clean.
        let native_log = dir.path().join("agy-native-log.jsonl");
        let mut native_env = env;
        native_env.insert(
            "MOCK_AGY_LOG".into(),
            native_log.to_string_lossy().into_owned(),
        );
        native_env.insert("MOCK_AGY_NATIVE_DELETE".into(), "1".into());
        let native_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "agy-native".into(),
                    label: "Antigravity Native".into(),
                    protocol: AgentProtocol::Acp,
                    command: agy_bin.to_string_lossy().into_owned(),
                    args: vec!["acp".into()],
                    env: native_env,
                },
                session_path: None,
            })
            .unwrap();
        let native_events = native_driver.events();
        recv_until(&native_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });
        native_driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-inactive-2"),
            })
            .unwrap();
        recv_until(&native_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-inactive-2" => Some(()),
            _ => None,
        });
        let native_entries: Vec<Value> = fs::read_to_string(&native_log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(native_entries.iter().any(|v| {
            v["kind"] == "rpc"
                && v["msg"]["method"] == "session/delete"
                && v["msg"]["params"]["sessionId"] == "agy-inactive-2"
        }));
        assert!(!native_entries.iter().any(|v| v["kind"] == "cli_clean"));
    }

    #[test]
    fn remote_acp_agy_cli_delete_through_stroll_remote_binary() {
        use std::os::unix::fs::PermissionsExt as _;

        let Some(stroll_remote) = find_stroll_remote_binary() else {
            let status = Command::new("cargo")
                .args([
                    "build",
                    "--locked",
                    "--no-default-features",
                    "--bin",
                    "stroll-remote",
                ])
                .args(if cfg!(debug_assertions) {
                    &[][..]
                } else {
                    &["--release"][..]
                })
                .status()
                .unwrap();
            assert!(status.success(), "building stroll-remote failed");
            return remote_acp_agy_cli_delete_through_stroll_remote_binary();
        };

        let dir = tempfile::tempdir().unwrap();
        let raw_repo = dir.path().join("remote-repo");
        fs::create_dir_all(raw_repo.join("src")).unwrap();
        init_git_repo(&raw_repo);
        let repo = raw_repo.canonicalize().unwrap();

        let log_path = dir.path().join("remote-agy.jsonl");
        let bin_dir = dir.path().join("remote-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let _agy_bin = write_mock_agy_binary(&bin_dir);

        let login_shell = dir.path().join("login-sh");
        fs::write(
            &login_shell,
            format!(
                "#!/bin/sh\nexport PATH=\"{}:$PATH\"\nprintf '\\0stroll-env\\0'\nexec env -0\n",
                bin_dir.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755)).unwrap();

        let wrapper = dir.path().join("stroll-remote-wrap");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport SHELL=\"{}\"\nexec \"{}\" \"$@\"\n",
                login_shell.display(),
                stroll_remote.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let target = crate::remote::SshTarget {
            host: "fixture".into(),
            port: None,
            path: repo.clone(),
        };
        let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)
            .unwrap();
        let _info: crate::repository::RepositoryInfo = ssh
            .call(crate::remote::Request::OpenWorkspace(repo.clone()))
            .unwrap();

        let endpoint = AgentEndpoint::Remote(Arc::new(ssh));
        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_AGY_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_AGY_ROOT".into(), repo.to_string_lossy().into_owned());
        let mut profile = AgentProfile::preset_antigravity();
        profile.env = env;

        let driver = endpoint
            .start_driver(AgentLaunch {
                repository: target.locator(&repo),
                cwd: target.locator(&repo),
                profile,
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        let caps = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_delete => {
                Some(caps.clone())
            }
            _ => None,
        });
        assert!(caps.supports_session_delete);
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-active-1"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-active-1" => Some(()),
            _ => None,
        });

        driver.send(AgentCommand::ListSessions).unwrap();
        let listed = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert!(
            !listed.iter().any(|s| s.id == "agy-active-1"),
            "deleted session must be filtered from remote session/list: {listed:?}"
        );

        let entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(entries.iter().any(|v| {
            v["kind"] == "cli_clean"
                && v["argv"] == json!(["conversations", "clean", "-y", "--", "agy-active-1"])
        }));
    }

    #[cfg(unix)]
    #[test]
    fn acp_agy_proxy_delete_and_in_place_fork_across_reconnect() {
        struct ProxyStopGuard {
            proxy_script: PathBuf,
            socket_path: PathBuf,
        }

        impl Drop for ProxyStopGuard {
            fn drop(&mut self) {
                _ = Command::new("python3")
                    .arg(&self.proxy_script)
                    .arg("stop")
                    .arg("--socket")
                    .arg(&self.socket_path)
                    .output();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("proxy-agy.jsonl");
        let proxy_log = dir.path().join("proxy-daemon.log");
        let socket_path = dir.path().join("p.sock");
        let proxy_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/agy-acp-proxy.py");
        let _guard = ProxyStopGuard {
            proxy_script: proxy_script.clone(),
            socket_path: socket_path.clone(),
        };

        let mock_agy = write_python_script(
            dir.path(),
            "mock_agy",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ.get("MOCK_PROXY_AGY_LOG")
repo_root = os.environ.get("MOCK_PROXY_AGY_ROOT", os.getcwd())
fork_truncated = False

def log(obj):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

if len(sys.argv) >= 3 and sys.argv[1] == "conversations" and sys.argv[2] == "clean":
    args = sys.argv[3:]
    log({"kind": "cli_clean", "argv": sys.argv[1:]})
    sid = args[-1] if args else ""
    if sid == "already-gone":
        sys.stderr.write(f'Error: conversation "{sid}" not found\n')
        sys.exit(1)
    sys.stdout.write(f"Deleted 1 conversation(s): {sid}\n")
    sys.exit(0)

if "--version" in sys.argv:
    print("agy 1.5.32")
    sys.exit(0)

if "--help" in sys.argv:
    print("usage: agy")
    sys.exit(0)

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log({"kind": "rpc", "msg": msg})
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.32"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "load": {}, "close": {}, "fork": {}},
                    "_meta": {"antigravity": {"tier": True}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "agy-proxy-new-1"}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/list":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessions": [
                    {"sessionId": "agy-proxy-s1", "cwd": repo_root, "title": "Multi Turn"},
                    {"sessionId": "agy-proxy-fork-1", "cwd": repo_root, "title": "Forked"},
                    {"sessionId": "agy-proxy-new-1", "cwd": repo_root, "title": "Fresh"},
                    {"sessionId": "already-gone", "cwd": repo_root, "title": "Gone"},
                ],
            },
        })
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid == "agy-proxy-s1" or (sid == "agy-proxy-fork-1" and not fork_truncated):
            for upd in [
                {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "first prompt"}},
                {"sessionUpdate": "agent_message_chunk", "messageId": "step-10", "content": {"type": "text", "text": "first answer"}},
                {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "second prompt"}},
                {"sessionUpdate": "agent_message_chunk", "messageId": "step-20", "content": {"type": "text", "text": "second answer"}},
            ]:
                emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": upd}})
        elif sid == "agy-proxy-fork-1":
            for upd in [
                {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "first prompt"}},
                {"sessionUpdate": "agent_message_chunk", "messageId": "step-10", "content": {"type": "text", "text": "first answer"}},
            ]:
                emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": upd}})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/fork":
        nested = (((params.get("_meta") or {}).get("jetbrains") or {}).get("air") or {}).get("fork") or {}
        if nested.get("messageId") == "step-10" and nested.get("inclusive") is True:
            fork_truncated = True
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "agy-proxy-fork-1"}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PROXY_AGY_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert(
            "MOCK_PROXY_AGY_ROOT".into(),
            repo.to_string_lossy().into_owned(),
        );

        let profile = AgentProfile {
            id: "agy".into(),
            label: "Antigravity".into(),
            protocol: AgentProtocol::Acp,
            command: proxy_script.to_string_lossy().into_owned(),
            args: vec![
                "attach".into(),
                "--auto-start".into(),
                "--socket".into(),
                socket_path.to_string_lossy().into_owned(),
                "--log-file".into(),
                proxy_log.to_string_lossy().into_owned(),
                "--agy-cmd".into(),
                mock_agy.to_string_lossy().into_owned(),
            ],
            env,
        };

        let driver1 = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: profile.clone(),
                session_path: None,
            })
            .unwrap();
        let events1 = driver1.events();

        let caps = recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_delete => {
                Some(caps.clone())
            }
            _ => None,
        });
        assert!(caps.supports_session_delete);
        assert!(caps.supports_session_fork);
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver1
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("agy-proxy-s1"),
            })
            .unwrap();
        let fork_msgs = recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ForkMessagesUpdated(msgs) if msgs.len() == 2 => Some(msgs.clone()),
            _ => None,
        });

        driver1
            .send(AgentCommand::Fork {
                entry_id: fork_msgs[1].entry_id.clone(),
            })
            .unwrap();
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Forked { restored_text } if restored_text == "second prompt" => Some(()),
            AgentEvent::Error(err) => panic!("unexpected fork error: {err}"),
            _ => None,
        });

        // Delete active forked session -> proxy must close it on upstream before running CLI clean.
        driver1
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-proxy-fork-1"),
            })
            .unwrap();
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-proxy-fork-1" => Some(()),
            _ => None,
        });

        // Delete already-closed session and nonexistent ("not found") session.
        driver1
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("agy-proxy-s1"),
            })
            .unwrap();
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "agy-proxy-s1" => Some(()),
            _ => None,
        });

        driver1
            .send(AgentCommand::DeleteSession {
                path: PathBuf::from("already-gone"),
            })
            .unwrap();
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionDeleted {
                session_id,
                error: None,
            } if session_id == "already-gone" => Some(()),
            _ => None,
        });

        driver1.send(AgentCommand::ListSessions).unwrap();
        let listed1 = recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let ids1: Vec<&str> = listed1.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids1, vec!["agy-proxy-new-1"]);

        // Reconnect a brand-new driver to the same keepalive proxy daemon and confirm deleted IDs stay filtered.
        drop(driver1);
        let driver2 = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile,
                session_path: None,
            })
            .unwrap();
        let events2 = driver2.events();
        recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_session_delete => Some(()),
            _ => None,
        });
        recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver2.send(AgentCommand::ListSessions).unwrap();
        let listed2 = recv_until(&events2, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let ids2: Vec<&str> = listed2.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids2, vec!["agy-proxy-new-1"]);
        drop(driver2);

        let entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(entries.iter().any(|v| {
            v["kind"] == "rpc"
                && v["msg"]["method"] == "session/fork"
                && v["msg"]["params"]["_meta"]["jetbrains"]["air"]["fork"]["messageId"] == "step-10"
                && v["msg"]["params"]["_meta"]["jetbrains"]["air"]["fork"]["inclusive"] == true
                && v["msg"]["params"]["_meta"]["jetbrains.air.fork"]["messageId"] == "step-10"
        }));

        let close_fork_idx = entries
            .iter()
            .position(|v| {
                v["kind"] == "rpc"
                    && v["msg"]["method"] == "session/close"
                    && v["msg"]["params"]["sessionId"] == "agy-proxy-fork-1"
            })
            .expect("expected session/close for active agy-proxy-fork-1");
        let clean_fork_idx = entries
            .iter()
            .position(|v| {
                v["kind"] == "cli_clean"
                    && v["argv"]
                        == json!(["conversations", "clean", "-y", "--", "agy-proxy-fork-1"])
            })
            .expect("expected cli_clean for agy-proxy-fork-1");
        assert!(
            close_fork_idx < clean_fork_idx,
            "session/close must precede cli_clean for active session"
        );
    }

    #[test]
    fn incremental_local_pi_and_codex_indexers_skip_unchanged_and_update_modified() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("agent_sessions.sqlite3");
        let index = crate::agent::session_index::AgentSessionIndex::new(db_path);

        // 1. Pi local sessions across current project and another project.
        let pi_sessions_root = dir.path().join("pi-sessions");
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let dir_a = pi_sessions_root.join(discovery::encode_pi_cwd(&repo_a));
        let dir_b = pi_sessions_root.join(discovery::encode_pi_cwd(&repo_b));
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let sess_a_path = dir_a.join("sess-a.jsonl");
        let write_pi_session = |path: &Path,
                                id: &str,
                                cwd: &Path,
                                user_text: &str,
                                assistant_text: &str| {
            let lines = [
                json!({ "type": "session", "id": id, "cwd": cwd }),
                json!({ "type": "message", "message": { "role": "user", "content": user_text, "timestamp": 1000 } }),
                json!({
                    "type": "message",
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": assistant_text }],
                        "timestamp": 2000
                    }
                }),
            ];
            let body = lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(path, body).unwrap();
        };

        write_pi_session(
            &sess_a_path,
            "pi-a",
            &repo_a,
            "Investigate slow query",
            "Added SQLite trigram index in repo-a.",
        );
        let sess_b_path = dir_b.join("sess-b.jsonl");
        write_pi_session(
            &sess_b_path,
            "pi-b",
            &repo_b,
            "Debug remote ssh tunnel",
            "Fixed keepalive timeout in repo-b.",
        );

        let mut pi_env = HashMap::new();
        pi_env.insert(
            OsString::from("PI_CODING_AGENT_SESSION_DIR"),
            pi_sessions_root.clone().into_os_string(),
        );
        let worktrees = vec![(repo_a.clone(), Some("main".into()), true)];

        // Initial scan with scan_all_projects=false indexes only repo_a.
        let indexed_first =
            discovery::index_local_pi_sessions(&index, "pi", &worktrees, false, Some(&pi_env))
                .unwrap();
        assert_eq!(indexed_first, 1);

        // Re-scan with scan_all_projects=false skips unchanged sess-a.
        let indexed_repeat =
            discovery::index_local_pi_sessions(&index, "pi", &worktrees, false, Some(&pi_env))
                .unwrap();
        assert_eq!(indexed_repeat, 0);

        // Scan with scan_all_projects=true indexes repo_b too.
        let indexed_all =
            discovery::index_local_pi_sessions(&index, "pi", &worktrees, true, Some(&pi_env))
                .unwrap();
        assert_eq!(indexed_all, 1);

        let pi_hits = index
            .query_sessions("local", "pi", "keepalive", 20)
            .unwrap();
        assert_eq!(pi_hits.len(), 1);
        assert_eq!(pi_hits[0].summary.id, "pi-b");
        assert_eq!(pi_hits[0].tail_messages.len(), 2);

        // Modifying sess-a triggers incremental re-index.
        std::thread::sleep(Duration::from_millis(20));
        write_pi_session(
            &sess_a_path,
            "pi-a",
            &repo_a,
            "Investigate slow query",
            "Added SQLite trigram index and verified_reindexed_marker.",
        );
        let indexed_modified =
            discovery::index_local_pi_sessions(&index, "pi", &worktrees, true, Some(&pi_env))
                .unwrap();
        assert_eq!(indexed_modified, 1);
        let updated_hits = index
            .query_sessions("local", "pi", "verified_reindexed_marker", 20)
            .unwrap();
        assert_eq!(updated_hits.len(), 1);
        assert_eq!(updated_hits[0].summary.id, "pi-a");

        // 2. Codex local rollout indexing.
        let codex_home = dir.path().join("codex-home");
        let codex_sess_dir = codex_home.join("sessions").join("2026/12/18");
        fs::create_dir_all(&codex_sess_dir).unwrap();
        let codex_rollout = codex_sess_dir.join("rollout-2026-12-18-codex-111.jsonl");
        let codex_lines = [
            json!({
                "timestamp": "2026-12-18T10:00:00Z",
                "type": "session_meta",
                "payload": { "id": "codex-111", "cwd": repo_a, "title": "Codex Session One" }
            }),
            json!({
                "timestamp": "2026-12-18T10:00:01Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": "Check codex_needle_token in tests" }
            }),
            json!({
                "timestamp": "2026-12-18T10:00:02Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "assistant", "content": "Found codex_needle_token in test suite." }
            }),
        ];
        fs::write(
            &codex_rollout,
            codex_lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let mut codex_env = HashMap::new();
        codex_env.insert(OsString::from("CODEX_HOME"), codex_home.into_os_string());
        let codex_first =
            discovery::index_local_codex_sessions(&index, "codex", Some(&codex_env)).unwrap();
        assert_eq!(codex_first, 1);
        let codex_repeat =
            discovery::index_local_codex_sessions(&index, "codex", Some(&codex_env)).unwrap();
        assert_eq!(codex_repeat, 0);

        let codex_hits = index
            .query_sessions("local", "codex", "codex_needle_token", 20)
            .unwrap();
        assert_eq!(codex_hits.len(), 1);
        assert_eq!(codex_hits[0].summary.id, "codex-111");
        assert_eq!(codex_hits[0].summary.path, PathBuf::from("codex-111"));
        assert_eq!(codex_hits[0].tail_messages.len(), 2);
    }

    fn write_executable_script(path: &std::path::Path, body: &str) {
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn acp_elicitation_capabilities_form_wire_order_and_responses() {
        use crate::agent::protocol::{FormFieldKind, FormOption};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-elicit.jsonl");
        let script_path = dir.path().join("mock-acp-elicit.py");

        let script = r#"#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit_raw(raw_line):
    sys.stdout.write(raw_line + "\n")
    sys.stdout.flush()

def emit(obj):
    emit_raw(json.dumps(obj))

pending_prompt_id = None
active_sid = "acp-elicit-1"

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": active_sid}})
    elif method == "session/prompt":
        blocks = params.get("prompt", [])
        text = " ".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        if text == "form-all-types":
            pending_prompt_id = req_id
            # Emit raw JSON with explicit non-alphabetical property wire order.
            emit_raw(
                '{"jsonrpc":"2.0","id":"elicit-1","method":"elicitation/create","params":{'
                '"sessionId":"acp-elicit-1",'
                '"mode":"form",'
                '"message":"Configure deployment",'
                '"requestedSchema":{'
                '"type":"object",'
                '"title":"Deploy Settings",'
                '"description":"Provide settings before deploying.",'
                '"required":["z_single","m_secret"],'
                '"properties":{'
                '"z_single":{"type":"string","title":"Target Env","oneOf":[{"const":"opt1","title":"Option One","description":"First choice"},{"const":"opt2","title":"Option Two"}]},'
                '"a_multi":{"type":"array","title":"Modules","items":{"anyOf":[{"const":"m1","title":"M1"},{"const":"m2","title":"M2"}]},"minItems":1,"maxItems":2,"default":["m1"]},'
                '"m_secret":{"type":"string","title":"API Key","minLength":3,"maxLength":20,"_meta":{"codex":{"isSecret":true}}},'
                '"b_num":{"type":"number","title":"Weight","minimum":0.5,"maximum":9.5,"default":2.5},'
                '"c_int":{"type":"integer","title":"Retries","minimum":1,"maximum":10,"default":3},'
                '"d_bool":{"type":"boolean","title":"Dry Run","default":true},'
                '"e_enum":{"enum":["low","high"],"enumNames":["Low Priority","High Priority"]}'
                '}}}}'
            )
        elif text == "form-decline":
            pending_prompt_id = req_id
            emit({
                "jsonrpc": "2.0",
                "id": "elicit-2",
                "method": "elicitation/create",
                "params": {
                    "sessionId": active_sid,
                    "message": "Proceed?",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "ok": {"type": "boolean", "title": "Confirm"}
                        }
                    }
                }
            })
        elif text == "form-cancel":
            pending_prompt_id = req_id
            emit({
                "jsonrpc": "2.0",
                "id": "elicit-3",
                "method": "elicitation/create",
                "params": {
                    "sessionId": active_sid,
                    "mode": "form",
                    "message": "Cancel me",
                    "requestedSchema": {"type": "object", "properties": {}}
                }
            })
        elif text == "form-url":
            pending_prompt_id = req_id
            emit({
                "jsonrpc": "2.0",
                "id": "elicit-url",
                "method": "elicitation/create",
                "params": {
                    "sessionId": active_sid,
                    "mode": "url",
                    "message": "Open browser",
                    "url": "https://example.com/auth"
                }
            })
    elif method is None and req_id in ("elicit-1", "elicit-2", "elicit-3", "elicit-url"):
        if pending_prompt_id is not None:
            emit({"jsonrpc": "2.0", "id": pending_prompt_id, "result": {"stopReason": "end_turn"}})
            pending_prompt_id = None
"#;
        write_executable_script(&script_path, script);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo,
            profile: AgentProfile {
                id: "acp-elicit".into(),
                label: "ACP Elicit".into(),
                protocol: AgentProtocol::Acp,
                command: script_path.to_string_lossy().into_owned(),
                args: Vec::new(),
                env,
            },
            session_path: None,
        };
        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        // 1. Check initialize capability negotiation.
        let logged_init: Value = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v.get("method").and_then(Value::as_str) == Some("initialize"))
            .expect("initialize logged");
        let elicit_cap = &logged_init["params"]["clientCapabilities"]["elicitation"];
        assert_eq!(elicit_cap["form"], json!({}));
        assert!(elicit_cap.get("url").is_none());

        // 2. form-all-types: verify wire order, schema parsing, and FormAccept response.
        driver
            .send(AgentCommand::Prompt {
                text: "form-all-types".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let form_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Form {
                id,
                title,
                message,
                description,
                fields,
                ..
            }) => {
                assert_eq!(title.as_deref(), Some("Deploy Settings"));
                assert_eq!(message, "Configure deployment");
                assert_eq!(
                    description.as_deref(),
                    Some("Provide settings before deploying.")
                );
                let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
                assert_eq!(
                    names,
                    vec![
                        "z_single", "a_multi", "m_secret", "b_num", "c_int", "d_bool", "e_enum"
                    ]
                );
                assert!(fields[0].required);
                assert_eq!(
                    fields[0].kind,
                    FormFieldKind::SingleSelect {
                        options: vec![
                            FormOption {
                                value: "opt1".into(),
                                label: "Option One".into(),
                                description: Some("First choice".into()),
                            },
                            FormOption {
                                value: "opt2".into(),
                                label: "Option Two".into(),
                                description: None,
                            },
                        ],
                        default: None,
                    }
                );
                assert_eq!(
                    fields[1].kind,
                    FormFieldKind::MultiSelect {
                        options: vec![
                            FormOption {
                                value: "m1".into(),
                                label: "M1".into(),
                                description: None,
                            },
                            FormOption {
                                value: "m2".into(),
                                label: "M2".into(),
                                description: None,
                            },
                        ],
                        default: vec!["m1".into()],
                        min_items: Some(1),
                        max_items: Some(2),
                    }
                );
                assert!(fields[2].required);
                assert_eq!(
                    fields[2].kind,
                    FormFieldKind::Text {
                        default: None,
                        min_length: Some(3),
                        max_length: Some(20),
                        format: None,
                        secret: true,
                    }
                );
                assert_eq!(
                    fields[3].kind,
                    FormFieldKind::Number {
                        integer: false,
                        default: Some(2.5),
                        minimum: Some(0.5),
                        maximum: Some(9.5),
                    }
                );
                assert_eq!(
                    fields[4].kind,
                    FormFieldKind::Number {
                        integer: true,
                        default: Some(3.0),
                        minimum: Some(1.0),
                        maximum: Some(10.0),
                    }
                );
                assert_eq!(
                    fields[5].kind,
                    FormFieldKind::Boolean {
                        default: Some(true)
                    }
                );
                assert_eq!(
                    fields[6].kind,
                    FormFieldKind::SingleSelect {
                        options: vec![
                            FormOption {
                                value: "low".into(),
                                label: "Low Priority".into(),
                                description: None,
                            },
                            FormOption {
                                value: "high".into(),
                                label: "High Priority".into(),
                                description: None,
                            },
                        ],
                        default: None,
                    }
                );
                Some(id.clone())
            }
            _ => None,
        });

        let mut content = serde_json::Map::new();
        content.insert("z_single".into(), json!("opt2"));
        content.insert("m_secret".into(), json!("top-secret"));
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::FormAccept {
                    id: form_id,
                    content: content.clone(),
                },
            ))
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // 3. form-decline (omitted mode with requestedSchema).
        driver
            .send(AgentCommand::Prompt {
                text: "form-decline".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let decline_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Form { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::FormDecline { id: decline_id },
            ))
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // 4. form-cancel.
        driver
            .send(AgentCommand::Prompt {
                text: "form-cancel".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let cancel_id = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Form { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Cancel { id: cancel_id },
            ))
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // 5. form-url: unsupported mode returns JSON-RPC -32602 without deadlocking.
        driver
            .send(AgentCommand::Prompt {
                text: "form-url".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let r1 = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("elicit-1")))
            .expect("elicit-1 response");
        assert_eq!(r1["result"]["action"], json!("accept"));
        assert_eq!(r1["result"]["content"], Value::Object(content));

        let r2 = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("elicit-2")))
            .expect("elicit-2 response");
        assert_eq!(r2["result"], json!({ "action": "decline" }));

        let r3 = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("elicit-3")))
            .expect("elicit-3 response");
        assert_eq!(r3["result"], json!({ "action": "cancel" }));

        let r_url = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("elicit-url")))
            .expect("elicit-url error");
        assert_eq!(r_url["error"]["code"], json!(-32602));

        driver.send(AgentCommand::Shutdown).unwrap();
    }

    #[test]
    fn acp_elicitation_subagent_metadata_and_cancel_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-elicit-subagent.jsonl");
        let script_path = dir.path().join("mock-acp-elicit-sub.py");

        let script = r#"#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_ACP_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

prompt_req_id = None

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []},
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "root-1"}})
    elif method == "session/prompt":
        prompt_req_id = req_id
        blocks = params.get("prompt", [])
        text = " ".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        if text == "sub-elicit":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "root-1",
                    "update": {
                        "sessionUpdate": "subagent_update",
                        "sessionId": "sub-1",
                        "title": "Planner",
                        "capabilities": {"cancel": True},
                        "state": {"state": "requires_action"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "id": "sub-elicit-1",
                "method": "elicitation/create",
                "params": {
                    "sessionId": "sub-1",
                    "mode": "form",
                    "message": "Subagent question",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"choice": {"type": "string", "title": "Choice"}}
                    }
                }
            })
        elif text == "root-elicit":
            emit({
                "jsonrpc": "2.0",
                "id": "root-elicit-1",
                "method": "elicitation/create",
                "params": {
                    "sessionId": "root-1",
                    "mode": "form",
                    "message": "Root question",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"note": {"type": "string", "title": "Note"}}
                    }
                }
            })
    elif method == "session/cancel":
        sid = params.get("sessionId")
        if sid == "sub-1":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "root-1",
                    "update": {
                        "sessionUpdate": "subagent_update",
                        "sessionId": "sub-1",
                        "state": {"state": "idle", "stopReason": "cancelled"},
                    },
                },
            })
            if prompt_req_id is not None:
                emit({"jsonrpc": "2.0", "id": prompt_req_id, "result": {"stopReason": "end_turn"}})
                prompt_req_id = None
        elif sid == "root-1" and prompt_req_id is not None:
            emit({"jsonrpc": "2.0", "id": prompt_req_id, "result": {"stopReason": "cancelled"}})
            prompt_req_id = None
"#;
        write_executable_script(&script_path, script);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo,
            profile: AgentProfile {
                id: "acp-sub".into(),
                label: "ACP Sub".into(),
                protocol: AgentProtocol::Acp,
                command: script_path.to_string_lossy().into_owned(),
                args: Vec::new(),
                env,
            },
            session_path: None,
        };
        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "sub-elicit".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Form {
                message,
                source_session_id,
                source_session_title,
                ..
            }) => {
                assert_eq!(message, "Subagent question");
                assert_eq!(source_session_id.as_deref(), Some("sub-1"));
                assert_eq!(source_session_title.as_deref(), Some("Planner"));
                Some(())
            }
            _ => None,
        });
        driver
            .send(AgentCommand::CancelSubagent {
                session_id: "sub-1".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: false } => Some(()),
            _ => None,
        });

        // Root elicitation cancelled on Abort.
        driver
            .send(AgentCommand::Prompt {
                text: "root-elicit".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Form {
                message,
                source_session_id,
                ..
            }) if message == "Root question" && source_session_id.is_none() => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::Abort).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { aborted: true } => Some(()),
            _ => None,
        });

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let sub_resp = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("sub-elicit-1")))
            .expect("sub-elicit-1 cancelled");
        assert_eq!(sub_resp["result"], json!({ "action": "cancel" }));
        let root_resp = logged
            .iter()
            .find(|v| v.get("id") == Some(&json!("root-elicit-1")))
            .expect("root-elicit-1 cancelled on Abort");
        assert_eq!(root_resp["result"], json!({ "action": "cancel" }));

        driver.send(AgentCommand::Shutdown).unwrap();
    }

    #[test]
    fn pi_abort_and_switch_session_cancel_dangling_ui_requests() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("pi-ui-cancel.jsonl");
        let script_path = dir.path().join("mock-pi-ui-cancel.py");

        let script = r#"#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_PI_LOG"]
repo_root = os.environ["MOCK_PI_ROOT"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

ui_seq = 0

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    cmd = msg.get("type")
    req_id = msg.get("id")

    if cmd == "get_state":
        emit({
            "type": "response",
            "id": req_id,
            "command": "get_state",
            "success": True,
            "data": {
                "sessionId": "pi-ui-1",
                "sessionFile": os.path.join(repo_root, "sess.jsonl"),
                "isStreaming": False,
                "isCompacting": False,
                "autoCompactionEnabled": False,
                "messageCount": 0,
                "pendingMessageCount": 0,
            },
        })
    elif cmd in ("get_available_models", "get_messages", "get_commands", "get_fork_messages", "get_available_thinking_levels", "get_session_stats"):
        data = {"models": []} if cmd == "get_available_models" else {"commands": []} if cmd == "get_commands" else {"levels": []} if cmd == "get_available_thinking_levels" else {} if cmd == "get_session_stats" else {"messages": []}
        emit({"type": "response", "id": req_id, "command": cmd, "success": True, "data": data})
    elif cmd == "prompt":
        ui_seq += 1
        emit({"type": "response", "id": req_id, "command": "prompt", "success": True})
        emit({
            "type": "extension_ui_request",
            "id": f"ui-dangling-{ui_seq}",
            "method": "select",
            "title": "Pick one",
            "options": ["A", "B"],
        })
    elif cmd == "clear_queue":
        emit({"type": "response", "id": req_id, "command": "clear_queue", "success": True})
    elif cmd == "abort":
        emit({"type": "response", "id": req_id, "command": "abort", "success": True})
        emit({"type": "agent_settled", "aborted": True})
    elif cmd == "switch_session":
        emit({"type": "response", "id": req_id, "command": "switch_session", "success": True, "data": {"cancelled": False}})
"#;
        write_executable_script(&script_path, script);

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_PI_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        env.insert("MOCK_PI_ROOT".into(), repo.to_string_lossy().into_owned());
        let launch = AgentLaunch {
            repository: repo.clone(),
            cwd: repo.clone(),
            profile: AgentProfile {
                id: "pi".into(),
                label: "Pi".into(),
                protocol: AgentProtocol::PiRpc,
                command: script_path.to_string_lossy().into_owned(),
                args: Vec::new(),
                env,
            },
            session_path: None,
        };
        let driver = AgentEndpoint::Local.start_driver(launch).unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        // 1. Abort cancels dangling extension_ui_request.
        driver
            .send(AgentCommand::Prompt {
                text: "ask".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let ui_id_1 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Select { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });
        assert_eq!(ui_id_1, "ui-dangling-1");
        driver.send(AgentCommand::Abort).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });

        // 2. SwitchSession cancels dangling extension_ui_request.
        driver
            .send(AgentCommand::Prompt {
                text: "ask".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        let ui_id_2 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Select { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });
        assert_eq!(ui_id_2, "ui-dangling-2");
        driver
            .send(AgentCommand::SwitchSession {
                path: repo.join("other.jsonl"),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionInfoChanged { .. } => Some(()),
            _ => None,
        });

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        for expected_id in ["ui-dangling-1", "ui-dangling-2"] {
            assert!(
                logged.iter().any(|v| {
                    v.get("type") == Some(&json!("extension_ui_response"))
                        && v.get("id") == Some(&json!(expected_id))
                        && v.get("cancelled") == Some(&json!(true))
                }),
                "expected extension_ui_response cancelled=true for {expected_id}, logged={logged:?}"
            );
        }

        driver.send(AgentCommand::Shutdown).unwrap();
    }

    #[test]
    fn acp_dynamic_config_options_orchestrator_sequencing_rollback_fork_and_replay() {
        use crate::agent::protocol::AgentDriver as _;
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("dynamic-acp.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_dynamic_acp.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_DYNAMIC_ACP_LOG"]

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

MODEL_OPTIONS = [
    {"value": "gemini-4-neon", "name": "Gemini Neon"},
    {"value": "gemini-4-carbon", "name": "Gemini Carbon"},
    {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
    {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
]

MODEL_THOUGHTS = {
    "gemini-4-neon": (["low", "medium", "high", "xhigh"], "high"),
    "gemini-4-carbon": (["low", "medium", "high"], "high"),
    "gemini-pro-orchestrator-neon": ([], None),
    "claude-opus-5-5": (["low", "medium", "high"], "medium"),
}

current_model = "gemini-4-neon"
current_thought = "high"
current_mode = "default"
next_fork_id = 1

def build_config_options(include_model=True):
    opts = []
    if include_model:
        opts.append({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current_model,
            "options": MODEL_OPTIONS,
        })
    levels, _ = MODEL_THOUGHTS[current_model]
    if levels:
        opts.append({
            "id": "thought_level",
            "name": "Thinking Level",
            "category": "thought_level",
            "type": "select",
            "currentValue": current_thought,
            "options": [{"value": v, "name": v.title()} for v in levels],
        })
    opts.append({
        "id": "mode",
        "name": "Mode",
        "category": "mode",
        "type": "select",
        "currentValue": current_mode,
        "options": [
            {"value": "default", "name": "Default"},
            {"value": "plan", "name": "Plan"},
        ],
    })
    return opts

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Mock Dynamic ACP", "version": "1.0"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "load": {}, "fork": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        current_model = "gemini-4-neon"
        current_thought = "high"
        current_mode = "default"
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "dyn-1",
                "configOptions": build_config_options(),
            },
        })
    elif method == "session/load":
        sid = params.get("sessionId")
        # Replay emits a stale Neon config_option_update, while session/load result is Orchestrator.
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": [
                        {
                            "id": "model",
                            "category": "model",
                            "currentValue": "gemini-4-neon",
                            "options": MODEL_OPTIONS,
                        },
                        {
                            "id": "thought_level",
                            "category": "thought_level",
                            "currentValue": "xhigh",
                            "options": [{"value": "xhigh", "name": "Extra"}],
                        },
                    ],
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "hello"},
                },
            },
        })
        current_model = "gemini-pro-orchestrator-neon"
        current_thought = None
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": sid,
                "configOptions": build_config_options(),
            },
        })
    elif method == "session/fork":
        fid = f"fork-{next_fork_id}"
        next_fork_id += 1
        current_model = "gemini-pro-orchestrator-neon"
        current_thought = None
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": fid,
                "configOptions": build_config_options(),
            },
        })
    elif method == "session/set_config_option":
        cid = params.get("configId")
        val = params.get("value")
        if cid == "model":
            current_model = val
            levels, default_level = MODEL_THOUGHTS[val]
            current_thought = default_level
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"configOptions": build_config_options()},
            })
        elif cid == "thought_level":
            levels, _ = MODEL_THOUGHTS[current_model]
            if val not in levels or val == "reject-me":
                emit({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32602,
                        "message": f'Thinking level "{val}" is not offered for model "{current_model}"',
                    },
                })
            else:
                current_thought = val
                # Intentionally omit "model" to test that config_updated is still recognized.
                emit({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"configOptions": build_config_options(include_model=False)},
                })
        elif cid == "mode":
            if val == "bad-mode":
                emit({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": "Invalid mode"},
                })
            else:
                current_mode = val
                emit({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"configOptions": build_config_options()},
                })
    elif method == "session/prompt":
        sid = params.get("sessionId")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-1",
                    "parentSessionId": sid,
                    "state": {"state": "running"},
                    "configOptions": [
                        {
                            "id": "model",
                            "category": "model",
                            "currentValue": "gemini-4-neon",
                            "options": MODEL_OPTIONS,
                        },
                        {
                            "id": "thought_level",
                            "category": "thought_level",
                            "currentValue": "high",
                            "options": [{"value": "high", "name": "High"}],
                        },
                    ],
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sub-1",
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": [
                        {
                            "id": "model",
                            "category": "model",
                            "currentValue": "gemini-pro-orchestrator-neon",
                            "options": MODEL_OPTIONS,
                        },
                    ],
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"stopReason": "end_turn"},
        })
"#,
        );
        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_DYNAMIC_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let driver = AcpDriver::start(
            AgentEndpoint::Local,
            AgentLaunch {
                profile: AgentProfile {
                    id: "dyn-acp".into(),
                    label: "Dynamic ACP".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                cwd: repo.clone(),
                repository: repo.clone(),
                session_path: None,
            },
        )
        .unwrap();
        let events = driver.events();

        // Ready on Neon with thought_level = high
        let ready = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state,
                thinking_levels,
                ..
            } => Some((state.clone(), thinking_levels.clone())),
            _ => None,
        });
        assert_eq!(ready.0.thinking_level.as_deref(), Some("high"));
        assert_eq!(ready.1, vec!["low", "medium", "high", "xhigh"]);

        // 1. Switch to Orchestrator and immediately queue SetThinkingLevel("low") behind it.
        //    It must be deferred and dropped with NO error and NO thought_level RPC sent.
        driver
            .send(AgentCommand::SetModel {
                provider: String::new(),
                model_id: "gemini-pro-orchestrator-neon".into(),
            })
            .unwrap();
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "low".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level: None } => Some(()),
            _ => None,
        });
        let levels = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelsUpdated(levels) => Some(levels.clone()),
            _ => None,
        });
        assert!(levels.is_empty());
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if !caps.supports_thinking_level => Some(()),
            _ => None,
        });

        // 2. Sending SetThinkingLevel while on Orchestrator must NOT hit upstream.
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "high".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level: None } => Some(()),
            _ => None,
        });

        // 3. Switch to Carbon and immediately queue SetThinkingLevel("xhigh") behind it -> dropped.
        driver
            .send(AgentCommand::SetModel {
                provider: String::new(),
                model_id: "gemini-4-carbon".into(),
            })
            .unwrap();
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "xhigh".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ModelChanged { model: Some(m) } if m.id == "gemini-4-carbon" => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level } if level.as_deref() == Some("high") => {
                Some(())
            }
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::CapabilitiesUpdated(caps) if caps.supports_thinking_level => Some(()),
            _ => None,
        });

        // 4. Setting thought_level = "low" on Carbon returns configOptions WITHOUT "model" -> still updates.
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "low".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level } if level.as_deref() == Some("low") => {
                Some(())
            }
            _ => None,
        });

        // 5. Rejected thought_level emits Error AND re-emits actual server state ("low").
        driver
            .send(AgentCommand::SetThinkingLevel {
                level: "reject-me".into(),
            })
            .unwrap();
        let err = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Error(msg) => Some(msg.clone()),
            _ => None,
        });
        assert!(err.contains("reject-me"), "unexpected error: {err}");
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level } if level.as_deref() == Some("low") => {
                Some(())
            }
            _ => None,
        });

        // 6. Subagent config_option_update omitting thought_level clears info.thinking_level to None.
        driver
            .send(AgentCommand::Prompt {
                text: "spawn".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentUpdated(info)
                if info.session_id == "sub-1"
                    && info
                        .model
                        .as_ref()
                        .is_some_and(|m| m.id == "gemini-pro-orchestrator-neon")
                    && info.thinking_level.is_none() =>
            {
                Some(())
            }
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });

        // 7. Fork clears stale thinking_level when forked session omits thought_level.
        driver.send(AgentCommand::ForkSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionForked { session_id, .. } if session_id == "fork-1" => Some(()),
            _ => None,
        });
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ThinkingLevelChanged { level: None } => Some(()),
            _ => None,
        });

        // 8. session/load buffers stale replay config_option_update and lets result configOptions win.
        driver
            .send(AgentCommand::SwitchSession {
                path: PathBuf::from("loaded-orch"),
            })
            .unwrap();
        let loaded = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready {
                state,
                thinking_levels,
                ..
            } if state.session_id.as_deref() == Some("loaded-orch") => {
                Some((state.clone(), thinking_levels.clone()))
            }
            _ => None,
        });
        assert_eq!(
            loaded.0.model.as_ref().map(|m| m.id.as_str()),
            Some("gemini-pro-orchestrator-neon")
        );
        assert!(loaded.0.thinking_level.is_none());
        assert!(loaded.1.is_empty());

        // Confirm no invalid thought_level RPCs were ever sent for Orchestrator or Carbon xhigh.
        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let bad_calls: Vec<&Value> = logged
            .iter()
            .filter(|v| {
                v.get("method") == Some(&json!("session/set_config_option"))
                    && v.pointer("/params/configId") == Some(&json!("thought_level"))
                    && v.pointer("/params/value") == Some(&json!("xhigh"))
            })
            .collect();
        assert!(bad_calls.is_empty(), "unexpected xhigh call: {bad_calls:?}");

        driver.send(AgentCommand::Shutdown).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn acp_agy_proxy_syncs_config_cache_and_skips_stale_config_replay() {
        struct ProxyStopGuard {
            proxy_script: PathBuf,
            socket_path: PathBuf,
        }

        impl Drop for ProxyStopGuard {
            fn drop(&mut self) {
                _ = Command::new("python3")
                    .arg(&self.proxy_script)
                    .arg("stop")
                    .arg("--socket")
                    .arg(&self.socket_path)
                    .output();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let proxy_log = dir.path().join("proxy-daemon.log");
        let socket_path = dir.path().join("cfg.sock");
        let proxy_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/agy-acp-proxy.py");
        let _guard = ProxyStopGuard {
            proxy_script: proxy_script.clone(),
            socket_path: socket_path.clone(),
        };

        let mock_agy = write_python_script(
            dir.path(),
            "mock_agy_cfg",
            r#"#!/usr/bin/env python3
import json
import sys
import threading

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

MODEL_OPTIONS = [
    {"value": "gemini-4-neon", "name": "Gemini Neon"},
    {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
]
AVAILABLE_MODELS = [
    {"modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)"},
    {"modelId": "gemini-4-neon-low", "name": "Gemini Neon (Low)"},
    {"modelId": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
]
AVAILABLE_MODES = [
    {"id": "default", "name": "Default"},
    {"id": "plan", "name": "Plan"},
]

cur_model = "gemini-4-neon"
cur_thought = "high"
cur_mode = "default"
turn_num = 0
turn2_gate = threading.Event()

def cfg_opts():
    opts = [{"id": "model", "category": "model", "currentValue": cur_model, "options": MODEL_OPTIONS}]
    if cur_model == "gemini-4-neon":
        opts.append({
            "id": "thought_level",
            "category": "thought_level",
            "currentValue": cur_thought,
            "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}],
        })
    opts.append({
        "id": "mode",
        "category": "mode",
        "currentValue": cur_mode,
        "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}],
    })
    return opts

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.1"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "load": {}, "close": {}},
                    "_meta": {"antigravity": {"tier": True}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "cfg-s1",
                "models": {"availableModels": AVAILABLE_MODELS, "currentModelId": "gemini-4-neon-high"},
                "modes": {"availableModes": AVAILABLE_MODES, "currentModeId": "default"},
                "configOptions": cfg_opts(),
            },
        })
    elif method == "session/set_config_option":
        cid = params.get("configId")
        val = params.get("value")
        if cid == "model":
            cur_model = val
            cur_thought = "high" if val == "gemini-4-neon" else None
        elif cid == "thought_level":
            cur_thought = val
        elif cid == "mode":
            cur_mode = val
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": cfg_opts()}})
    elif method == "session/prompt":
        turn_num += 1
        sid = params.get("sessionId")
        if turn_num == 1:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "config_option_update", "configOptions": cfg_opts()},
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "t1"}},
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        else:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "t2"}},
                },
            })
            def finish(rid=req_id):
                turn2_gate.wait(timeout=5.0)
                emit({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
            threading.Thread(target=finish, daemon=True).start()
    elif method == "session/cancel":
        turn2_gate.set()
"#,
        );

        let spawn_proxy = || -> std::process::Child {
            Command::new("python3")
                .arg(&proxy_script)
                .arg("attach")
                .arg("--auto-start")
                .arg("--socket")
                .arg(&socket_path)
                .arg("--log-file")
                .arg(&proxy_log)
                .arg("--cwd")
                .arg(&repo)
                .arg("--agy-cmd")
                .arg(&mock_agy)
                .arg("--")
                .arg("acp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };

        let send_json = |stdin: &mut std::process::ChildStdin, val: &Value| {
            use std::io::Write as _;
            writeln!(stdin, "{}", serde_json::to_string(val).unwrap()).unwrap();
            stdin.flush().unwrap();
        };

        let recv_until_id =
            |lines: &mut std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
             target_id: u64|
             -> (Value, Vec<Value>) {
                let mut notifs = Vec::new();
                for line in lines.by_ref() {
                    let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    if msg.get("id").and_then(Value::as_u64) == Some(target_id) {
                        return (msg, notifs);
                    }
                    notifs.push(msg);
                }
                panic!("EOF waiting for id {target_id}");
            };

        // Client 1: run Turn 1 on Neon (emits config_option_update), then switch to Orchestrator + plan, then start Turn 2 and disconnect.
        use std::io::BufRead as _;
        let mut c1 = spawn_proxy();
        let mut c1_in = c1.stdin.take().unwrap();
        let mut c1_lines = std::io::BufReader::new(c1.stdout.take().unwrap()).lines();

        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
        );
        let _ = recv_until_id(&mut c1_lines, 1);

        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": repo, "mcpServers": []}}),
        );
        let _ = recv_until_id(&mut c1_lines, 2);

        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "cfg-s1", "prompt": [{"type": "text", "text": "one"}]}}),
        );
        let _ = recv_until_id(&mut c1_lines, 3);

        // Idle switches via session/set_config_option -> should sync legacy models & modes too.
        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_config_option", "params": {"sessionId": "cfg-s1", "configId": "model", "value": "gemini-pro-orchestrator-neon"}}),
        );
        let _ = recv_until_id(&mut c1_lines, 4);

        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 5, "method": "session/set_config_option", "params": {"sessionId": "cfg-s1", "configId": "mode", "value": "plan"}}),
        );
        let _ = recv_until_id(&mut c1_lines, 5);

        send_json(
            &mut c1_in,
            &json!({"jsonrpc": "2.0", "id": 6, "method": "session/prompt", "params": {"sessionId": "cfg-s1", "prompt": [{"type": "text", "text": "two"}]}}),
        );
        // Wait for Turn 2 chunk before detaching.
        for line in c1_lines.by_ref() {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if msg.pointer("/params/update/content/text") == Some(&json!("t2")) {
                break;
            }
        }
        drop(c1_in);
        drop(c1_lines);
        let _ = c1.wait();

        // Client 2: reconnect during Turn 2, verify no stale config_option_update is replayed, then cancel Turn 2 to receive last_session_result.
        let mut c2 = spawn_proxy();
        let mut c2_in = c2.stdin.take().unwrap();
        let mut c2_lines = std::io::BufReader::new(c2.stdout.take().unwrap()).lines();

        send_json(
            &mut c2_in,
            &json!({"jsonrpc": "2.0", "id": 10, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
        );
        let _ = recv_until_id(&mut c2_lines, 10);

        send_json(
            &mut c2_in,
            &json!({"jsonrpc": "2.0", "id": 11, "method": "session/load", "params": {"sessionId": "cfg-s1", "cwd": repo, "mcpServers": []}}),
        );
        send_json(
            &mut c2_in,
            &json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "cfg-s1"}}),
        );
        let (load_resp, notifs) = recv_until_id(&mut c2_lines, 11);

        assert!(
            !notifs.iter().any(|n| {
                matches!(
                    n.pointer("/params/update/sessionUpdate")
                        .and_then(Value::as_str),
                    Some("config_option_update" | "config_options_update" | "current_mode_update")
                )
            }),
            "stale config/mode notification replayed: {notifs:?}"
        );
        assert_eq!(
            load_resp.pointer("/result/models/currentModelId"),
            Some(&json!("gemini-pro-orchestrator-neon"))
        );
        assert_eq!(
            load_resp.pointer("/result/modes/currentModeId"),
            Some(&json!("plan"))
        );
        let opts = load_resp
            .pointer("/result/configOptions")
            .and_then(Value::as_array)
            .unwrap();
        assert!(
            !opts
                .iter()
                .any(|o| o.get("id") == Some(&json!("thought_level"))),
            "expected no thought_level in last_session_result: {opts:?}"
        );

        drop(c2_in);
        drop(c2_lines);
        let _ = c2.wait();
    }

    #[test]
    fn acp_usage_parsing_merging_and_model_change_reconciliation() {
        use crate::agent::acp::parse_acp_usage;
        use crate::agent::protocol::{
            AgentModelInfo, AgentUsage, merge_agent_usage, reconcile_usage_on_model_change,
        };

        // Parses thoughtTokens even when it is the only non-zero field.
        let thought_only = parse_acp_usage(&json!({ "thoughtTokens": 321 })).unwrap();
        assert_eq!(thought_only.thought_tokens, 321);
        assert!(thought_only.has_token_breakdown());

        let thought_alias = parse_acp_usage(&json!({ "thought": 123 })).unwrap();
        assert_eq!(thought_alias.thought_tokens, 123);

        // Context-only usage_update preserves prior breakdown and recomputes percent.
        let breakdown = parse_acp_usage(&json!({
            "inputTokens": 1200,
            "outputTokens": 300,
            "thoughtTokens": 100,
            "cachedReadTokens": 400,
            "cachedWriteTokens": 50,
            "totalTokens": 2050
        }))
        .unwrap();
        let ctx_1m = parse_acp_usage(&json!({
            "used": 200_000,
            "size": 1_000_000,
            "cost": { "amount": 0.12, "currency": "USD" }
        }))
        .unwrap();
        let merged = merge_agent_usage(Some(&breakdown), ctx_1m);
        assert_eq!(merged.input, 1200);
        assert_eq!(merged.output, 300);
        assert_eq!(merged.thought_tokens, 100);
        assert_eq!(merged.cache_read, 400);
        assert_eq!(merged.cache_write, 50);
        assert_eq!(merged.total_tokens, 2050);
        assert_eq!(merged.cost_total, 0.12);
        assert_eq!(merged.context_tokens, Some(200_000));
        assert_eq!(merged.context_window, Some(1_000_000));
        assert_eq!(merged.context_percent, Some(20.0));

        // Breakdown-only PromptResponse.usage preserves context window, tokens, percent, and cost.
        let next_breakdown = parse_acp_usage(&json!({
            "inputTokens": 2400,
            "outputTokens": 600,
            "totalTokens": 3000
        }))
        .unwrap();
        let merged2 = merge_agent_usage(Some(&merged), next_breakdown);
        assert_eq!(merged2.input, 2400);
        assert_eq!(merged2.output, 600);
        assert_eq!(merged2.thought_tokens, 0);
        assert_eq!(merged2.total_tokens, 3000);
        assert_eq!(merged2.cost_total, 0.12);
        assert_eq!(merged2.context_tokens, Some(200_000));
        assert_eq!(merged2.context_window, Some(1_000_000));
        assert_eq!(merged2.context_percent, Some(20.0));

        // Updating only context_tokens or context_window without explicit percent recalculates.
        let updated_used = AgentUsage {
            context_tokens: Some(500_000),
            ..Default::default()
        };
        let merged3 = merge_agent_usage(Some(&merged2), updated_used);
        assert_eq!(merged3.context_tokens, Some(500_000));
        assert_eq!(merged3.context_window, Some(1_000_000));
        assert_eq!(merged3.context_percent, Some(50.0));

        let updated_window = AgentUsage {
            context_window: Some(2_000_000),
            ..Default::default()
        };
        let merged4 = merge_agent_usage(Some(&merged3), updated_window);
        assert_eq!(merged4.context_tokens, Some(500_000));
        assert_eq!(merged4.context_window, Some(2_000_000));
        assert_eq!(merged4.context_percent, Some(25.0));

        // If merged has context_tokens with no window, explicit context_percent is cleared.
        let no_window_prev = AgentUsage {
            context_tokens: Some(100),
            context_window: None,
            context_percent: Some(50.0),
            ..Default::default()
        };
        let no_window_next = AgentUsage {
            context_tokens: Some(200),
            ..Default::default()
        };
        let merged5 = merge_agent_usage(Some(&no_window_prev), no_window_next);
        assert_eq!(merged5.context_percent, None);

        // Model change reconciliation: None -> Some and same model preserve usage.
        let model_a = AgentModelInfo {
            provider: "google".into(),
            id: "gemini-4-neon".into(),
            name: Some("Gemini 4 Neon".into()),
            reasoning: None,
            context_window: None,
        };
        let model_b_no_win = AgentModelInfo {
            provider: "anthropic".into(),
            id: "claude-opus-5-5".into(),
            name: Some("Claude Opus 5.5".into()),
            reasoning: None,
            context_window: None,
        };
        let model_c_200k = AgentModelInfo {
            provider: "anthropic".into(),
            id: "claude-sonnet-5-5".into(),
            name: Some("Claude Sonnet 5.5".into()),
            reasoning: None,
            context_window: Some(200_000),
        };

        let mut usage = Some(merged.clone());
        reconcile_usage_on_model_change(&mut usage, None, Some(&model_a));
        assert_eq!(usage.as_ref().unwrap().context_window, Some(1_000_000));
        assert_eq!(usage.as_ref().unwrap().context_percent, Some(20.0));

        reconcile_usage_on_model_change(&mut usage, Some(&model_a), Some(&model_a));
        assert_eq!(usage.as_ref().unwrap().context_window, Some(1_000_000));
        assert_eq!(usage.as_ref().unwrap().context_percent, Some(20.0));

        // Switching to a model with unknown context_window clears stale window & percent.
        reconcile_usage_on_model_change(&mut usage, Some(&model_a), Some(&model_b_no_win));
        assert_eq!(usage.as_ref().unwrap().context_tokens, Some(200_000));
        assert_eq!(usage.as_ref().unwrap().context_window, None);
        assert_eq!(usage.as_ref().unwrap().context_percent, None);

        // Switching to a model with a known context_window recomputes percent.
        let mut usage2 = Some(AgentUsage {
            context_tokens: Some(50_000),
            context_window: Some(1_000_000),
            context_percent: Some(5.0),
            ..Default::default()
        });
        reconcile_usage_on_model_change(&mut usage2, Some(&model_a), Some(&model_c_200k));
        assert_eq!(usage2.as_ref().unwrap().context_tokens, Some(50_000));
        assert_eq!(usage2.as_ref().unwrap().context_window, Some(200_000));
        assert_eq!(usage2.as_ref().unwrap().context_percent, Some(25.0));
    }

    #[test]
    fn acp_driver_merges_usage_updates_and_invalidates_context_window_on_model_switch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_usage_merge.py",
            r#"#!/usr/bin/env python3
import json, sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def config_options(model_id):
    return [
        {
            "id": "model",
            "category": "model",
            "type": "select",
            "currentValue": model_id,
            "options": [
                {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
            ],
        }
    ]

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
            },
        })
    elif method == "session/new":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": "acp-usage-1",
                "configOptions": config_options("gemini-4-neon"),
            },
        })
    elif method == "session/prompt":
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-usage-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Done"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-usage-1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 250000,
                    "size": 1000000,
                    "cost": {"amount": 0.05, "currency": "USD"},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 1200,
                    "outputTokens": 300,
                    "thoughtTokens": 150,
                    "cachedReadTokens": 400,
                    "totalTokens": 2050,
                },
            },
        })
    elif method == "session/set_config_option":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "configOptions": config_options(params.get("value", "claude-opus-5-5")),
            },
        })
"#,
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-usage-merge".into(),
                    label: "ACP Usage Merge".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();

        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "check usage".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let ended_usage = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { usage: Some(u), .. },
            } => Some(u.clone()),
            _ => None,
        });
        assert_eq!(ended_usage.input, 1200);
        assert_eq!(ended_usage.output, 300);
        assert_eq!(ended_usage.thought_tokens, 150);
        assert_eq!(ended_usage.cache_read, 400);
        assert_eq!(ended_usage.total_tokens, 2050);
        assert_eq!(ended_usage.cost_total, 0.05);
        assert_eq!(ended_usage.context_tokens, Some(250_000));
        assert_eq!(ended_usage.context_window, Some(1_000_000));
        assert_eq!(ended_usage.context_percent, Some(25.0));

        // Verify RefreshState replays the merged last_usage.
        driver.send(AgentCommand::RefreshState).unwrap();
        let refreshed_usage = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::UsageUpdated(u)
                if u.input == 1200 && u.context_window == Some(1_000_000) =>
            {
                Some(u.clone())
            }
            _ => None,
        });
        assert_eq!(refreshed_usage.context_tokens, Some(250_000));
        assert_eq!(refreshed_usage.context_percent, Some(25.0));
        assert_eq!(refreshed_usage.cost_total, 0.05);

        // Switch model via config option -> last_usage loses stale context_window/context_percent.
        driver
            .send(AgentCommand::SetModel {
                provider: String::new(),
                model_id: "claude-opus-5-5".into(),
            })
            .unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::ModelChanged { model: Some(m) } if m.id == "claude-opus-5-5" => Some(()),
            _ => None,
        });
        driver.send(AgentCommand::RefreshState).unwrap();
        let after_switch = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::UsageUpdated(u) if u.context_window.is_none() => Some(u.clone()),
            _ => None,
        });
        assert_eq!(after_switch.context_tokens, Some(250_000));
        assert_eq!(after_switch.context_window, None);
        assert_eq!(after_switch.context_percent, None);
        assert_eq!(after_switch.input, 1200);
        assert_eq!(after_switch.cost_total, 0.05);
    }

    #[cfg(unix)]
    #[test]
    fn acp_session_message_live_and_replay_preserve_order_and_dedup_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock-acp-smsg-order.py",
            r#"#!/usr/bin/env python3
import json, sys

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def emit_sequence(root_sid):
    # Turn 1: thinking -> spawn tool -> subagent running -> session_message + chunk -> spawn completed -> read tool -> final text -> subagent idle
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "Inspect graph"}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Planning"}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "tool_call", "toolCallId": "tc-spawn", "title": "spawn_agent", "status": "in_progress"}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "subagent_update", "sessionId": "sub-graph", "title": "Graph Explorer", "state": {"state": "running"}, "capabilities": {"canCancel": True, "canPrompt": False}}}})
    # Inside subagent: message from parent stays top-level with from_parent == true
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "sub-graph", "update": {"sessionUpdate": "session_message", "messageId": "sm-parent", "senderSessionId": root_sid, "recipientSessionId": "sub-graph", "content": {"type": "text", "text": "Check graph edges"}}}})
    # Back on root: subagent replies while root is streaming and tc-spawn is in progress
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "session_message", "messageId": "sm-reply", "senderSessionId": "sub-graph", "recipientSessionId": root_sid, "content": {"type": "text", "text": "Message Type: MESSAGE\nResult line"}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "session_message_chunk", "messageId": "sm-reply", "content": {"type": "text", "text": "\nMore detail"}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "tool_call_update", "toolCallId": "tc-spawn", "status": "completed", "rawOutput": {"ok": True}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "tool_call", "toolCallId": "tc-read", "title": "read", "status": "in_progress"}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "tool_call_update", "toolCallId": "tc-read", "status": "completed", "rawOutput": "ok"}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Final answer."}}}})
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": root_sid, "update": {"sessionUpdate": "subagent_update", "sessionId": "sub-graph", "state": {"state": "idle", "stopReason": "end_turn"}}}})

prompt_count = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "root-live"}})
    elif method == "session/load":
        emit_sequence("root-replay")
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "root-replay"}})
    elif method == "session/prompt":
        prompt_count += 1
        if prompt_count == 1:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Planning"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "tool_call", "toolCallId": "tc-spawn", "title": "spawn_agent", "status": "in_progress"}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "subagent_update", "sessionId": "sub-graph", "title": "Graph Explorer", "state": {"state": "running"}, "capabilities": {"canCancel": True, "canPrompt": False}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "sub-graph", "update": {"sessionUpdate": "session_message", "messageId": "sm-parent", "senderSessionId": "root-live", "recipientSessionId": "sub-graph", "content": {"type": "text", "text": "Check graph edges"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "session_message", "messageId": "sm-reply", "senderSessionId": "sub-graph", "recipientSessionId": "root-live", "content": {"type": "text", "text": "Message Type: MESSAGE\nResult line"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "session_message_chunk", "messageId": "sm-reply", "content": {"type": "text", "text": "\nMore detail"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "tool_call_update", "toolCallId": "tc-spawn", "status": "completed", "rawOutput": {"ok": True}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "tool_call", "toolCallId": "tc-read", "title": "read", "status": "in_progress"}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "tool_call_update", "toolCallId": "tc-read", "status": "completed", "rawOutput": "ok"}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Final answer."}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "subagent_update", "sessionId": "sub-graph", "state": {"state": "idle", "stopReason": "end_turn"}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        else:
            # Turn 2: late idle update for earlier turn's subagent must NOT duplicate a card into turn 2.
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Turn 2"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "subagent_update", "sessionId": "sub-graph", "description": "Late settle", "state": {"state": "idle", "stopReason": "end_turn"}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "root-live", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Turn 2 done."}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let profile = AgentProfile {
            id: "acp-smsg".into(),
            label: "ACP SMsg".into(),
            protocol: AgentProtocol::Acp,
            command: script_path.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };

        // 1. Live streaming path.
        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: profile.clone(),
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "Inspect graph".into(),
                images: Vec::new(),
                delivery: DeliveryMode::Normal,
            })
            .unwrap();

        let mut live_turn1_blocks = None;
        let mut saw_sub_from_parent = false;
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SubagentEvent { session_id, event } if session_id == "sub-graph" => {
                if let AgentEvent::MessageStarted {
                    item:
                        TranscriptItem::SessionMessage {
                            from_parent: true,
                            incoming: true,
                            text,
                            ..
                        },
                } = event.as_ref()
                    && text == "Check graph edges"
                {
                    saw_sub_from_parent = true;
                }
                None
            }
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { blocks, .. },
            } => {
                live_turn1_blocks = Some(blocks.clone());
                None
            }
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });
        assert!(saw_sub_from_parent);
        let live_blocks = live_turn1_blocks.expect("live turn 1 assistant ended");
        let block_order = |blocks: &[AssistantBlock]| -> Vec<&'static str> {
            blocks
                .iter()
                .map(|b| match b {
                    AssistantBlock::Thinking { .. } => "thinking",
                    AssistantBlock::ToolCall { id, .. } if id == "tc-spawn" => "tc-spawn",
                    AssistantBlock::ToolCall { id, .. } if id == "tc-read" => "tc-read",
                    AssistantBlock::ToolCall { .. } => "tc-other",
                    AssistantBlock::Subagent { .. } => "subagent",
                    AssistantBlock::SessionMessage { .. } => "session_message",
                    AssistantBlock::Text { .. } => "text",
                })
                .collect()
        };
        let expected_order = vec![
            "thinking",
            "tc-spawn",
            "subagent",
            "session_message",
            "tc-read",
            "text",
        ];
        assert_eq!(block_order(&live_blocks), expected_order);
        assert!(live_blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::ToolCall { id, status: ToolCallStatus::Completed, .. } if id == "tc-spawn"
        )));
        assert!(live_blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::SessionMessage {
                message_id,
                incoming: true,
                from_parent: false,
                peer_title,
                text,
                ..
            } if message_id == "sm-reply"
                && peer_title.as_deref() == Some("Graph Explorer")
                && text == "Message Type: MESSAGE\nResult line\nMore detail"
        )));

        // Turn 2: late idle update for earlier turn's subagent must NOT duplicate a card into turn 2.
        driver
            .send(AgentCommand::Prompt {
                text: "Next".into(),
                images: Vec::new(),
                delivery: DeliveryMode::Normal,
            })
            .unwrap();
        let mut live_turn2_blocks = None;
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { blocks, .. },
            } => {
                live_turn2_blocks = Some(blocks.clone());
                None
            }
            AgentEvent::AgentSettled { .. } => Some(()),
            _ => None,
        });
        let turn2_blocks = live_turn2_blocks.expect("live turn 2 assistant ended");
        assert!(
            !turn2_blocks
                .iter()
                .any(|b| matches!(b, AssistantBlock::Subagent { .. })),
            "idle subagent update from turn 1 must not duplicate card in turn 2: {turn2_blocks:?}"
        );

        // 2. Replay parity path via session/load.
        let replay_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile,
                session_path: Some(PathBuf::from("root-replay")),
            })
            .unwrap();
        let replay_events = replay_driver.events();
        let mut replay_items = None;
        let mut replay_sub_items = None;
        recv_until(&replay_events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { messages, .. } => {
                replay_items = Some(messages.clone());
                None
            }
            AgentEvent::SubagentHistoryLoaded { info, messages, .. }
                if info.session_id == "sub-graph" =>
            {
                replay_sub_items = Some(messages.clone());
                replay_items.is_some().then_some(())
            }
            _ => None,
        });

        let replay_items = replay_items.expect("replay transcript");
        let replay_assistant_blocks = replay_items
            .iter()
            .find_map(|item| match item {
                TranscriptItem::Assistant { blocks, .. } => Some(blocks),
                _ => None,
            })
            .expect("replay assistant item");
        assert_eq!(block_order(replay_assistant_blocks), expected_order);
        assert!(replay_assistant_blocks.iter().any(|b| matches!(
            b,
            AssistantBlock::SessionMessage {
                message_id,
                incoming: true,
                from_parent: false,
                peer_title,
                text,
                ..
            } if message_id == "sm-reply"
                && peer_title.as_deref() == Some("Graph Explorer")
                && text == "Message Type: MESSAGE\nResult line\nMore detail"
        )));
        let replay_sub_items = replay_sub_items.expect("replay subagent history");
        assert!(replay_sub_items.iter().any(|item| matches!(
            item,
            TranscriptItem::SessionMessage {
                message_id,
                from_parent: true,
                incoming: true,
                text,
                ..
            } if message_id == "sm-parent" && text == "Check graph edges"
        )));
    }

    #[test]
    fn acp_agy_bridge_emits_plan_hides_update_steps_and_streams_subagents() {
        use crate::agent::protocol::AgentDriver as _;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("agy-data");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&repo).unwrap();

        let root_sid = "agy-int-root";
        let child_sid = "agy-int-child";
        let child_log = data_dir
            .join("brain")
            .join(child_sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let root_log = data_dir
            .join("brain")
            .join(root_sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(child_log.parent().unwrap()).unwrap();
        fs::create_dir_all(root_log.parent().unwrap()).unwrap();

        let db_path = data_dir.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                step_count INTEGER NOT NULL DEFAULT 0,
                last_modified_time TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                project_id TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                battle_id TEXT NOT NULL DEFAULT '',
                winning_conversation_id TEXT NOT NULL DEFAULT '',
                not_fully_idle INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0,
                last_user_input_time TEXT NOT NULL DEFAULT '',
                last_user_input_step_index INTEGER NOT NULL DEFAULT -1,
                app_data_dir TEXT NOT NULL DEFAULT '',
                raw_summary BLOB,
                group_id TEXT NOT NULL DEFAULT ''
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, 'research', '', 'CASCADE_RUN_STATUS_IDLE', 0, 0, 1, '2026-12-21T03:00:00Z')",
            rusqlite::params![child_sid, root_sid],
        )
        .unwrap();

        let child_uri = url::Url::from_file_path(&child_log).unwrap();
        fs::write(
            &root_log,
            format!(
                "{}\n{}\n",
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": { "Role": "\"Integration Scout\"", "TypeName": "\"research\"" }
                    }]
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_sid}\", \"logAbsoluteUri\": \"{child_uri}\"}}")
                }),
            ),
        )
        .unwrap();
        fs::write(
            &child_log,
            format!(
                "{}\n",
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "content": "Scout report ready."
                }),
            ),
        )
        .unwrap();

        let script_path = dir.path().join("mock_agy_bridge.py");
        fs::write(
            &script_path,
            format!(
                r#"#!/usr/bin/env python3
import json, sys

for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "_meta": {{ "antigravity": {{ "tier": True }} }}
                }},
                "agentInfo": {{ "name": "Antigravity ACP Server", "version": "1.6.1" }}
            }}
        }}), flush=True)
    elif method == "session/load":
        sid = msg["params"]["sessionId"]
        print(json.dumps({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "steps-1",
                    "name": "update_steps",
                    "title": "Run update_steps",
                    "status": "completed",
                    "rawInput": {{
                        "steps": [
                            {{ "title": "Plan step A", "status": "done" }},
                            {{ "title": "Plan step B", "status": "in_progress" }}
                        ]
                    }}
                }}
            }}
        }}), flush=True)
        print(json.dumps({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "inv-1",
                    "name": "invoke_subagent",
                    "title": "Run invoke_subagent",
                    "status": "completed",
                    "rawInput": {{ "Role": "Integration Scout" }}
                }}
            }}
        }}), flush=True)
        print(json.dumps({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{ "sessionId": sid }}
        }}), flush=True)
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();

        let pool = crate::agent::acp::AcpProcessPool::new();
        let driver = pool
            .start_session(
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo.clone(),
                    cwd: repo,
                    profile: AgentProfile {
                        id: "agy-bridge-test".into(),
                        label: "Antigravity".into(),
                        protocol: AgentProtocol::Acp,
                        command: script_path.to_string_lossy().into_owned(),
                        args: vec![
                            "acp".into(),
                            "--app-data-dir".into(),
                            data_dir.to_string_lossy().into_owned(),
                        ],
                        env: BTreeMap::new(),
                    },
                    session_path: Some(PathBuf::from(root_sid)),
                },
            )
            .unwrap();
        let events = driver.events();

        let mut got_plan = None;
        let mut got_ready_msgs = None;
        let mut got_sub_history = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (got_plan.is_none() || got_ready_msgs.is_none() || got_sub_history.is_none())
            && std::time::Instant::now() < deadline
        {
            if let Ok(ev) = events.recv_blocking() {
                match ev {
                    AgentEvent::PlanUpdated(entries) => {
                        if !entries.is_empty() {
                            got_plan = Some(entries);
                        }
                    }
                    AgentEvent::Ready { messages, .. } => {
                        got_ready_msgs = Some(messages);
                    }
                    AgentEvent::SubagentHistoryLoaded { info, messages, .. }
                        if info.session_id == child_sid =>
                    {
                        got_sub_history = Some((info, messages));
                    }
                    _ => {}
                }
            }
        }

        let plan = got_plan.expect("PlanUpdated should be emitted from update_steps");
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].content, "Plan step A");
        assert_eq!(plan[0].status, "completed");
        assert_eq!(plan[1].content, "Plan step B");
        assert_eq!(plan[1].status, "in_progress");

        let msgs = got_ready_msgs.expect("Ready messages");
        assert!(
            !msgs.iter().any(|item| match item {
                TranscriptItem::Assistant { blocks, .. } => blocks.iter().any(|b| matches!(
                    b,
                    AssistantBlock::ToolCall { name, .. } if name.contains("update_steps")
                )),
                _ => false,
            }),
            "update_steps tool call should be hidden from transcript"
        );

        let (sub_info, sub_msgs) = got_sub_history.expect("SubagentHistoryLoaded");
        assert_eq!(sub_info.title.as_deref(), Some("Integration Scout"));
        assert!(!sub_info.capabilities.can_cancel);
        assert!(!sub_info.capabilities.can_prompt);
        assert!(sub_msgs.iter().any(|item| match item {
            TranscriptItem::Assistant { blocks, .. } => blocks.iter().any(|b| matches!(
                b,
                AssistantBlock::Text { text } if text.contains("Scout report ready.")
            )),
            _ => false,
        }));

        pool.shutdown_all();
    }

    #[test]
    fn acp_shutdown_and_drop_preserve_agy_proxy_active_turn_and_reconnect_streams_live() {
        struct ProxyStopGuard {
            proxy_script: PathBuf,
            socket_path: PathBuf,
        }

        impl Drop for ProxyStopGuard {
            fn drop(&mut self) {
                _ = Command::new("python3")
                    .arg(&self.proxy_script)
                    .arg("stop")
                    .arg("--socket")
                    .arg(&self.socket_path)
                    .output();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("proxy-live.jsonl");
        let proxy_log = dir.path().join("proxy-live-daemon.log");
        let socket_path = dir.path().join("live.sock");
        let proxy_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/agy-acp-proxy.py");
        let _guard = ProxyStopGuard {
            proxy_script: proxy_script.clone(),
            socket_path: socket_path.clone(),
        };

        let mock_agy = write_python_script(
            dir.path(),
            "mock_agy_live",
            r#"#!/usr/bin/env python3
import json
import os
import sys
import threading

log_path = os.environ["MOCK_LIVE_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

active_prompt_id = None
active_sid = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.32"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "load": {}, "close": {}},
                    "_meta": {"antigravity": {"tier": True}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "live-s1"}})
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        active_prompt_id = req_id
        active_sid = params.get("sessionId")
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": active_sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "part-1 "},
                },
            },
        })
        emit({
            "jsonrpc": "2.0",
            "id": "perm-live-1",
            "method": "session/request_permission",
            "params": {
                "sessionId": active_sid,
                "toolCall": {"title": "Run shell check", "kind": "execute"},
                "options": [
                    {"optionId": "allow_once", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
                ],
            },
        })
    elif method is None and req_id == "perm-live-1":
        result = msg.get("result") or {}
        outcome = (result.get("outcome") or {}).get("outcome")
        if outcome == "selected" and active_prompt_id is not None:
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": active_sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "part-2"},
                    },
                },
            })
            def finish(pid=active_prompt_id):
                import time
                time.sleep(0.18)
                emit({"jsonrpc": "2.0", "id": pid, "result": {"stopReason": "end_turn"}})
            threading.Thread(target=finish, daemon=True).start()
            active_prompt_id = None
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_LIVE_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );

        let profile = AgentProfile {
            id: "agy-live".into(),
            label: "Antigravity Live".into(),
            protocol: AgentProtocol::Acp,
            command: proxy_script.to_string_lossy().into_owned(),
            args: vec![
                "attach".into(),
                "--auto-start".into(),
                "--socket".into(),
                socket_path.to_string_lossy().into_owned(),
                "--log-file".into(),
                proxy_log.to_string_lossy().into_owned(),
                "--agy-cmd".into(),
                mock_agy.to_string_lossy().into_owned(),
            ],
            env,
        };

        let hub1 = ProjectAgentHub::default();
        let handle1 = hub1
            .start_session(
                repo.clone(),
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo.clone(),
                    cwd: repo.clone(),
                    profile: profile.clone(),
                    session_path: None,
                },
            )
            .unwrap();
        let events1 = handle1.driver.events();
        let sid = recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } => state.session_id.clone(),
            _ => None,
        });
        assert_eq!(sid, "live-s1");

        handle1
            .driver
            .send(AgentCommand::Prompt {
                text: "keep going".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();
        recv_until(&events1, Duration::from_secs(5), |ev| match ev {
            AgentEvent::InteractionRequested(InteractionRequest::Permission { id, .. }) => {
                Some(id.clone())
            }
            _ => None,
        });

        drop(handle1);
        hub1.shutdown_pooled_processes();
        thread::sleep(Duration::from_millis(250));

        // Verify upstream saw neither session/close nor a cancelled permission response.
        let logged_before: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect();
        assert!(
            !logged_before
                .iter()
                .any(|v| v.get("method").and_then(Value::as_str) == Some("session/close")),
            "shutdown must not send session/close: {logged_before:?}"
        );
        assert!(
            !logged_before.iter().any(|v| {
                v.get("id").and_then(Value::as_str) == Some("perm-live-1")
                    && v["result"]["outcome"]["outcome"].as_str() == Some("cancelled")
            }),
            "shutdown must not cancel pending permissions: {logged_before:?}"
        );

        let status_out = Command::new("python3")
            .arg(&proxy_script)
            .arg("status")
            .arg("--json")
            .arg("--socket")
            .arg(&socket_path)
            .output()
            .unwrap();
        assert!(status_out.status.success());
        let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
        let sess_info = status_json["workers"][0]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["session_id"].as_str() == Some("live-s1"))
            .expect("expected live-s1 preserved in daemon status");
        assert_eq!(sess_info["in_flight"], true);
        assert_eq!(sess_info["pending_permissions"], 1);

        // Client 2 reconnects while the turn is active and blocked on permission.
        let hub2 = ProjectAgentHub::default();
        let handle2 = hub2
            .start_session(
                repo.clone(),
                AgentEndpoint::Local,
                AgentLaunch {
                    repository: repo.clone(),
                    cwd: repo,
                    profile,
                    session_path: Some(PathBuf::from("live-s1")),
                },
            )
            .unwrap();
        let events2 = handle2.driver.events();

        let mut saw_streaming = false;
        let mut saw_part1_preview = false;
        let mut perm_id = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && perm_id.is_none() {
            match events2.recv_blocking() {
                Ok(AgentEvent::RunStateChanged(AgentRunState::Streaming)) => {
                    saw_streaming = true;
                }
                Ok(AgentEvent::TranscriptReplaced(items)) => {
                    let has_user = items.iter().any(|item| match item {
                        TranscriptItem::User { text, .. } => text.contains("keep going"),
                        _ => false,
                    });
                    let has_part1 = items.iter().any(|item| match item {
                        TranscriptItem::Assistant {
                            blocks,
                            streaming: true,
                            ..
                        } => blocks.iter().any(|b| match b {
                            AssistantBlock::Text { text } => text.contains("part-1"),
                            _ => false,
                        }),
                        _ => false,
                    });
                    if has_user && has_part1 {
                        saw_part1_preview = true;
                    }
                }
                Ok(AgentEvent::InteractionRequested(InteractionRequest::Permission {
                    id, ..
                })) => {
                    perm_id = Some(id);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(
            saw_streaming,
            "expected live preview Streaming state before permission"
        );
        assert!(
            saw_part1_preview,
            "expected TranscriptReplaced with user prompt and streaming part-1 before permission"
        );
        let perm_id = perm_id.expect("expected pending permission replayed on reconnect");

        handle2
            .driver
            .send(AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: perm_id,
                    value: "allow_once".into(),
                },
            ))
            .unwrap();

        let mut saw_part2_preview = false;
        let mut ready_messages = None;
        let mut settled_idle = false;
        let finish_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < finish_deadline && !(ready_messages.is_some() && settled_idle) {
            match events2.recv_blocking() {
                Ok(AgentEvent::TranscriptReplaced(items)) => {
                    if items.iter().any(|item| match item {
                        TranscriptItem::Assistant {
                            blocks,
                            streaming: true,
                            ..
                        } => blocks.iter().any(|b| match b {
                            AssistantBlock::Text { text } => text.contains("part-1 part-2"),
                            _ => false,
                        }),
                        _ => false,
                    }) {
                        saw_part2_preview = true;
                    }
                }
                Ok(AgentEvent::Ready { messages, .. }) => {
                    ready_messages = Some(messages);
                }
                Ok(AgentEvent::RunStateChanged(AgentRunState::Idle)) => {
                    settled_idle = true;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(
            saw_part2_preview,
            "expected live TranscriptReplaced preview with part-1 part-2 before turn finished"
        );
        let final_msgs = ready_messages.expect("expected Ready after active turn finished");
        assert!(final_msgs.iter().any(|item| match item {
            TranscriptItem::Assistant { blocks, .. } => blocks.iter().any(|b| match b {
                AssistantBlock::Text { text } => text.contains("part-1 part-2"),
                _ => false,
            }),
            _ => false,
        }));
        assert!(settled_idle, "expected final RunStateChanged(Idle)");

        hub2.shutdown_pooled_processes();
    }

    #[test]
    fn acp_deferred_load_live_preview_timer_and_abort_reconciles_to_idle() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("generic-deferred.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_deferred_load.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_DEFERRED_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj, ensure_ascii=False) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

deferred_load = None

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
                "authMethods": [],
            },
        })
    elif method == "session/load":
        sid = params.get("sessionId")
        if sid == "fast-idle":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": {"type": "text", "text": "hello"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "done quickly"},
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
        elif sid == "slow-active":
            deferred_load = (req_id, sid)
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": {"type": "text", "text": "long task"},
                    },
                },
            })
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc-run-1",
                        "title": "Running checks",
                        "status": "in_progress",
                    },
                },
            })
    elif method == "session/cancel":
        if deferred_load is not None and params.get("sessionId") == deferred_load[1]:
            load_id, sid = deferred_load
            deferred_load = None
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "tc-run-1",
                        "status": "completed",
                    },
                },
            })
            emit({"jsonrpc": "2.0", "id": load_id, "result": {"sessionId": sid}})
"#,
        );

        let mut env = BTreeMap::new();
        env.insert(
            "MOCK_DEFERRED_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );
        let profile = AgentProfile {
            id: "acp-deferred".into(),
            label: "ACP Deferred".into(),
            protocol: AgentProtocol::Acp,
            command: script_path.to_string_lossy().into_owned(),
            args: Vec::new(),
            env,
        };

        // 1. Fast idle session/load must NOT emit spurious Streaming.
        let fast_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: profile.clone(),
                session_path: Some(PathBuf::from("fast-idle")),
            })
            .unwrap();
        let fast_events = fast_driver.events();
        let mut fast_saw_streaming = false;
        let mut fast_ready = false;
        let mut fast_idle = false;
        let fast_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < fast_deadline && !(fast_ready && fast_idle) {
            match fast_events.recv_blocking() {
                Ok(AgentEvent::RunStateChanged(AgentRunState::Streaming)) => {
                    fast_saw_streaming = true;
                }
                Ok(AgentEvent::Ready { .. }) => fast_ready = true,
                Ok(AgentEvent::RunStateChanged(AgentRunState::Idle)) => fast_idle = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(fast_ready && fast_idle);
        assert!(
            !fast_saw_streaming,
            "fast idle session/load must not emit spurious Streaming"
        );
        drop(fast_driver);

        // 2. Slow/deferred session/load triggers live preview via timer, supports Abort, and reconciles to Idle.
        let slow_driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile,
                session_path: Some(PathBuf::from("slow-active")),
            })
            .unwrap();
        let slow_events = slow_driver.events();
        let mut saw_streaming = false;
        let mut saw_running_tool = false;
        let slow_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < slow_deadline && !(saw_streaming && saw_running_tool) {
            match slow_events.recv_blocking() {
                Ok(AgentEvent::RunStateChanged(AgentRunState::Streaming)) => {
                    saw_streaming = true;
                }
                Ok(AgentEvent::TranscriptReplaced(items)) => {
                    if items.iter().any(|item| match item {
                        TranscriptItem::Assistant {
                            blocks,
                            streaming: true,
                            ..
                        } => blocks.iter().any(|b| {
                            matches!(
                                b,
                                AssistantBlock::ToolCall {
                                    id,
                                    status: ToolCallStatus::Running,
                                    ..
                                } if id == "tc-run-1"
                            )
                        }),
                        _ => false,
                    }) {
                        saw_running_tool = true;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_streaming, "expected timer-triggered Streaming preview");
        assert!(
            saw_running_tool,
            "expected TranscriptReplaced with running tool call during deferred load"
        );

        slow_driver.send(AgentCommand::Abort).unwrap();

        let mut slow_ready = false;
        let mut slow_idle = false;
        let abort_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < abort_deadline && !(slow_ready && slow_idle) {
            match slow_events.recv_blocking() {
                Ok(AgentEvent::Ready { .. }) => slow_ready = true,
                Ok(AgentEvent::RunStateChanged(AgentRunState::Idle)) => slow_idle = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(
            slow_ready && slow_idle,
            "expected deferred load to reconcile to Idle"
        );

        let logged: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect();
        assert!(
            logged.iter().any(|v| {
                v.get("method").and_then(Value::as_str) == Some("session/cancel")
                    && v["params"]["sessionId"].as_str() == Some("slow-active")
            }),
            "expected Abort during deferred load to send session/cancel for slow-active: {logged:?}"
        );
    }

    #[test]
    fn acp_live_prompt_records_user_timestamp_and_assistant_duration() {
        use crate::agent::protocol::AgentDriver as _;

        let dir = tempfile::tempdir().unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_timing.py",
            r#"#!/usr/bin/env python3
import json, sys, time

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        emit({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-timed"}})
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        time.sleep(0.025)
        emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done!"}}}})
        emit({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        );
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let driver = AcpDriver::start(
            AgentEndpoint::Local,
            AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "acp-timing".into(),
                    label: "ACP Timing".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                },
                session_path: None,
            },
        )
        .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "Measure me".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let user_ts = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageStarted {
                item: TranscriptItem::User { timestamp_ms, .. },
            } => Some(*timestamp_ms),
            _ => None,
        });
        assert!(
            user_ts.is_some_and(|ts| ts > 0),
            "expected optimistic user timestamp_ms, got {user_ts:?}"
        );

        let asst_dur = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { duration_ms, .. },
            } => Some(*duration_ms),
            _ => None,
        });
        assert!(
            asst_dur.is_some_and(|ms| ms >= 15),
            "expected assistant duration_ms >= 15ms, got {asst_dur:?}"
        );
    }

    #[test]
    fn pi_live_turn_records_assistant_duration_ms() {
        use crate::agent::{pi::PiDriver, protocol::AgentDriver as _};

        let dir = tempfile::tempdir().unwrap();
        let script_path = write_python_script(
            dir.path(),
            "mock_pi_timing.py",
            r#"#!/usr/bin/env python3
import json, sys, time

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    cmd = json.loads(line)
    cid = cmd.get("id")
    ctype = cmd.get("type")
    if ctype == "get_state":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"sessionId": "pi-timed", "isStreaming": False, "isCompacting": False, "autoCompactionEnabled": True, "messageCount": 0, "pendingMessageCount": 0}})
    elif ctype == "get_messages":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"messages": []}})
    elif ctype == "get_available_models":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"models": []}})
    elif ctype == "get_available_thinking_levels":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"levels": []}})
    elif ctype == "get_session_stats":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"tokens": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}, "cost": 0}})
    elif ctype == "get_fork_messages":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"messages": []}})
    elif ctype == "prompt":
        emit({"id": cid, "type": "response", "command": ctype, "success": True, "data": {"disposition": "started"}})
        emit({"type": "agent_start"})
        emit({"type": "message_start", "message": {"role": "user", "content": cmd["message"], "timestamp": 1000}})
        emit({"type": "message_end", "message": {"role": "user", "content": cmd["message"], "timestamp": 1000}})
        emit({"type": "message_start", "message": {"role": "assistant", "content": [], "stopReason": "pending", "timestamp": 1001}})
        time.sleep(0.025)
        emit({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "Pi done."}], "stopReason": "stop", "timestamp": 1002}})
        emit({"type": "agent_end", "messages": [], "willRetry": False})
        emit({"type": "agent_settled", "aborted": False})
"#,
        );
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let driver = PiDriver::start(
            AgentEndpoint::Local,
            AgentLaunch {
                repository: repo.clone(),
                cwd: repo,
                profile: AgentProfile {
                    id: "pi-timing".into(),
                    label: "Pi Timing".into(),
                    protocol: AgentProtocol::PiRpc,
                    command: script_path.to_string_lossy().into_owned(),
                    args: vec!["--mode".into(), "rpc".into()],
                    env: BTreeMap::new(),
                },
                session_path: None,
            },
        )
        .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { .. } => Some(()),
            _ => None,
        });

        driver
            .send(AgentCommand::Prompt {
                text: "Time Pi".into(),
                delivery: DeliveryMode::Normal,
                images: Vec::new(),
            })
            .unwrap();

        let asst_dur = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::MessageEnded {
                item: TranscriptItem::Assistant { duration_ms, .. },
            } => Some(*duration_ms),
            _ => None,
        });
        assert!(
            asst_dur.is_some_and(|ms| ms >= 15),
            "expected Pi assistant duration_ms >= 15ms, got {asst_dur:?}"
        );
    }

    #[test]
    fn acp_list_sessions_preserves_order_pins_fresh_session_and_serializes_requests() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let log_path = dir.path().join("acp-list-order.jsonl");
        let script_path = write_python_script(
            dir.path(),
            "mock_acp_list_order.py",
            r#"#!/usr/bin/env python3
import json
import os
import sys
import time

repo_root = os.environ["MOCK_ACP_ROOT"]
log_path = os.environ["MOCK_ACP_LOG"]
new_seq = 0
list_seq = 0

def record(entry):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}},
                },
                "authMethods": [],
            },
        })
    elif method == "session/close":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/new":
        new_seq += 1
        sid = f"fresh-{new_seq}"
        if new_seq == 3:
            time.sleep(0.08)
        record({"event": "new_done", "sid": sid})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method == "session/list":
        list_seq += 1
        record({"event": "list", "seq": list_seq})
        if list_seq == 1:
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [
                        {"sessionId": "z-newest", "cwd": repo_root, "title": "Z"},
                        {"sessionId": "a-middle", "cwd": repo_root, "title": "A"},
                        {"sessionId": "fresh-1", "title": "Fresh 1"},
                        {"sessionId": "m-oldest", "cwd": repo_root, "title": "M"},
                    ],
                },
            })
        elif list_seq == 2:
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [
                        {"sessionId": "old-2", "cwd": repo_root, "title": "Old 2", "updatedAt": "2026-01-02T00:00:00Z"},
                        {"sessionId": "fresh-2", "title": "Fresh 2"},
                        {"sessionId": "old-1", "cwd": repo_root, "title": "Old 1", "updatedAt": "2026-01-01T00:00:00Z"},
                    ],
                },
            })
        elif list_seq == 3:
            time.sleep(0.08)
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [
                        {"sessionId": "fresh-3", "title": "Fresh 3"},
                    ],
                },
            })
        else:
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessions": [
                        {"sessionId": "fresh-3", "title": "Fresh 3 Refreshed"},
                    ],
                },
            })
"#,
        );

        let mut env = BTreeMap::new();
        env.insert("MOCK_ACP_ROOT".into(), repo.to_string_lossy().into_owned());
        env.insert(
            "MOCK_ACP_LOG".into(),
            log_path.to_string_lossy().into_owned(),
        );

        let driver = AgentEndpoint::Local
            .start_driver(AgentLaunch {
                repository: repo.clone(),
                cwd: repo.clone(),
                profile: AgentProfile {
                    id: "acp-order".into(),
                    label: "ACP Order".into(),
                    protocol: AgentProtocol::Acp,
                    command: script_path.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env,
                },
                session_path: None,
            })
            .unwrap();
        let events = driver.events();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("fresh-1") => {
                Some(())
            }
            _ => None,
        });

        // 1. All-zero timestamps preserve server order (no UUID scramble) and pin fresh-1 at index 0 with cwd filled.
        driver.send(AgentCommand::ListSessions).unwrap();
        let list1 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let ids1: Vec<&str> = list1.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids1, vec!["fresh-1", "z-newest", "a-middle", "m-oldest"]);
        assert_eq!(list1[0].cwd, repo);
        assert_eq!(list1[0].updated_at_ms, 0);

        // 2. With timestamps present, fresh-2 missing updatedAt/cwd is promoted above existing sessions with cwd filled.
        driver.send(AgentCommand::NewSession).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("fresh-2") => {
                Some(())
            }
            _ => None,
        });
        driver.send(AgentCommand::ListSessions).unwrap();
        let list2 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        let ids2: Vec<&str> = list2.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids2, vec!["fresh-2", "old-2", "old-1"]);
        assert_eq!(list2[0].cwd, repo);
        assert!(list2[0].updated_at_ms > list2[1].updated_at_ms);

        // 3. ListSessions sent immediately after NewSession waits for fresh-3, and overlapping ListSessions queues instead of dropping.
        driver.send(AgentCommand::NewSession).unwrap();
        driver.send(AgentCommand::ListSessions).unwrap();
        recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::Ready { state, .. } if state.session_id.as_deref() == Some("fresh-3") => {
                Some(())
            }
            _ => None,
        });
        // `finish_session_start` has now dispatched list 3 (sleeping 80ms); queue list 4 while it is in flight.
        driver.send(AgentCommand::ListSessions).unwrap();
        let list3 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert_eq!(list3[0].title, "Fresh 3");
        let list4 = recv_until(&events, Duration::from_secs(5), |ev| match ev {
            AgentEvent::SessionsListed { sessions, .. } => Some(sessions.clone()),
            _ => None,
        });
        assert_eq!(list4[0].title, "Fresh 3 Refreshed");

        let log_entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let fresh3_idx = log_entries
            .iter()
            .position(|e| e["event"] == "new_done" && e["sid"] == "fresh-3")
            .expect("fresh-3 recorded");
        let list3_idx = log_entries
            .iter()
            .position(|e| e["event"] == "list" && e["seq"] == 3)
            .expect("list 3 recorded");
        assert!(
            fresh3_idx < list3_idx,
            "list 3 should wait for fresh-3 NewSession completion: {log_entries:?}"
        );
    }
}
