#!/usr/bin/env python3
"""Keepalive ACP stdio-to-Unix-socket proxy for `agy acp`.

During development of `stroll`, restarting or killing the editor normally closes
the child `agy acp` stdio pipe and aborts any active turn. This proxy decouples
the `agy acp` subprocess lifecycle from `stroll`:

- `daemon`: hosts one `agy acp` worker per repository `cwd` over a private
  Unix domain socket (`0600`), drains stdout/stderr continuously, buffers
  in-flight `session/update` events, and preserves pending
  `session/request_permission` prompts across client disconnects.
- `attach`: speaks standard ACP JSON-RPC over stdin/stdout so `stroll` can
  launch it just like `agy acp`, forwarding everything to the daemon for the
  current working directory (`--auto-start` supported).
- `configure`: writes or updates `[agent.profiles.<id>]` in `stroll`'s
  `config.toml` (default label `"Antigravity"`).
- `status` / `stop`: inspect or shut down the running daemon.
"""

from __future__ import annotations

import argparse
import asyncio
import collections
import dataclasses
import errno
import json
import os
import re
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from collections.abc import Iterable
from pathlib import Path
from typing import Any

VERSION = "0.1.0"
MAX_LINE_BYTES = 64 * 1024 * 1024
SHUTDOWN_CANCEL_GRACE_SECONDS = 0.2
MAX_COMPLETED_UPDATES = 20_000
STDERR_TAIL_BYTES = 8192
AUTO_START_TIMEOUT_SECONDS = 5.0
DELETE_TIMEOUT_SECONDS = 15.0
CLOSE_BEFORE_DELETE_TIMEOUT_SECONDS = 5.0


def default_socket_path() -> Path:
    override = os.environ.get("AGY_ACP_PROXY_SOCKET")
    if override:
        return Path(override)
    runtime_dir = os.environ.get("XDG_RUNTIME_DIR")
    if runtime_dir:
        return Path(runtime_dir) / "stroll-agy-acp.sock"
    return Path(f"/tmp/stroll-agy-acp-{os.getuid()}.sock")


def default_log_path() -> Path:
    override = os.environ.get("AGY_ACP_PROXY_LOG")
    if override:
        return Path(override)
    runtime_dir = os.environ.get("XDG_RUNTIME_DIR")
    if runtime_dir:
        return Path(runtime_dir) / "stroll-agy-acp.log"
    return Path(f"/tmp/stroll-agy-acp-{os.getuid()}.log")


def default_config_path() -> Path:
    override = os.environ.get("STROLL_CONFIG")
    if override:
        return Path(override)
    if sys.platform == "darwin":
        return (
            Path.home()
            / "Library"
            / "Application Support"
            / "stroll"
            / "config.toml"
        )
    xdg_config = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg_config) if xdg_config else (Path.home() / ".config")
    return base / "stroll" / "config.toml"


def toml_key(key: str) -> str:
    if re.fullmatch(r"[A-Za-z0-9_-]+", key):
        return key
    return json.dumps(key, ensure_ascii=False)


def toml_str(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


def toml_str_list(values: list[str]) -> str:
    return "[" + ", ".join(toml_str(v) for v in values) + "]"


def parse_section_header(line: str) -> tuple[str, ...] | None:
    stripped = line.lstrip()
    if not stripped.startswith("[") or stripped.startswith("[["):
        return None
    i = 1
    in_double = False
    in_single = False
    escaped = False
    close_idx = -1
    while i < len(stripped):
        ch = stripped[i]
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "]":
                close_idx = i
                break
        i += 1
    if close_idx < 0:
        return None
    trailing = stripped[close_idx + 1 :].strip()
    if trailing and not trailing.startswith("#"):
        return None
    inner = stripped[1:close_idx].strip()
    if not inner:
        return None

    segments: list[str] = []
    pos = 0
    while pos < len(inner):
        while pos < len(inner) and inner[pos] in " \t":
            pos += 1
        if pos >= len(inner):
            return None
        ch = inner[pos]
        if ch == '"':
            end = pos + 1
            esc = False
            while end < len(inner):
                c = inner[end]
                if esc:
                    esc = False
                elif c == "\\":
                    esc = True
                elif c == '"':
                    break
                end += 1
            if end >= len(inner) or inner[end] != '"':
                return None
            try:
                segments.append(json.loads(inner[pos : end + 1]))
            except json.JSONDecodeError:
                return None
            pos = end + 1
        elif ch == "'":
            end = inner.find("'", pos + 1)
            if end < 0:
                return None
            segments.append(inner[pos + 1 : end])
            pos = end + 1
        else:
            m = re.match(r"[A-Za-z0-9_-]+", inner[pos:])
            if not m:
                return None
            segments.append(m.group(0))
            pos += len(m.group(0))
        while pos < len(inner) and inner[pos] in " \t":
            pos += 1
        if pos < len(inner):
            if inner[pos] != ".":
                return None
            pos += 1
            if pos >= len(inner):
                return None
    return tuple(segments) if segments else None


def split_toml_sections(text: str) -> list[tuple[tuple[str, ...] | None, list[str]]]:
    sections: list[tuple[tuple[str, ...] | None, list[str]]] = []
    current_header: tuple[str, ...] | None = None
    current_lines: list[str] = []
    for line in text.splitlines(keepends=True):
        header = parse_section_header(line)
        if header is not None or (
            line.lstrip().startswith("[[") and "]" in line
        ):
            if current_lines or current_header is not None:
                sections.append((current_header, current_lines))
            current_header = header
            current_lines = [line]
        else:
            current_lines.append(line)
    if current_lines or current_header is not None:
        sections.append((current_header, current_lines))
    return sections


def _join_sections(sections: list[tuple[tuple[str, ...] | None, list[str]]]) -> str:
    out = "".join("".join(lines) for _, lines in sections)
    if out and not out.endswith("\n"):
        out += "\n"
    return out


def upsert_profile_in_toml(
    text: str,
    *,
    profile_id: str,
    label: str,
    command: str,
    attach_args: list[str],
    set_default: bool,
) -> str:
    if not text.strip():
        text = "version = 1\n"
    else:
        tomllib.loads(text)

    sections = split_toml_sections(text)
    target_section = ("agent", "profiles", profile_id)
    profile_lines = [
        f"[agent.profiles.{toml_key(profile_id)}]\n",
        f"label = {toml_str(label)}\n",
        'protocol = "acp"\n',
        f"command = {toml_str(command)}\n",
        f"args = {toml_str_list(attach_args)}\n",
    ]

    if set_default:
        agent_idx = next(
            (i for i, (hdr, _) in enumerate(sections) if hdr == ("agent",)), None
        )
        if agent_idx is not None:
            hdr, lines = sections[agent_idx]
            replaced = False
            new_lines: list[str] = []
            for line in lines:
                m = re.match(
                    r"^(\s*)default(\s*=\s*)(.*?)(\s*(?:#.*)?)\r?\n?$", line
                )
                if m and not replaced:
                    suffix = m.group(4)
                    new_lines.append(
                        f"{m.group(1)}default{m.group(2)}{toml_str(profile_id)}{suffix}\n"
                    )
                    replaced = True
                else:
                    new_lines.append(line)
            if not replaced:
                new_lines.insert(1, f"default = {toml_str(profile_id)}\n")
            sections[agent_idx] = (hdr, new_lines)
        else:
            if sections and sections[-1][1] and sections[-1][1][-1].strip():
                sections[-1][1].append("\n")
            sections.append(
                (("agent",), ["[agent]\n", f"default = {toml_str(profile_id)}\n"])
            )

    profile_idx = next(
        (i for i, (hdr, _) in enumerate(sections) if hdr == target_section), None
    )
    if profile_idx is not None:
        old_lines = sections[profile_idx][1]
        trailing_blanks: list[str] = []
        for line in reversed(old_lines[1:]):
            if not line.strip():
                trailing_blanks.append(line)
            else:
                break
        if trailing_blanks:
            profile_lines.extend(reversed(trailing_blanks))
        elif profile_idx + 1 < len(sections):
            profile_lines.append("\n")
        sections[profile_idx] = (target_section, profile_lines)
    else:
        if sections and sections[-1][1] and sections[-1][1][-1].strip():
            sections[-1][1].append("\n")
        sections.append((target_section, profile_lines))

    updated = _join_sections(sections)
    tomllib.loads(updated)
    return updated


def remove_profile_from_toml(text: str, *, profile_id: str) -> tuple[str, bool]:
    if not text.strip():
        return text, False
    tomllib.loads(text)
    target_section = ("agent", "profiles", profile_id)
    sections = split_toml_sections(text)
    filtered = [(hdr, lines) for hdr, lines in sections if hdr != target_section]
    if len(filtered) == len(sections):
        return text, False
    updated = _join_sections(filtered)
    updated = re.sub(r"\n{3,}", "\n\n", updated).lstrip("\n")
    if updated and not updated.endswith("\n"):
        updated += "\n"
    tomllib.loads(updated)
    return updated, True


def atomic_write_config(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    mode = 0o600
    if path.exists():
        mode = stat.S_IMODE(path.stat().st_mode)
    fd, tmp_name = tempfile.mkstemp(dir=path.parent, prefix=".config.", suffix=".tmp")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def encode_jsonl(obj: Any) -> bytes:
    return (
        json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        + b"\n"
    )


def rpc_key(rpc_id: Any) -> str:
    return json.dumps(rpc_id, sort_keys=True, separators=(",", ":"))


def extract_prompt_text(prompt: Any) -> str:
    if not isinstance(prompt, list):
        return ""
    parts: list[str] = []
    for block in prompt:
        if not isinstance(block, dict):
            continue
        block_type = block.get("type")
        if block_type in (None, "text"):
            text = block.get("text")
            if isinstance(text, str) and text:
                parts.append(text)
    return "\n".join(parts)


def make_user_chunk_notification(session_id: str, text: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": text},
            },
        },
    }


def deep_copy_json(obj: Any) -> Any:
    return json.loads(json.dumps(obj))


def _capability_enabled(val: Any) -> bool:
    return val is not None and val is not False


def _has_custom_agy_dir_flag(args: list[str]) -> bool:
    flags = ("app-data-dir", "app_data_dir", "gemini-dir", "gemini_dir")
    for arg in args:
        trimmed = arg.strip()
        if not trimmed.startswith("-"):
            continue
        name = trimmed.lstrip("-")
        if any(name == flag or name.startswith(f"{flag}=") for flag in flags):
            return True
    return False


def _has_meta_capability(meta_sources: list[Any], parts: tuple[str, ...]) -> bool:
    dotted = ".".join(parts)
    for meta in meta_sources:
        if not isinstance(meta, dict):
            continue
        if _capability_enabled(meta.get(dotted)):
            return True
        cur: Any = meta
        matched = True
        for part in parts:
            if not isinstance(cur, dict) or part not in cur:
                matched = False
                break
            cur = cur[part]
        if matched and _capability_enabled(cur):
            return True
    return False


def _is_antigravity_init(result: dict[str, Any]) -> bool:
    agent_caps = result.get("agentCapabilities")
    if not isinstance(agent_caps, dict):
        agent_caps = {}
    sc = agent_caps.get("sessionCapabilities")
    if not isinstance(sc, dict):
        sc = {}
    sc_snake = agent_caps.get("session_capabilities")
    if not isinstance(sc_snake, dict):
        sc_snake = {}
    meta_sources = [
        sc.get("_meta"),
        sc_snake.get("_meta"),
        agent_caps.get("_meta"),
        result.get("_meta"),
    ]
    if _has_meta_capability(meta_sources, ("antigravity",)):
        return True
    agent_info = result.get("agentInfo")
    if isinstance(agent_info, dict):
        name = agent_info.get("name")
        if isinstance(name, str) and "antigravity" in name.lower():
            return True
    return False


def _has_native_session_delete(result: dict[str, Any]) -> bool:
    agent_caps = result.get("agentCapabilities")
    if not isinstance(agent_caps, dict):
        return False
    for key in ("sessionCapabilities", "session_capabilities"):
        sc = agent_caps.get(key)
        if isinstance(sc, dict) and _capability_enabled(sc.get("delete")):
            return True
    return False


def _supports_upstream_session_close(result: dict[str, Any]) -> bool:
    agent_caps = result.get("agentCapabilities")
    if not isinstance(agent_caps, dict):
        return False
    for key in ("sessionCapabilities", "session_capabilities"):
        sc = agent_caps.get(key)
        if isinstance(sc, dict) and _capability_enabled(sc.get("close")):
            return True
    return False


def _sync_session_config_state(session: SessionState, config_options: Any) -> None:
    session.last_session_result["configOptions"] = deep_copy_json(config_options)
    if not isinstance(config_options, list):
        return
    model_val: str | None = None
    thought_val: str | None = None
    mode_val: str | None = None
    for option in config_options:
        if not isinstance(option, dict):
            continue
        opt_id = option.get("id")
        category = option.get("category")
        current = option.get("currentValue")
        if not isinstance(current, str):
            continue
        if category == "model" or opt_id == "model":
            model_val = current
        elif category == "thought_level" or opt_id in (
            "thought_level",
            "reasoning_effort",
            "thinking_level",
        ):
            thought_val = current
        elif category == "mode" or opt_id == "mode":
            mode_val = current
    if isinstance(mode_val, str) and mode_val:
        modes = session.last_session_result.get("modes")
        if isinstance(modes, dict):
            modes["currentModeId"] = mode_val
    if isinstance(model_val, str) and model_val:
        models = session.last_session_result.get("models")
        if isinstance(models, dict):
            available_ids = {
                entry.get("modelId") or entry.get("id")
                for entry in (models.get("availableModels") or [])
                if isinstance(entry, dict)
            }
            if (
                isinstance(thought_val, str)
                and thought_val
                and f"{model_val}-{thought_val}" in available_ids
            ):
                models["currentModelId"] = f"{model_val}-{thought_val}"
            else:
                models["currentModelId"] = model_val


def _sync_session_mode_state(session: SessionState, mode_id: str) -> None:
    modes = session.last_session_result.get("modes")
    if isinstance(modes, dict):
        modes["currentModeId"] = mode_id
    config_options = session.last_session_result.get("configOptions")
    if isinstance(config_options, list):
        for option in config_options:
            if not isinstance(option, dict):
                continue
            if option.get("category") == "mode" or option.get("id") == "mode":
                option["currentValue"] = mode_id


def _is_agy_conversation_not_found(output: str) -> bool:
    lower = output.lower()
    return "conversation" in lower and "not found" in lower


def log_daemon(msg: str) -> None:
    ts = time.strftime("%Y-%m-%d %H:%M:%S")
    sys.stderr.write(f"[{ts}] [agy-acp-proxy] {msg}\n")
    sys.stderr.flush()


@dataclasses.dataclass
class ActiveTurn:
    upstream_id: int
    prompt_text: str
    started_at: float
    updates: list[dict[str, Any]] = dataclasses.field(default_factory=list)
    pending_permissions: dict[str, dict[str, Any]] = dataclasses.field(
        default_factory=dict
    )
    delayed_cancels: dict[str, tuple[ClientConnection, asyncio.Task[None]]] = (
        dataclasses.field(default_factory=dict)
    )
    load_waiters: list[tuple[ClientConnection, Any]] = dataclasses.field(
        default_factory=list
    )


@dataclasses.dataclass
class SessionState:
    session_id: str
    last_session_result: dict[str, Any] = dataclasses.field(default_factory=dict)
    available_commands_update: dict[str, Any] | None = None
    latest_plan_update: dict[str, Any] | None = None
    completed_updates: list[dict[str, Any]] = dataclasses.field(default_factory=list)
    active_turn: ActiveTurn | None = None
    queued_prompts: collections.deque[tuple[ClientConnection, Any, dict[str, Any]]] = (
        dataclasses.field(default_factory=collections.deque)
    )
    loading_replay: list[dict[str, Any]] | None = None
    clients: set[ClientConnection] = dataclasses.field(default_factory=set)
    loading_clients: set[ClientConnection] = dataclasses.field(default_factory=set)
    parent_session_id: str | None = None
    child_session_ids: list[str] = dataclasses.field(default_factory=list)
    latest_subagent_updates: dict[str, dict[str, Any]] = dataclasses.field(
        default_factory=dict
    )
    pending_permissions: dict[str, dict[str, Any]] = dataclasses.field(
        default_factory=dict
    )
    delayed_cancels: dict[str, tuple[ClientConnection, asyncio.Task[None]]] = (
        dataclasses.field(default_factory=dict)
    )

    def append_completed(self, items: list[dict[str, Any]]) -> None:
        self.completed_updates.extend(items)
        if len(self.completed_updates) > MAX_COMPLETED_UPDATES:
            excess = len(self.completed_updates) - MAX_COMPLETED_UPDATES
            del self.completed_updates[:excess]


@dataclasses.dataclass
class PendingUpstream:
    client: ClientConnection | None
    client_id: Any
    method: str
    session_id: str | None
    params: dict[str, Any]


class ClientConnection:
    def __init__(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        peer_pid: int | None = None,
    ) -> None:
        self.reader = reader
        self.writer = writer
        self.peer_pid = peer_pid
        self.closed = False
        self.write_lock = asyncio.Lock()

    async def send_obj(self, obj: Any) -> bool:
        return await self.send_bytes(encode_jsonl(obj))

    async def send_bytes(self, data: bytes) -> bool:
        if self.closed:
            return False
        async with self.write_lock:
            if self.closed:
                return False
            try:
                self.writer.write(data)
                await self.writer.drain()
                return True
            except (ConnectionResetError, BrokenPipeError, OSError):
                self.closed = True
                return False

    async def close(self) -> None:
        if self.closed:
            return
        self.closed = True
        try:
            self.writer.close()
            await self.writer.wait_closed()
        except OSError:
            pass


class AcpWorker:
    """Manages one long-lived `agy acp` subprocess for a single workspace `cwd`."""

    def __init__(
        self,
        cwd: str,
        agy_cmd: str,
        agy_args: list[str],
        on_exit: Any,
    ) -> None:
        self.cwd = cwd
        self.agy_cmd = agy_cmd
        self.agy_args = list(agy_args)
        self.on_exit = on_exit

        self.proc: asyncio.subprocess.Process | None = None
        self.write_lock = asyncio.Lock()
        self.stdout_task: asyncio.Task[None] | None = None
        self.stderr_task: asyncio.Task[None] | None = None
        self.wait_task: asyncio.Task[None] | None = None

        self.stderr_tail = bytearray()
        self.clients: set[ClientConnection] = set()
        self.exited = False

        self.next_upstream_id = 1
        self.pending_upstream: dict[int, PendingUpstream] = {}

        self.init_result: dict[str, Any] | None = None
        self.init_waiters: list[tuple[ClientConnection, Any]] = []
        self.init_in_flight = False
        self.negotiated_client_capabilities: dict[str, Any] = {}
        self.cli_delete_enabled: bool = False
        self.supports_upstream_close: bool = False

        self.sessions: dict[str, SessionState] = {}
        self.child_to_parent: dict[str, str] = {}
        self.recently_closed_sessions: dict[str, None] = {}
        self.deleted_session_ids: set[str] = set()
        self.pending_close_futures: dict[str, list[asyncio.Future[None]]] = {}
        self.delete_tasks: set[asyncio.Task[None]] = set()
        self.pending_permissions: dict[str, tuple[str | None, dict[str, Any]]] = {}
        self.recently_answered_permissions: collections.deque[str] = collections.deque(
            maxlen=256
        )
        self.worker_available_commands: dict[str, Any] | None = None

    @property
    def alive(self) -> bool:
        return (
            not self.exited
            and self.proc is not None
            and self.proc.returncode is None
        )

    async def start(self) -> None:
        log_daemon(
            f"Starting worker for cwd={self.cwd!r}: {self.agy_cmd} {' '.join(self.agy_args)}"
        )
        self.proc = await asyncio.create_subprocess_exec(
            self.agy_cmd,
            *self.agy_args,
            cwd=self.cwd,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            limit=MAX_LINE_BYTES,
            start_new_session=True,
        )
        self.stdout_task = asyncio.create_task(self._read_stdout())
        self.stderr_task = asyncio.create_task(self._read_stderr())
        self.wait_task = asyncio.create_task(self._wait_exit())

    async def attach_client(self, client: ClientConnection) -> None:
        self.clients.add(client)
        log_daemon(
            f"Client attached (pid={client.peer_pid}) to cwd={self.cwd!r} "
            f"(worker pid={self.proc.pid if self.proc else None}, clients={len(self.clients)})"
        )

    async def detach_client(self, client: ClientConnection) -> None:
        if client in self.clients:
            self.clients.discard(client)
            log_daemon(
                f"Client detached (pid={client.peer_pid}) from cwd={self.cwd!r} "
                f"(remaining clients={len(self.clients)})"
            )
        await self._on_client_disconnected(client)

    async def _on_client_disconnected(self, client: ClientConnection) -> None:
        # Preserve any permissions whose cancel grace timer has not expired yet.
        for session in self.sessions.values():
            session.clients.discard(client)
            session.loading_clients.discard(client)
            if session.active_turn is not None:
                for key, (owner, task) in list(
                    session.active_turn.delayed_cancels.items()
                ):
                    if owner is client:
                        task.cancel()
                        session.active_turn.delayed_cancels.pop(key, None)
                if session.active_turn.load_waiters:
                    session.active_turn.load_waiters = [
                        (c, cid)
                        for (c, cid) in session.active_turn.load_waiters
                        if c is not client
                    ]
            for key, (owner, task) in list(session.delayed_cancels.items()):
                if owner is client:
                    task.cancel()
                    session.delayed_cancels.pop(key, None)
            if session.queued_prompts:
                session.queued_prompts = collections.deque(
                    item for item in session.queued_prompts if item[0] is not client
                )
        for pending in self.pending_upstream.values():
            if pending.client is client:
                pending.client = None
        self.init_waiters = [
            (c, cid) for (c, cid) in self.init_waiters if c is not client
        ]

    async def shutdown(self) -> None:
        for task in list(self.delete_tasks):
            task.cancel()
        self.delete_tasks.clear()
        self._resolve_all_close_futures()
        for client in list(self.clients):
            await client.close()
        self.clients.clear()
        for session in self.sessions.values():
            session.clients.clear()
            session.loading_clients.clear()
            if session.active_turn is not None:
                for _, task in list(session.active_turn.delayed_cancels.values()):
                    task.cancel()
                session.active_turn.delayed_cancels.clear()
                session.active_turn.load_waiters.clear()
            for _, task in list(session.delayed_cancels.values()):
                task.cancel()
            session.delayed_cancels.clear()
        if self.proc is not None and self.proc.returncode is None:
            try:
                if self.proc.stdin is not None and not self.proc.stdin.is_closing():
                    self.proc.stdin.close()
            except OSError:
                pass
            try:
                await asyncio.wait_for(self.proc.wait(), timeout=1.0)
            except asyncio.TimeoutError:
                try:
                    self.proc.terminate()
                    await asyncio.wait_for(self.proc.wait(), timeout=1.0)
                except (asyncio.TimeoutError, ProcessLookupError):
                    try:
                        self.proc.kill()
                        await self.proc.wait()
                    except ProcessLookupError:
                        pass
        for task in (self.stdout_task, self.stderr_task, self.wait_task):
            if task is not None and not task.done():
                task.cancel()

    async def _send_upstream(self, obj: Any) -> bool:
        if self.proc is None or self.proc.stdin is None or self.exited:
            return False
        data = encode_jsonl(obj)
        async with self.write_lock:
            if self.proc.stdin.is_closing() or self.exited:
                return False
            try:
                self.proc.stdin.write(data)
                await self.proc.stdin.drain()
                return True
            except (BrokenPipeError, ConnectionResetError, OSError):
                return False

    async def _send_to_client(self, client: ClientConnection | None, obj: Any) -> None:
        if client is None or client not in self.clients or client.closed:
            return
        ok = await client.send_obj(obj)
        if not ok and client in self.clients:
            await self.detach_client(client)

    async def _send_to_clients(
        self, clients: Iterable[ClientConnection], obj: Any
    ) -> None:
        for client in list(clients):
            await self._send_to_client(client, obj)

    def _collect_descendants(self, session_id: str) -> list[str]:
        descendants: list[str] = []
        visited: set[str] = {session_id}
        queue = collections.deque([session_id])
        while queue:
            cur = queue.popleft()
            state = self.sessions.get(cur)
            if state is None:
                continue
            for child_id in state.child_session_ids:
                if child_id not in visited:
                    visited.add(child_id)
                    descendants.append(child_id)
                    queue.append(child_id)
        return descendants

    def _target_clients_for_session(self, session_id: str) -> set[ClientConnection]:
        targets: set[ClientConnection] = set()
        cur: str | None = session_id
        visited: set[str] = set()
        while cur and cur not in visited:
            visited.add(cur)
            state = self.sessions.get(cur)
            if state is not None:
                targets.update(state.clients)
                parent_id = state.parent_session_id or self.child_to_parent.get(cur)
            else:
                parent_id = self.child_to_parent.get(cur)
            cur = parent_id
        return targets

    def _ancestor_loading_session(self, session_id: str) -> SessionState | None:
        cur: str | None = self.child_to_parent.get(session_id)
        visited: set[str] = {session_id}
        while cur and cur not in visited:
            visited.add(cur)
            state = self.sessions.get(cur)
            if state is not None and state.loading_replay is not None:
                return state
            cur = (
                state.parent_session_id
                if state is not None and state.parent_session_id
                else self.child_to_parent.get(cur)
            )
        return None

    def _clear_session_permissions(self, session_id: str) -> None:
        session = self.sessions.get(session_id)
        if session is not None:
            for key, (_, task) in list(session.delayed_cancels.items()):
                task.cancel()
                self.pending_permissions.pop(key, None)
            session.delayed_cancels.clear()
            for key in list(session.pending_permissions.keys()):
                self.pending_permissions.pop(key, None)
            session.pending_permissions.clear()
            if session.active_turn is not None:
                for key, (_, task) in list(session.active_turn.delayed_cancels.items()):
                    task.cancel()
                    self.pending_permissions.pop(key, None)
                session.active_turn.delayed_cancels.clear()
                for key in list(session.active_turn.pending_permissions.keys()):
                    self.pending_permissions.pop(key, None)
                session.active_turn.pending_permissions.clear()
        for key in [
            k for k, (sid, _) in self.pending_permissions.items() if sid == session_id
        ]:
            self.pending_permissions.pop(key, None)

    def _register_close_future(self, session_id: str) -> asyncio.Future[None]:
        loop = asyncio.get_running_loop()
        fut = loop.create_future()
        self.pending_close_futures.setdefault(session_id, []).append(fut)
        return fut

    def _resolve_close_futures(self, session_id: str) -> None:
        futures = self.pending_close_futures.pop(session_id, [])
        for fut in futures:
            if not fut.done():
                fut.set_result(None)

    def _resolve_all_close_futures(self) -> None:
        for session_id in list(self.pending_close_futures.keys()):
            self._resolve_close_futures(session_id)

    def _mark_session_closed(self, session_id: str) -> None:
        to_close = [session_id] + self._collect_descendants(session_id)
        for sid in to_close:
            self.recently_closed_sessions[sid] = None
        while len(self.recently_closed_sessions) > 1000:
            oldest = next(iter(self.recently_closed_sessions))
            self.recently_closed_sessions.pop(oldest, None)

    async def _evict_session(
        self, session_id: str, reason: str = "Session closed"
    ) -> None:
        to_evict = self._collect_descendants(session_id) + [session_id]
        for sid in to_evict:
            await self._evict_single_session(sid, reason=reason)

    async def _evict_single_session(
        self, session_id: str, reason: str = "Session closed"
    ) -> None:
        parent_id = self.child_to_parent.pop(session_id, None)
        if parent_id and parent_id in self.sessions:
            parent_state = self.sessions[parent_id]
            if session_id in parent_state.child_session_ids:
                parent_state.child_session_ids.remove(session_id)
            parent_state.latest_subagent_updates.pop(session_id, None)
        self._clear_session_permissions(session_id)
        session = self.sessions.pop(session_id, None)
        if session is None:
            return
        session.clients.clear()
        session.loading_clients.clear()
        session.loading_replay = None
        if session.active_turn is not None:
            turn = session.active_turn
            session.active_turn = None
            for _, task in list(turn.delayed_cancels.values()):
                task.cancel()
            turn.delayed_cancels.clear()
            turn.pending_permissions.clear()
            waiters = list(turn.load_waiters)
            turn.load_waiters.clear()
            for w_client, w_id in waiters:
                await self._send_to_client(
                    w_client,
                    {
                        "jsonrpc": "2.0",
                        "id": w_id,
                        "error": {"code": -32000, "message": reason},
                    },
                )
        while session.queued_prompts:
            q_client, q_cid, _ = session.queued_prompts.popleft()
            await self._send_to_client(
                q_client,
                {
                    "jsonrpc": "2.0",
                    "id": q_cid,
                    "error": {"code": -32000, "message": reason},
                },
            )

    def _get_or_create_session(self, session_id: str) -> SessionState:
        state = self.sessions.get(session_id)
        if state is None:
            state = SessionState(session_id=session_id)
            self.sessions[session_id] = state
        return state

    def _infer_session_id(self, params: dict[str, Any]) -> str | None:
        sid = params.get("sessionId")
        if isinstance(sid, str) and sid:
            return sid
        active = [s.session_id for s in self.sessions.values() if s.active_turn is not None]
        if len(active) == 1:
            return active[0]
        loading = [
            s.session_id for s in self.sessions.values() if s.loading_replay is not None
        ]
        if len(loading) == 1:
            return loading[0]
        return None

    async def handle_client_line(
        self, client: ClientConnection, raw_line: bytes
    ) -> None:
        try:
            msg = json.loads(raw_line.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            log_daemon(f"Ignoring invalid JSON from client: {exc}")
            return
        if not isinstance(msg, dict):
            return

        method = msg.get("method")
        rpc_id = msg.get("id")
        has_id = rpc_id is not None

        if isinstance(method, str) and has_id:
            params = msg.get("params")
            if not isinstance(params, dict):
                params = {}
            await self._handle_client_request(client, rpc_id, method, params, msg)
        elif isinstance(method, str) and not has_id:
            await self._handle_client_notification(method, msg)
        elif method is None and has_id:
            await self._handle_client_response(client, rpc_id, msg)

    async def _handle_client_request(
        self,
        client: ClientConnection,
        client_id: Any,
        method: str,
        params: dict[str, Any],
        raw_msg: dict[str, Any],
    ) -> None:
        if method == "initialize":
            if isinstance(params.get("clientCapabilities"), dict):
                self.negotiated_client_capabilities = deep_copy_json(
                    params["clientCapabilities"]
                )
            if self.init_result is not None:
                await self._send_to_client(
                    client,
                    {
                        "jsonrpc": "2.0",
                        "id": client_id,
                        "result": self.init_result,
                    },
                )
                return
            if self.init_in_flight:
                self.init_waiters.append((client, client_id))
                return
            self.init_in_flight = True
            await self._forward_client_request(client, client_id, method, params, raw_msg)
            return

        if method == "session/load":
            session_id = params.get("sessionId")
            if isinstance(session_id, str) and session_id:
                self.recently_closed_sessions.pop(session_id, None)
                existing = self.sessions.get(session_id)
                if existing is not None and existing.active_turn is not None:
                    await self._replay_active_session_load(client, client_id, existing)
                    return
                session = self._get_or_create_session(session_id)
                session.clients.add(client)
                session.loading_clients.add(client)
                if session.loading_replay is None:
                    session.loading_replay = []
            await self._forward_client_request(
                client,
                client_id,
                method,
                params,
                raw_msg,
                session_id=session_id if isinstance(session_id, str) else None,
            )
            return

        if method == "session/close":
            session_id = params.get("sessionId")
            close_sid = session_id.strip() if isinstance(session_id, str) else ""
            if close_sid:
                self._mark_session_closed(close_sid)
                await self._evict_session(close_sid)
                self._register_close_future(close_sid)
            sent = await self._forward_client_request(
                client,
                client_id,
                method,
                params,
                raw_msg,
                session_id=close_sid or None,
            )
            if not sent and close_sid:
                self._resolve_close_futures(close_sid)
            return

        if method == "session/delete":
            raw_sid = params.get("sessionId")
            if self.cli_delete_enabled:
                sid = raw_sid.strip() if isinstance(raw_sid, str) else ""
                if not sid or has_control_chars(sid):
                    await self._send_to_client(
                        client,
                        {
                            "jsonrpc": "2.0",
                            "id": client_id,
                            "error": {"code": -32602, "message": "Invalid sessionId"},
                        },
                    )
                    return
                task = asyncio.create_task(
                    self._handle_cli_delete_session(client, client_id, sid)
                )
                self.delete_tasks.add(task)
                task.add_done_callback(self.delete_tasks.discard)
                return
            await self._forward_client_request(
                client,
                client_id,
                method,
                params,
                raw_msg,
                session_id=raw_sid.strip()
                if isinstance(raw_sid, str) and raw_sid.strip()
                else None,
            )
            return

        if method == "session/prompt":
            session_id = params.get("sessionId")
            if not isinstance(session_id, str) or not session_id:
                await self._forward_client_request(
                    client, client_id, method, params, raw_msg
                )
                return
            self.recently_closed_sessions.pop(session_id, None)
            session = self._get_or_create_session(session_id)
            session.clients.add(client)
            if session.active_turn is not None:
                session.queued_prompts.append((client, client_id, params))
                return
            await self._start_prompt_turn(client, client_id, session, params)
            return

        session_id = params.get("sessionId")
        await self._forward_client_request(
            client,
            client_id,
            method,
            params,
            raw_msg,
            session_id=session_id if isinstance(session_id, str) else None,
        )

    async def _start_prompt_turn(
        self,
        client: ClientConnection | None,
        client_id: Any,
        session: SessionState,
        params: dict[str, Any],
    ) -> None:
        upstream_id = self.next_upstream_id
        self.next_upstream_id += 1
        prompt_text = extract_prompt_text(params.get("prompt"))
        session.active_turn = ActiveTurn(
            upstream_id=upstream_id,
            prompt_text=prompt_text,
            started_at=time.time(),
        )
        self.pending_upstream[upstream_id] = PendingUpstream(
            client=client,
            client_id=client_id,
            method="session/prompt",
            session_id=session.session_id,
            params=params,
        )
        payload = {
            "jsonrpc": "2.0",
            "id": upstream_id,
            "method": "session/prompt",
            "params": params,
        }
        if not await self._send_upstream(payload):
            self.pending_upstream.pop(upstream_id, None)
            session.active_turn = None
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "error": {"code": -32000, "message": "Upstream agy process closed"},
                },
            )
            return False
        return True

    async def _handle_cli_delete_session(
        self, client: ClientConnection, client_id: Any, sid: str
    ) -> None:
        if sid in self.sessions:
            self._mark_session_closed(sid)
            await self._evict_session(sid, reason="Session deleted")
            if self.supports_upstream_close and self.alive:
                upstream_id = self.next_upstream_id
                self.next_upstream_id += 1
                fut = self._register_close_future(sid)
                self.pending_upstream[upstream_id] = PendingUpstream(
                    client=None,
                    client_id=None,
                    method="session/close",
                    session_id=sid,
                    params={"sessionId": sid},
                )
                payload = {
                    "jsonrpc": "2.0",
                    "id": upstream_id,
                    "method": "session/close",
                    "params": {"sessionId": sid},
                }
                if await self._send_upstream(payload):
                    try:
                        await asyncio.wait_for(
                            asyncio.shield(fut),
                            timeout=CLOSE_BEFORE_DELETE_TIMEOUT_SECONDS,
                        )
                    except asyncio.TimeoutError:
                        pass
                else:
                    self.pending_upstream.pop(upstream_id, None)
                    self._resolve_close_futures(sid)
        elif sid in self.pending_close_futures:
            futs = self.pending_close_futures.get(sid)
            if futs:
                try:
                    await asyncio.wait_for(
                        asyncio.shield(futs[-1]),
                        timeout=CLOSE_BEFORE_DELETE_TIMEOUT_SECONDS,
                    )
                except asyncio.TimeoutError:
                    pass

        proc: asyncio.subprocess.Process | None = None
        try:
            proc = await asyncio.create_subprocess_exec(
                self.agy_cmd,
                "conversations",
                "clean",
                "-y",
                "--",
                sid,
                cwd=self.cwd if os.path.isdir(self.cwd) else None,
                stdin=asyncio.subprocess.DEVNULL,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stdout_bytes, stderr_bytes = await asyncio.wait_for(
                proc.communicate(), timeout=DELETE_TIMEOUT_SECONDS
            )
        except asyncio.CancelledError:
            if proc is not None and proc.returncode is None:
                try:
                    proc.kill()
                    await proc.wait()
                except ProcessLookupError:
                    pass
            raise
        except asyncio.TimeoutError:
            if proc is not None and proc.returncode is None:
                try:
                    proc.kill()
                    await proc.wait()
                except ProcessLookupError:
                    pass
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "error": {
                        "code": -32000,
                        "message": "Timed out deleting Antigravity session",
                    },
                },
            )
            return
        except OSError as exc:
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "error": {
                        "code": -32000,
                        "message": f"Failed to run Antigravity session cleanup: {exc}",
                    },
                },
            )
            return

        stderr_text = stderr_bytes.decode("utf-8", errors="replace").strip()
        stdout_text = stdout_bytes.decode("utf-8", errors="replace").strip()
        if stderr_text and stdout_text:
            combined = f"{stderr_text}\n{stdout_text}"
        else:
            combined = stderr_text or stdout_text

        if proc.returncode == 0 or _is_agy_conversation_not_found(combined):
            self.deleted_session_ids.add(sid)
            self._mark_session_closed(sid)
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "result": {},
                },
            )
        else:
            detail = combined or f"exit status {proc.returncode}"
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "error": {
                        "code": -32000,
                        "message": f"Failed to delete Antigravity session: {detail}",
                    },
                },
            )

    async def _forward_client_request(
        self,
        client: ClientConnection,
        client_id: Any,
        method: str,
        params: dict[str, Any],
        raw_msg: dict[str, Any],
        session_id: str | None = None,
    ) -> bool:
        upstream_id = self.next_upstream_id
        self.next_upstream_id += 1
        self.pending_upstream[upstream_id] = PendingUpstream(
            client=client,
            client_id=client_id,
            method=method,
            session_id=session_id,
            params=params,
        )
        forwarded = dict(raw_msg)
        forwarded["id"] = upstream_id
        if not await self._send_upstream(forwarded):
            self.pending_upstream.pop(upstream_id, None)
            if method == "initialize":
                self.init_in_flight = False
                waiters = list(self.init_waiters)
                self.init_waiters.clear()
                for w_client, w_id in waiters:
                    await self._send_to_client(
                        w_client,
                        {
                            "jsonrpc": "2.0",
                            "id": w_id,
                            "error": {
                                "code": -32000,
                                "message": "Upstream agy process closed",
                            },
                        },
                    )
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "error": {"code": -32000, "message": "Upstream agy process closed"},
                },
            )
            return False
        return True

    async def _replay_active_session_load(
        self,
        client: ClientConnection,
        client_id: Any,
        session: SessionState,
    ) -> None:
        turn = session.active_turn
        assert turn is not None
        completed_snapshot = list(session.completed_updates)
        log_daemon(
            f"Replaying active turn for session={session.session_id} "
            f"(completed={len(completed_snapshot)}, live_updates={len(turn.updates)}, "
            f"pending_perms={len(turn.pending_permissions)})"
        )
        for item in completed_snapshot:
            await self._send_to_client(client, item)
        if turn.prompt_text:
            await self._send_to_client(
                client, make_user_chunk_notification(session.session_id, turn.prompt_text)
            )
        cmds_update = session.available_commands_update or self.worker_available_commands
        if cmds_update is not None:
            await self._send_to_client(client, cmds_update)

        sent = 0
        while sent < len(turn.updates):
            chunk = turn.updates[sent:]
            sent += len(chunk)
            for item in chunk:
                await self._send_to_client(client, item)

        if client not in self.clients or client.closed:
            return

        if session.active_turn is not turn:
            # The turn completed while replaying initial history; deliver the final
            # load response immediately so the client lands cleanly in Idle.
            session.clients.add(client)
            await self._send_to_client(
                client,
                {
                    "jsonrpc": "2.0",
                    "id": client_id,
                    "result": session.last_session_result,
                },
            )
            if session.latest_plan_update is not None:
                await self._send_to_client(client, session.latest_plan_update)
            return

        # Subscribe immediately and defer the `session/load` JSON-RPC response until the
        # active turn finishes so Stroll keeps live updates inside `replay_buffer` and
        # transitions cleanly to `Idle` on completion without getting stuck in `Streaming`.
        session.clients.add(client)
        for sub_update in session.latest_subagent_updates.values():
            await self._send_to_client(client, sub_update)
        for desc_id in self._collect_descendants(session.session_id):
            desc = self.sessions.get(desc_id)
            if desc is None:
                continue
            for item in list(desc.completed_updates):
                await self._send_to_client(client, item)
            if desc.active_turn is not None:
                for item in list(desc.active_turn.updates):
                    await self._send_to_client(client, item)
            for sub_update in desc.latest_subagent_updates.values():
                await self._send_to_client(client, sub_update)
            if desc.latest_plan_update is not None:
                await self._send_to_client(client, desc.latest_plan_update)

        turn.load_waiters.append((client, client_id))
        perms_snapshot = list(session.pending_permissions.items())
        for key, perm in turn.pending_permissions.items():
            if all(k != key for k, _ in perms_snapshot):
                perms_snapshot.append((key, perm))
        for desc_id in self._collect_descendants(session.session_id):
            desc = self.sessions.get(desc_id)
            if desc is not None:
                perms_snapshot.extend(desc.pending_permissions.items())
        for key, perm in perms_snapshot:
            if key in self.pending_permissions:
                await self._send_to_client(client, perm)

    async def _handle_client_notification(
        self, method: str, raw_msg: dict[str, Any]
    ) -> None:
        if method == "session/cancel":
            params = raw_msg.get("params")
            if isinstance(params, dict):
                sid = params.get("sessionId")
                if isinstance(sid, str) and sid in self.child_to_parent:
                    self._clear_session_permissions(sid)
        await self._send_upstream(raw_msg)

    async def _handle_client_response(
        self, client: ClientConnection, rpc_id: Any, msg: dict[str, Any]
    ) -> None:
        key = rpc_key(rpc_id)
        entry = self.pending_permissions.get(key)
        if entry is None:
            if key in self.recently_answered_permissions:
                return
            await self._send_upstream(msg)
            return

        session_id, _ = entry
        session = self.sessions.get(session_id) if session_id else None
        result = msg.get("result")
        is_cancelled = (
            isinstance(result, dict)
            and isinstance(result.get("outcome"), dict)
            and result["outcome"].get("outcome") == "cancelled"
        )

        has_session_perm = session is not None and (
            key in session.pending_permissions
            or (
                session.active_turn is not None
                and key in session.active_turn.pending_permissions
            )
        )
        if is_cancelled and has_session_perm:
            assert session is not None
            # Stroll cancels pending permissions on graceful shutdown right before closing stdin.
            # Delay forwarding briefly; if this client disconnects first, keep the prompt alive.
            turn = session.active_turn
            existing = session.delayed_cancels.pop(key, None)
            if existing is not None:
                existing[1].cancel()

            async def send_delayed_cancel() -> None:
                try:
                    await asyncio.sleep(SHUTDOWN_CANCEL_GRACE_SECONDS)
                except asyncio.CancelledError:
                    return
                if client not in self.clients or client.closed:
                    return
                session.delayed_cancels.pop(key, None)
                session.pending_permissions.pop(key, None)
                if turn is not None:
                    turn.delayed_cancels.pop(key, None)
                    turn.pending_permissions.pop(key, None)
                self.pending_permissions.pop(key, None)
                self.recently_answered_permissions.append(key)
                await self._send_upstream(msg)

            task = asyncio.create_task(send_delayed_cancel())
            session.delayed_cancels[key] = (client, task)
            return

        if session is not None:
            delayed = session.delayed_cancels.pop(key, None)
            if delayed is not None:
                delayed[1].cancel()
            session.pending_permissions.pop(key, None)
            if session.active_turn is not None:
                turn_delayed = session.active_turn.delayed_cancels.pop(key, None)
                if turn_delayed is not None:
                    turn_delayed[1].cancel()
                session.active_turn.pending_permissions.pop(key, None)
        self.pending_permissions.pop(key, None)
        self.recently_answered_permissions.append(key)
        await self._send_upstream(msg)

    async def _read_stdout(self) -> None:
        assert self.proc is not None and self.proc.stdout is not None
        while True:
            try:
                raw_line = await self.proc.stdout.readline()
            except ValueError as exc:
                log_daemon(f"Oversized stdout line from worker {self.cwd!r}: {exc}")
                continue
            if not raw_line:
                break
            line = raw_line.rstrip(b"\r\n")
            if not line:
                continue
            try:
                msg = json.loads(line.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                log_daemon(f"Invalid JSON from worker {self.cwd!r}: {exc}")
                continue
            if not isinstance(msg, dict):
                continue
            await self._handle_upstream_message(msg)

    async def _read_stderr(self) -> None:
        assert self.proc is not None and self.proc.stderr is not None
        while True:
            chunk = await self.proc.stderr.read(4096)
            if not chunk:
                break
            self.stderr_tail.extend(chunk)
            if len(self.stderr_tail) > STDERR_TAIL_BYTES:
                del self.stderr_tail[: len(self.stderr_tail) - STDERR_TAIL_BYTES]

    async def _wait_exit(self) -> None:
        assert self.proc is not None
        code = await self.proc.wait()
        self.exited = True
        self._resolve_all_close_futures()
        tail = self.stderr_tail.decode("utf-8", errors="replace").strip()
        log_daemon(f"Worker for cwd={self.cwd!r} exited with code={code}")
        detail = f"agy acp exited with status {code}"
        if tail:
            detail = f"{detail}: {tail}"

        pending = list(self.pending_upstream.values())
        self.pending_upstream.clear()
        for item in pending:
            if item.client is not None:
                await self._send_to_client(
                    item.client,
                    {
                        "jsonrpc": "2.0",
                        "id": item.client_id,
                        "error": {"code": -32000, "message": detail},
                    },
                )
        for w_client, w_id in self.init_waiters:
            await self._send_to_client(
                w_client,
                {
                    "jsonrpc": "2.0",
                    "id": w_id,
                    "error": {"code": -32000, "message": detail},
                },
            )
        self.init_waiters.clear()
        for session in self.sessions.values():
            session.clients.clear()
            session.loading_clients.clear()
            if session.active_turn is not None:
                for w_client, w_id in list(session.active_turn.load_waiters):
                    await self._send_to_client(
                        w_client,
                        {
                            "jsonrpc": "2.0",
                            "id": w_id,
                            "error": {"code": -32000, "message": detail},
                        },
                    )
                session.active_turn.load_waiters.clear()
        for client in list(self.clients):
            await client.close()
        self.clients.clear()
        await self.on_exit(self)

    async def _handle_upstream_message(self, msg: dict[str, Any]) -> None:
        method = msg.get("method")
        rpc_id = msg.get("id")
        has_id = rpc_id is not None

        if isinstance(method, str) and has_id:
            await self._handle_upstream_request(method, rpc_id, msg)
        elif isinstance(method, str) and not has_id:
            await self._handle_upstream_notification(method, msg)
        elif method is None and has_id:
            await self._handle_upstream_response(rpc_id, msg)

    async def _handle_upstream_request(
        self, method: str, rpc_id: Any, msg: dict[str, Any]
    ) -> None:
        params = msg.get("params")
        if not isinstance(params, dict):
            params = {}
        session_id = self._infer_session_id(params)
        if method == "session/request_permission":
            key = rpc_key(rpc_id)
            self.pending_permissions[key] = (session_id, msg)
            if session_id is not None:
                if session_id in self.recently_closed_sessions:
                    return
                session = self._get_or_create_session(session_id)
                session.pending_permissions[key] = msg
                if session.active_turn is not None:
                    session.active_turn.pending_permissions[key] = msg
                targets = self._target_clients_for_session(session_id)
                await self._send_to_clients(targets, msg)
            else:
                await self._send_to_clients(self.clients, msg)
            return

        if session_id is not None:
            targets = self._target_clients_for_session(session_id)
            if targets:
                await self._send_to_client(next(iter(targets)), msg)
                return
        if self.clients:
            await self._send_to_client(next(iter(self.clients)), msg)

    async def _handle_upstream_notification(
        self, method: str, msg: dict[str, Any]
    ) -> None:
        if method == "session/update":
            params = msg.get("params")
            if isinstance(params, dict):
                session_id = self._infer_session_id(params)
                update = params.get("update")
                if not isinstance(update, dict):
                    update = params
                kind = update.get("sessionUpdate")
                if kind == "available_commands_update" and (
                    session_id is None or session_id not in self.child_to_parent
                ):
                    self.worker_available_commands = msg
                if session_id is not None:
                    if session_id in self.recently_closed_sessions:
                        return
                    session = self._get_or_create_session(session_id)
                    if kind == "subagent_update":
                        child_sid = update.get("sessionId")
                        if isinstance(child_sid, str) and child_sid:
                            self.child_to_parent[child_sid] = session_id
                            child_session = self._get_or_create_session(child_sid)
                            child_session.parent_session_id = session_id
                            if child_sid not in session.child_session_ids:
                                session.child_session_ids.append(child_sid)
                            session.latest_subagent_updates[child_sid] = msg
                            child_state = update.get("state")
                            if (
                                isinstance(child_state, dict)
                                and child_state.get("state") == "idle"
                            ):
                                self._clear_session_permissions(child_sid)
                    elif kind == "available_commands_update":
                        session.available_commands_update = msg
                    elif kind == "plan":
                        session.latest_plan_update = msg
                    elif kind in ("config_option_update", "config_options_update"):
                        options = update.get("configOptions")
                        if options is not None:
                            _sync_session_config_state(session, options)
                    elif kind == "current_mode_update":
                        mode_id = update.get("currentModeId") or update.get("modeId")
                        if isinstance(mode_id, str) and mode_id:
                            _sync_session_mode_state(session, mode_id)
                    if session.loading_replay is not None:
                        if kind not in (
                            "config_option_update",
                            "config_options_update",
                            "current_mode_update",
                        ):
                            session.loading_replay.append(msg)
                        targets = session.loading_clients or session.clients
                        await self._send_to_clients(targets, msg)
                        return
                    ancestor_loading = self._ancestor_loading_session(session_id)
                    if ancestor_loading is not None:
                        if kind not in (
                            "available_commands_update",
                            "plan",
                            "config_option_update",
                            "config_options_update",
                            "current_mode_update",
                        ):
                            session.append_completed([msg])
                        targets = (
                            ancestor_loading.loading_clients
                            or self._target_clients_for_session(session_id)
                        )
                        await self._send_to_clients(targets, msg)
                        return
                    if session.active_turn is not None:
                        if kind not in (
                            "available_commands_update",
                            "plan",
                            "config_option_update",
                            "config_options_update",
                            "current_mode_update",
                        ):
                            session.active_turn.updates.append(msg)
                    elif kind not in (
                        "available_commands_update",
                        "plan",
                        "config_option_update",
                        "config_options_update",
                        "current_mode_update",
                    ) and (
                        session_id in self.child_to_parent
                        or kind
                        in (
                            "subagent_update",
                            "session_message",
                            "session_message_chunk",
                            "agent_message_chunk",
                            "agent_thought_chunk",
                            "tool_call",
                            "tool_call_update",
                        )
                    ):
                        session.append_completed([msg])
                    targets = self._target_clients_for_session(session_id)
                    await self._send_to_clients(targets, msg)
                    return
        await self._send_to_clients(self.clients, msg)

    async def _handle_upstream_response(
        self, rpc_id: Any, msg: dict[str, Any]
    ) -> None:
        if not isinstance(rpc_id, int):
            await self._send_to_clients(self.clients, msg)
            return
        pending = self.pending_upstream.pop(rpc_id, None)
        if pending is None:
            return

        error = msg.get("error")
        result = msg.get("result")

        if pending.method == "initialize":
            self.init_in_flight = False
            if error is None and isinstance(result, dict):
                init_result = deep_copy_json(result)
                self.supports_upstream_close = _supports_upstream_session_close(
                    init_result
                )
                if (
                    not _has_native_session_delete(init_result)
                    and _is_antigravity_init(init_result)
                    and not _has_custom_agy_dir_flag(self.agy_args)
                ):
                    self.cli_delete_enabled = True
                    agent_caps = init_result.get("agentCapabilities")
                    if not isinstance(agent_caps, dict):
                        agent_caps = {}
                        init_result["agentCapabilities"] = agent_caps
                    sc = agent_caps.get("sessionCapabilities")
                    if not isinstance(sc, dict):
                        sc = {}
                        agent_caps["sessionCapabilities"] = sc
                    sc["delete"] = {}
                    sc_snake = agent_caps.get("session_capabilities")
                    if isinstance(sc_snake, dict):
                        sc_snake["delete"] = {}
                self.init_result = init_result
            waiters = list(self.init_waiters)
            self.init_waiters.clear()
            if pending.client is not None:
                resp = dict(msg)
                resp["id"] = pending.client_id
                if error is None and self.init_result is not None:
                    resp["result"] = self.init_result
                await self._send_to_client(pending.client, resp)
            for w_client, w_id in waiters:
                resp = dict(msg)
                resp["id"] = w_id
                if error is None and self.init_result is not None:
                    resp["result"] = self.init_result
                await self._send_to_client(w_client, resp)
            return

        if pending.method == "session/new" and error is None and isinstance(result, dict):
            sid = result.get("sessionId")
            if isinstance(sid, str) and sid:
                self.recently_closed_sessions.pop(sid, None)
                session = self._get_or_create_session(sid)
                session.last_session_result = deep_copy_json(result)
                session.completed_updates.clear()
                session.latest_plan_update = None
                if pending.client is not None and pending.client in self.clients:
                    session.clients.add(pending.client)
                if pending.client is not None:
                    resp = dict(msg)
                    resp["id"] = pending.client_id
                    await self._send_to_client(pending.client, resp)
                    if session.available_commands_update is not None:
                        await self._send_to_client(
                            pending.client, session.available_commands_update
                        )
                return

        elif (
            pending.method == "session/fork"
            and error is None
            and isinstance(result, dict)
        ):
            sid = result.get("sessionId")
            if isinstance(sid, str) and sid:
                self.recently_closed_sessions.pop(sid, None)
                session = self._get_or_create_session(sid)
                session.last_session_result = deep_copy_json(result)
                if pending.client is not None and pending.client in self.clients:
                    session.clients.add(pending.client)

        elif (
            pending.method == "session/resume"
            and error is None
            and isinstance(result, dict)
        ):
            sid = result.get("sessionId")
            if not isinstance(sid, str) or not sid:
                sid = pending.session_id
            if isinstance(sid, str) and sid:
                self.recently_closed_sessions.pop(sid, None)
                session = self._get_or_create_session(sid)
                session.last_session_result = deep_copy_json(result)
                if pending.client is not None and pending.client in self.clients:
                    session.clients.add(pending.client)

        elif pending.method == "session/close":
            if pending.session_id:
                await self._evict_session(pending.session_id)
                self._resolve_close_futures(pending.session_id)

        elif pending.method == "session/delete":
            if error is None and pending.session_id:
                self._mark_session_closed(pending.session_id)
                await self._evict_session(pending.session_id, reason="Session deleted")

        elif (
            pending.method == "session/list"
            and error is None
            and isinstance(result, dict)
            and self.deleted_session_ids
        ):
            sessions = result.get("sessions")
            if isinstance(sessions, list):
                filtered_result = dict(result)
                filtered_result["sessions"] = [
                    entry
                    for entry in sessions
                    if not (
                        isinstance(entry, dict)
                        and entry.get("sessionId") in self.deleted_session_ids
                    )
                ]
                if pending.client is not None:
                    resp = dict(msg)
                    resp["id"] = pending.client_id
                    resp["result"] = filtered_result
                    await self._send_to_client(pending.client, resp)
                return

        elif pending.method == "session/load":
            sid = None
            if isinstance(result, dict):
                raw_sid = result.get("sessionId")
                if isinstance(raw_sid, str) and raw_sid:
                    sid = raw_sid
            if sid is None:
                sid = pending.session_id
            if sid is not None and sid in self.sessions:
                session = self.sessions[sid]
                replay = session.loading_replay
                session.loading_replay = None
                if pending.client is not None:
                    session.loading_clients.discard(pending.client)
                if error is None and isinstance(result, dict):
                    session.last_session_result = deep_copy_json(result)
                    if replay is not None:
                        session.completed_updates = replay[-MAX_COMPLETED_UPDATES:]
                    if pending.client is not None and pending.client in self.clients:
                        session.clients.add(pending.client)
                elif error is not None:
                    if pending.client is not None:
                        session.clients.discard(pending.client)
                    if (
                        not session.last_session_result
                        and not session.completed_updates
                        and session.active_turn is None
                        and not session.clients
                        and not session.loading_clients
                    ):
                        self.sessions.pop(sid, None)

        elif pending.method == "session/prompt":
            sid = pending.session_id
            session = self.sessions.get(sid) if sid else None
            load_waiters: list[tuple[ClientConnection, Any]] = []
            if session is not None and session.active_turn is not None:
                turn = session.active_turn
                session.active_turn = None
                for key, (_, task) in list(turn.delayed_cancels.items()):
                    task.cancel()
                    self.pending_permissions.pop(key, None)
                turn.delayed_cancels.clear()
                for key in list(turn.pending_permissions.keys()):
                    self.pending_permissions.pop(key, None)
                turn.pending_permissions.clear()
                load_waiters = list(turn.load_waiters)
                turn.load_waiters.clear()

                archived: list[dict[str, Any]] = []
                if turn.prompt_text:
                    archived.append(
                        make_user_chunk_notification(session.session_id, turn.prompt_text)
                    )
                archived.extend(turn.updates)
                session.append_completed(archived)

            if pending.client is not None:
                resp = dict(msg)
                resp["id"] = pending.client_id
                await self._send_to_client(pending.client, resp)

            if session is not None and load_waiters:
                for w_client, w_id in load_waiters:
                    await self._send_to_client(
                        w_client,
                        {
                            "jsonrpc": "2.0",
                            "id": w_id,
                            "result": session.last_session_result,
                        },
                    )
                    if session.latest_plan_update is not None:
                        await self._send_to_client(w_client, session.latest_plan_update)

            if session is not None and session.queued_prompts:
                next_client, next_cid, next_params = session.queued_prompts.popleft()
                await self._start_prompt_turn(next_client, next_cid, session, next_params)
            return

        elif (
            pending.method
            in ("session/set_model", "session/set_mode", "session/set_config_option")
            and error is None
            and isinstance(result, dict)
            and pending.session_id
            and pending.session_id in self.sessions
        ):
            session = self.sessions[pending.session_id]
            if "configOptions" in result:
                _sync_session_config_state(session, result["configOptions"])
            elif pending.method == "session/set_model":
                model_id = pending.params.get("modelId")
                models = session.last_session_result.get("models")
                if isinstance(model_id, str) and isinstance(models, dict):
                    models["currentModelId"] = model_id
            elif pending.method == "session/set_mode":
                mode_id = pending.params.get("modeId")
                if isinstance(mode_id, str) and mode_id:
                    _sync_session_mode_state(session, mode_id)

        if pending.client is not None:
            resp = dict(msg)
            resp["id"] = pending.client_id
            await self._send_to_client(pending.client, resp)

    def status_dict(self) -> dict[str, Any]:
        sessions_info = []
        for sid, s in sorted(self.sessions.items()):
            turn = s.active_turn
            sessions_info.append(
                {
                    "session_id": sid,
                    "in_flight": turn is not None,
                    "turn_elapsed_secs": round(time.time() - turn.started_at, 1)
                    if turn is not None
                    else None,
                    "turn_updates": len(turn.updates) if turn is not None else 0,
                    "pending_permissions": len(s.pending_permissions),
                    "completed_updates": len(s.completed_updates),
                    "queued_prompts": len(s.queued_prompts),
                    "parent_session_id": s.parent_session_id,
                    "child_session_ids": list(s.child_session_ids),
                }
            )
        client_pids = sorted(c.peer_pid for c in self.clients if c.peer_pid is not None)
        return {
            "cwd": self.cwd,
            "pid": self.proc.pid if self.proc else None,
            "alive": self.alive,
            "initialized": self.init_result is not None,
            "attached_client_pid": client_pids[0] if client_pids else None,
            "attached_client_pids": client_pids,
            "client_count": len(self.clients),
            "sessions": sessions_info,
        }


class ProxyDaemon:
    def __init__(
        self,
        socket_path: Path,
        agy_cmd: str,
        agy_args: list[str],
    ) -> None:
        self.socket_path = socket_path
        self.agy_cmd = agy_cmd
        self.agy_args = agy_args
        self.workers: dict[str, AcpWorker] = {}
        self.worker_locks: dict[str, asyncio.Lock] = {}
        self.server: asyncio.AbstractServer | None = None
        self.stop_event = asyncio.Event()
        self.started_at = time.time()

    async def _ensure_socket_ready(self) -> None:
        self.socket_path.parent.mkdir(parents=True, exist_ok=True)
        if self.socket_path.exists():
            try:
                _, writer = await asyncio.wait_for(
                    asyncio.open_unix_connection(str(self.socket_path)), timeout=0.5
                )
                writer.close()
                await writer.wait_closed()
                raise RuntimeError(
                    f"Another daemon is already listening on {self.socket_path}"
                )
            except (ConnectionRefusedError, FileNotFoundError, asyncio.TimeoutError, OSError):
                try:
                    self.socket_path.unlink()
                except FileNotFoundError:
                    pass

    async def _on_worker_exit(self, worker: AcpWorker) -> None:
        if self.workers.get(worker.cwd) is worker:
            del self.workers[worker.cwd]

    async def _get_or_start_worker(self, cwd: str) -> AcpWorker:
        lock = self.worker_locks.setdefault(cwd, asyncio.Lock())
        async with lock:
            existing = self.workers.get(cwd)
            if existing is not None and existing.alive:
                return existing
            worker = AcpWorker(
                cwd=cwd,
                agy_cmd=self.agy_cmd,
                agy_args=self.agy_args,
                on_exit=self._on_worker_exit,
            )
            await worker.start()
            self.workers[cwd] = worker
            return worker

    async def handle_connection(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        conn = ClientConnection(reader, writer)
        attached_worker: AcpWorker | None = None
        try:
            try:
                first_line = await asyncio.wait_for(reader.readline(), timeout=5.0)
            except (asyncio.TimeoutError, ValueError):
                await conn.close()
                return
            if not first_line:
                await conn.close()
                return
            try:
                ctrl = json.loads(first_line.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                await conn.send_obj({"type": "error", "message": "Invalid control JSON"})
                await conn.close()
                return
            if not isinstance(ctrl, dict):
                await conn.send_obj({"type": "error", "message": "Expected JSON object"})
                await conn.close()
                return

            msg_type = ctrl.get("type")
            if msg_type == "status":
                await conn.send_obj(self.status_payload())
                await conn.close()
                return

            if msg_type == "stop":
                await conn.send_obj({"type": "stopping", "pid": os.getpid()})
                await conn.close()
                self.stop_event.set()
                return

            if msg_type != "attach":
                await conn.send_obj(
                    {"type": "error", "message": f"Unknown control type: {msg_type!r}"}
                )
                await conn.close()
                return

            raw_cwd = ctrl.get("cwd") or os.getcwd()
            cwd = os.path.realpath(str(raw_cwd))
            peer_pid = ctrl.get("pid")
            conn.peer_pid = peer_pid if isinstance(peer_pid, int) else None

            if not os.path.isdir(cwd):
                await conn.send_obj(
                    {"type": "error", "message": f"Working directory does not exist: {cwd}"}
                )
                await conn.close()
                return

            try:
                attached_worker = await self._get_or_start_worker(cwd)
            except OSError as exc:
                log_daemon(f"Failed to start {self.agy_cmd} for cwd={cwd!r}: {exc}")
                hint = ""
                requested_cmd = ctrl.get("agy_cmd")
                if isinstance(requested_cmd, str) and requested_cmd and requested_cmd != self.agy_cmd:
                    hint = (
                        f" (running daemon pid={os.getpid()} uses --agy-cmd {self.agy_cmd!r}; "
                        f"run 'agy-acp-proxy.py stop' to restart it)"
                    )
                await conn.send_obj(
                    {
                        "type": "error",
                        "message": f"Failed to start {self.agy_cmd}: {exc}{hint}",
                    }
                )
                await conn.close()
                return

            await attached_worker.attach_client(conn)
            await conn.send_obj(
                {
                    "type": "attached",
                    "cwd": cwd,
                    "daemon_pid": os.getpid(),
                    "worker_pid": attached_worker.proc.pid if attached_worker.proc else None,
                }
            )

            while True:
                try:
                    raw_line = await reader.readline()
                except ValueError as exc:
                    log_daemon(f"Oversized client line for cwd={cwd!r}: {exc}")
                    break
                if not raw_line:
                    break
                stripped = raw_line.rstrip(b"\r\n")
                if not stripped:
                    continue
                if not attached_worker.alive:
                    break
                await attached_worker.handle_client_line(conn, stripped)

        except (ConnectionResetError, BrokenPipeError, OSError):
            pass
        finally:
            if attached_worker is not None:
                await attached_worker.detach_client(conn)
            await conn.close()

    def status_payload(self) -> dict[str, Any]:
        return {
            "type": "status",
            "daemon_pid": os.getpid(),
            "socket": str(self.socket_path),
            "uptime_secs": round(time.time() - self.started_at, 1),
            "agy_cmd": self.agy_cmd,
            "agy_args": self.agy_args,
            "workers": [
                w.status_dict() for _, w in sorted(self.workers.items())
            ],
        }

    async def run(self) -> int:
        try:
            await self._ensure_socket_ready()
        except RuntimeError as exc:
            sys.stderr.write(f"Error: {exc}\n")
            return 1

        self.server = await asyncio.start_unix_server(
            self.handle_connection,
            path=str(self.socket_path),
            limit=MAX_LINE_BYTES,
        )
        os.chmod(self.socket_path, 0o600)
        log_daemon(f"Daemon listening on {self.socket_path} (pid={os.getpid()})")

        loop = asyncio.get_running_loop()
        for sig in (signal.SIGINT, signal.SIGTERM):
            try:
                loop.add_signal_handler(sig, self.stop_event.set)
            except NotImplementedError:
                pass

        try:
            await self.stop_event.wait()
        finally:
            log_daemon("Daemon shutting down...")
            if self.server is not None:
                self.server.close()
            for worker in list(self.workers.values()):
                await worker.shutdown()
            self.workers.clear()
            if self.server is not None:
                try:
                    await asyncio.wait_for(self.server.wait_closed(), timeout=1.0)
                except asyncio.TimeoutError:
                    pass
            try:
                if self.socket_path.exists():
                    self.socket_path.unlink()
            except OSError:
                pass
        return 0


def spawn_detached_daemon(
    socket_path: Path,
    agy_cmd: str,
    agy_args: list[str],
    log_path: Path,
) -> None:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        sys.executable,
        os.path.abspath(__file__),
        "daemon",
        "--socket",
        str(socket_path),
        "--agy-cmd",
        agy_cmd,
    ]
    for arg in agy_args:
        cmd.extend(["--agy-arg", arg])

    with open(log_path, "ab") as log_file:
        subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=log_file,
            stderr=log_file,
            start_new_session=True,
            close_fds=True,
        )


async def open_daemon_connection(
    socket_path: Path,
    auto_start: bool,
    agy_cmd: str,
    agy_args: list[str],
    log_path: Path,
) -> tuple[asyncio.StreamReader, asyncio.StreamWriter]:
    try:
        return await asyncio.open_unix_connection(
            str(socket_path), limit=MAX_LINE_BYTES
        )
    except (FileNotFoundError, ConnectionRefusedError, OSError) as exc:
        if not auto_start:
            raise RuntimeError(
                f"Cannot connect to agy ACP keepalive daemon at {socket_path} ({exc}). "
                f"Start it with: {os.path.basename(__file__)} daemon  (or pass --auto-start)"
            ) from exc

    spawn_detached_daemon(socket_path, agy_cmd, agy_args, log_path)
    deadline = time.monotonic() + AUTO_START_TIMEOUT_SECONDS
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        try:
            return await asyncio.open_unix_connection(
                str(socket_path), limit=MAX_LINE_BYTES
            )
        except (FileNotFoundError, ConnectionRefusedError, OSError) as exc:
            last_err = exc
            await asyncio.sleep(0.05)
    raise RuntimeError(
        f"Timed out waiting for auto-started daemon at {socket_path}: {last_err}"
    )


async def run_attach(args: argparse.Namespace) -> int:
    socket_path = Path(args.socket)
    log_path = Path(args.log_file)
    agy_args = resolve_agy_args(args)
    cwd = os.path.realpath(args.cwd or os.getcwd())

    try:
        reader, writer = await open_daemon_connection(
            socket_path=socket_path,
            auto_start=args.auto_start,
            agy_cmd=args.agy_cmd,
            agy_args=agy_args,
            log_path=log_path,
        )
    except RuntimeError as exc:
        sys.stderr.write(f"{exc}\n")
        return 1

    handshake = encode_jsonl(
        {
            "type": "attach",
            "cwd": cwd,
            "pid": os.getpid(),
            "agy_cmd": args.agy_cmd,
        }
    )
    writer.write(handshake)
    await writer.drain()

    ack_raw = await reader.readline()
    if not ack_raw:
        sys.stderr.write("Daemon closed connection before attach acknowledgement\n")
        writer.close()
        return 1
    try:
        ack = json.loads(ack_raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        sys.stderr.write(f"Invalid attach acknowledgement from daemon: {exc}\n")
        writer.close()
        return 1
    if ack.get("type") != "attached":
        sys.stderr.write(f"{ack.get('message', 'Attach rejected by daemon')}\n")
        writer.close()
        return 1

    loop = asyncio.get_running_loop()
    stdin_queue: asyncio.Queue[bytes | None] = asyncio.Queue(maxsize=256)
    stop_event = asyncio.Event()

    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, stop_event.set)
        except NotImplementedError:
            pass

    def stdin_reader() -> None:
        buf = sys.stdin.buffer
        try:
            while True:
                line = buf.readline()
                if not line:
                    loop.call_soon_threadsafe(stdin_queue.put_nowait, None)
                    break
                if len(line) > MAX_LINE_BYTES:
                    continue
                loop.call_soon_threadsafe(stdin_queue.put_nowait, line)
        except (OSError, ValueError, RuntimeError):
            try:
                loop.call_soon_threadsafe(stdin_queue.put_nowait, None)
            except RuntimeError:
                pass

    thread = threading.Thread(target=stdin_reader, name="acp-stdin", daemon=True)
    thread.start()

    async def pump_stdin_to_socket() -> None:
        while True:
            item = await stdin_queue.get()
            if item is None:
                stop_event.set()
                return
            writer.write(item)
            await writer.drain()

    async def pump_socket_to_stdout() -> None:
        out = sys.stdout.buffer
        while True:
            try:
                raw_line = await reader.readline()
            except ValueError:
                continue
            if not raw_line:
                stop_event.set()
                return
            out.write(raw_line)
            out.flush()

    t_in = asyncio.create_task(pump_stdin_to_socket())
    t_out = asyncio.create_task(pump_socket_to_stdout())
    t_stop = asyncio.create_task(stop_event.wait())

    done, pending = await asyncio.wait(
        {t_in, t_out, t_stop}, return_when=asyncio.FIRST_COMPLETED
    )
    for task in pending:
        task.cancel()
    for task in done:
        exc = task.exception()
        if exc is not None and not isinstance(
            exc, (BrokenPipeError, ConnectionResetError, OSError)
        ):
            sys.stderr.write(f"Proxy attach error: {exc}\n")

    try:
        writer.close()
        await writer.wait_closed()
    except OSError:
        pass
    return 0


async def run_status(args: argparse.Namespace) -> int:
    socket_path = Path(args.socket)
    try:
        reader, writer = await asyncio.open_unix_connection(
            str(socket_path), limit=MAX_LINE_BYTES
        )
    except (FileNotFoundError, ConnectionRefusedError, OSError) as exc:
        if args.json:
            sys.stdout.write(
                json.dumps(
                    {"running": False, "socket": str(socket_path), "error": str(exc)}
                )
                + "\n"
            )
        else:
            sys.stdout.write(f"Daemon is not running at {socket_path} ({exc})\n")
        return 1

    writer.write(encode_jsonl({"type": "status"}))
    await writer.drain()
    raw = await reader.readline()
    writer.close()
    await writer.wait_closed()

    if not raw:
        sys.stderr.write("Daemon closed status connection without response\n")
        return 1
    payload = json.loads(raw.decode("utf-8"))
    if args.json:
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
        return 0

    sys.stdout.write(
        f"Daemon PID: {payload.get('daemon_pid')} | Socket: {payload.get('socket')} | "
        f"Uptime: {payload.get('uptime_secs')}s\n"
    )
    workers = payload.get("workers", [])
    if not workers:
        sys.stdout.write("No active workspace workers.\n")
        return 0
    for w in workers:
        pids = w.get("attached_client_pids")
        if pids is None:
            pids = (
                [w["attached_client_pid"]]
                if w.get("attached_client_pid") is not None
                else []
            )
        sys.stdout.write(
            f"- cwd={w['cwd']} pid={w['pid']} alive={w['alive']} "
            f"clients={w.get('client_count', len(pids))} client_pids={pids}\n"
        )
        for s in w.get("sessions", []):
            state = "in-flight" if s["in_flight"] else "idle"
            sys.stdout.write(
                f"    session={s['session_id']} state={state} "
                f"live_updates={s['turn_updates']} perms={s['pending_permissions']} "
                f"completed_updates={s['completed_updates']} queued={s['queued_prompts']}\n"
            )
    return 0


async def run_stop(args: argparse.Namespace) -> int:
    socket_path = Path(args.socket)
    try:
        reader, writer = await asyncio.open_unix_connection(
            str(socket_path), limit=MAX_LINE_BYTES
        )
    except (FileNotFoundError, ConnectionRefusedError, OSError) as exc:
        sys.stdout.write(f"Daemon is not running at {socket_path} ({exc})\n")
        return 0

    writer.write(encode_jsonl({"type": "stop"}))
    await writer.drain()
    raw = await reader.readline()
    writer.close()
    await writer.wait_closed()

    pid = None
    if raw:
        try:
            pid = json.loads(raw.decode("utf-8")).get("pid")
        except (UnicodeDecodeError, json.JSONDecodeError):
            pass

    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline and socket_path.exists():
        await asyncio.sleep(0.05)

    sys.stdout.write(
        f"Stopped agy ACP keepalive daemon (pid={pid}) at {socket_path}\n"
    )
    return 0


def resolve_explicit_agy_args(args: argparse.Namespace) -> list[str]:
    explicit = getattr(args, "agy_arg", None) or []
    extra = getattr(args, "extra_args", None) or []
    if extra and extra[0] == "--":
        extra = extra[1:]
    return [*explicit, *extra]


def resolve_agy_args(args: argparse.Namespace) -> list[str]:
    combined = resolve_explicit_agy_args(args)
    return combined if combined else ["acp"]


def has_control_chars(value: str) -> bool:
    return any(ord(ch) < 32 or ord(ch) == 127 for ch in value)


def run_configure(args: argparse.Namespace) -> int:
    profile_id = args.profile_id
    label = args.label
    if not profile_id or has_control_chars(profile_id):
        sys.stderr.write(
            "Error: --profile-id must be non-empty and must not contain control characters\n"
        )
        return 1
    if has_control_chars(label):
        sys.stderr.write("Error: --label must not contain control characters\n")
        return 1

    config_path = Path(args.config).expanduser()
    try:
        existing = config_path.read_text(encoding="utf-8") if config_path.exists() else ""
    except OSError as exc:
        sys.stderr.write(f"Error reading {config_path}: {exc}\n")
        return 1

    try:
        if args.remove:
            updated, removed = remove_profile_from_toml(existing, profile_id=profile_id)
            if args.dry_run:
                sys.stdout.write(updated)
                return 0
            if not removed:
                sys.stdout.write(
                    f"Profile [agent.profiles.{toml_key(profile_id)}] is not present in {config_path}\n"
                )
                return 0
            atomic_write_config(config_path, updated)
            sys.stdout.write(
                f"Removed [agent.profiles.{toml_key(profile_id)}] from {config_path}\n"
            )
            return 0

        attach_args = ["attach"]
        if args.auto_start:
            attach_args.append("--auto-start")
        if args.socket:
            attach_args.extend(["--socket", args.socket])
        if args.agy_cmd != "agy":
            attach_args.extend(["--agy-cmd", args.agy_cmd])
        explicit_agy_args = resolve_explicit_agy_args(args)
        if explicit_agy_args:
            attach_args.append("--")
            attach_args.extend(explicit_agy_args)

        command = os.path.abspath(__file__)
        updated = upsert_profile_in_toml(
            existing,
            profile_id=profile_id,
            label=label,
            command=command,
            attach_args=attach_args,
            set_default=args.set_default,
        )
    except (tomllib.TOMLDecodeError, ValueError) as exc:
        sys.stderr.write(f"Error updating TOML in {config_path}: {exc}\n")
        return 1

    if args.dry_run:
        sys.stdout.write(updated)
        return 0

    try:
        atomic_write_config(config_path, updated)
    except OSError as exc:
        sys.stderr.write(f"Error writing {config_path}: {exc}\n")
        return 1

    sys.stdout.write(
        f"Updated {config_path}\n"
        f"  profile : [agent.profiles.{toml_key(profile_id)}]\n"
        f"  label   : {label}\n"
        f"  command : {command}\n"
        f"  args    : {attach_args}\n"
    )
    if args.set_default:
        sys.stdout.write(f"  default : {profile_id}\n")
    active_socket = Path(args.socket) if args.socket else default_socket_path()
    if active_socket.exists():
        sys.stdout.write(
            f"Note: {active_socket} exists; if a keepalive daemon is already running, "
            "run 'agy-acp-proxy.py stop' to apply the updated configuration.\n"
        )
    sys.stdout.write(
        "Restart or reload Stroll to use the keepalive Antigravity profile.\n"
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    sock_default = str(default_socket_path())
    log_default = str(default_log_path())
    config_default = str(default_config_path())
    fmt = argparse.RawDescriptionHelpFormatter

    parser = argparse.ArgumentParser(
        prog="agy-acp-proxy.py",
        formatter_class=fmt,
        description=(
            "Keepalive ACP stdio-to-Unix-socket proxy for `agy acp`.\n\n"
            "Keeps `agy acp` subprocesses alive across Stroll restarts during development,\n"
            "buffering active turn updates and pending permission prompts for reconnect."
        ),
        epilog=(
            "Examples:\n"
            "  Configure Stroll automatically (label \"Antigravity\", --auto-start enabled):\n"
            "    %(prog)s configure --set-default\n\n"
            "  Start the keepalive daemon manually in another shell:\n"
            "    %(prog)s daemon\n\n"
            "  Inspect or stop the running daemon:\n"
            "    %(prog)s status\n"
            "    %(prog)s stop\n"
        ),
    )
    parser.add_argument(
        "--version",
        action="version",
        version=f"agy-acp-proxy {VERSION}",
    )
    sub = parser.add_subparsers(dest="subcommand", required=True, metavar="COMMAND")

    p_daemon = sub.add_parser(
        "daemon",
        formatter_class=fmt,
        help="Run the keepalive ACP daemon",
        description=(
            "Run the keepalive ACP daemon listening on a private Unix domain socket (0600).\n"
            "Spawns and retains one `agy acp` worker per workspace directory."
        ),
        epilog=(
            "Examples:\n"
            "  %(prog)s\n"
            "  %(prog)s --socket /tmp/agy.sock -- --dangerously-skip-permissions\n"
        ),
    )
    p_daemon.add_argument(
        "--socket",
        default=sock_default,
        help=f"Unix socket path (default: {sock_default})",
    )
    p_daemon.add_argument(
        "--agy-cmd",
        default="agy",
        help="Upstream agy executable (default: agy)",
    )
    p_daemon.add_argument(
        "--agy-arg",
        action="append",
        default=[],
        help="Argument passed to agy (repeatable; defaults to 'acp')",
    )
    p_daemon.add_argument(
        "--log-file",
        default=None,
        help="Optional log file path for daemon diagnostics (default: stderr)",
    )
    p_daemon.add_argument(
        "extra_args",
        nargs=argparse.REMAINDER,
        help="Optional extra arguments after -- passed to agy",
    )

    p_attach = sub.add_parser(
        "attach",
        formatter_class=fmt,
        help="Attach stdin/stdout as an ACP stdio bridge to the daemon",
        description=(
            "Bridge standard input/output (ACP JSON-RPC) to the keepalive daemon for `--cwd`.\n"
            "Intended to be launched as the `command` in Stroll's `[agent.profiles.*]`."
        ),
        epilog=(
            "Examples:\n"
            "  %(prog)s --auto-start\n"
            "  %(prog)s --socket /tmp/agy.sock --cwd /path/to/repo\n"
        ),
    )
    p_attach.add_argument(
        "--socket",
        default=sock_default,
        help=f"Unix socket path (default: {sock_default})",
    )
    p_attach.add_argument(
        "--auto-start",
        action="store_true",
        help="Auto-start a detached daemon if none is listening (default: false)",
    )
    p_attach.add_argument(
        "--agy-cmd",
        default="agy",
        help="Upstream agy executable used when --auto-start spawns a daemon (default: agy)",
    )
    p_attach.add_argument(
        "--agy-arg",
        action="append",
        default=[],
        help="Argument passed to agy when auto-starting (repeatable; defaults to 'acp')",
    )
    p_attach.add_argument(
        "--log-file",
        default=log_default,
        help=f"Daemon log file used by --auto-start (default: {log_default})",
    )
    p_attach.add_argument(
        "--cwd",
        default=None,
        help="Workspace directory key (default: current working directory)",
    )
    p_attach.add_argument(
        "extra_args",
        nargs=argparse.REMAINDER,
        help="Optional extra arguments after -- passed to agy",
    )

    p_configure = sub.add_parser(
        "configure",
        formatter_class=fmt,
        help="Write or update the keepalive profile in Stroll's config.toml",
        description=(
            "Safely write or update `[agent.profiles.<id>]` in Stroll's `config.toml` so\n"
            "Stroll launches this keepalive proxy instead of calling `agy acp` directly.\n"
            "Existing comments, unrelated sections, and `.env` subtables are preserved."
        ),
        epilog=(
            "Examples:\n"
            "  Configure default `[agent.profiles.agy]` with label \"Antigravity\":\n"
            "    %(prog)s\n\n"
            "  Configure and also set `default = \"agy\"` under `[agent]`:\n"
            "    %(prog)s --set-default\n\n"
            "  Preview changes without writing to disk:\n"
            "    %(prog)s --set-default --dry-run\n\n"
            "  Use a manual daemon (disable --auto-start) and forward extra agy flags:\n"
            "    %(prog)s --no-auto-start -- acp --dangerously-skip-permissions\n\n"
            "  Remove the managed profile from config.toml:\n"
            "    %(prog)s --remove\n"
        ),
    )
    p_configure.add_argument(
        "--config",
        default=config_default,
        help=f"Path to Stroll config.toml (default: {config_default}; honors STROLL_CONFIG)",
    )
    p_configure.add_argument(
        "--profile-id",
        default="agy",
        help="Agent profile key under [agent.profiles.<id>] (default: agy)",
    )
    p_configure.add_argument(
        "--label",
        default="Antigravity",
        help="Display label in Stroll's agent selector (default: Antigravity)",
    )
    p_configure.add_argument(
        "--set-default",
        action="store_true",
        help="Also set [agent].default to --profile-id",
    )
    p_configure.add_argument(
        "--auto-start",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Include --auto-start in profile args so the daemon starts on demand (default: true)",
    )
    p_configure.add_argument(
        "--socket",
        default=None,
        help="Embed a custom --socket PATH in profile args (default: use runtime default)",
    )
    p_configure.add_argument(
        "--agy-cmd",
        default="agy",
        help="Upstream agy executable embedded when non-default (default: agy)",
    )
    p_configure.add_argument(
        "--agy-arg",
        action="append",
        default=[],
        help="Custom argument passed through to agy (repeatable)",
    )
    p_configure.add_argument(
        "--dry-run",
        action="store_true",
        help="Print the resulting config.toml to stdout without modifying disk",
    )
    p_configure.add_argument(
        "--remove",
        action="store_true",
        help="Remove [agent.profiles.<profile-id>] from config.toml",
    )
    p_configure.add_argument(
        "extra_args",
        nargs=argparse.REMAINDER,
        help="Optional extra arguments after -- forwarded to agy",
    )

    p_status = sub.add_parser(
        "status",
        formatter_class=fmt,
        help="Show daemon and worker status",
        description="Query the running keepalive daemon for active workspace workers and sessions.",
        epilog="Examples:\n  %(prog)s\n  %(prog)s --json\n",
    )
    p_status.add_argument(
        "--socket",
        default=sock_default,
        help=f"Unix socket path (default: {sock_default})",
    )
    p_status.add_argument(
        "--json",
        action="store_true",
        help="Output machine-readable JSON",
    )

    p_stop = sub.add_parser(
        "stop",
        formatter_class=fmt,
        help="Stop the running daemon",
        description="Stop the keepalive daemon and terminate all managed `agy acp` workers.",
        epilog="Example:\n  %(prog)s\n",
    )
    p_stop.add_argument(
        "--socket",
        default=sock_default,
        help=f"Unix socket path (default: {sock_default})",
    )

    return parser


def normalize_argv(argv: list[str]) -> list[str]:
    out: list[str] = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--":
            out.extend(argv[i:])
            break
        if arg == "--agy-arg" and i + 1 < len(argv):
            out.append(f"--agy-arg={argv[i + 1]}")
            i += 2
            continue
        out.append(arg)
        i += 1
    return out


def main() -> int:
    parser = build_parser()
    args = parser.parse_args(normalize_argv(sys.argv[1:]))
    if args.subcommand == "daemon":
        if args.log_file:
            log_path = Path(args.log_file)
            log_path.parent.mkdir(parents=True, exist_ok=True)
            log_fp = open(log_path, "a", encoding="utf-8", buffering=1)
            sys.stderr = log_fp
        daemon = ProxyDaemon(
            socket_path=Path(args.socket),
            agy_cmd=args.agy_cmd,
            agy_args=resolve_agy_args(args),
        )
        return asyncio.run(daemon.run())
    if args.subcommand == "attach":
        return asyncio.run(run_attach(args))
    if args.subcommand == "configure":
        return run_configure(args)
    if args.subcommand == "status":
        return asyncio.run(run_status(args))
    if args.subcommand == "stop":
        return asyncio.run(run_stop(args))
    parser.print_help()
    return 2


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        raise SystemExit(0)
