"""Shared agent runtime paths and explicit, data-only installation settings."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
from typing import NamedTuple
from uuid import UUID


def audit_stem(harness: str) -> str:
    """A full-length valid label may exceed NAME_MAX with the log extension."""
    return harness if len(harness) <= 240 else "long." + hashlib.sha256(harness.encode()).hexdigest()


def identity_source(record: dict) -> str:
    """Older rows could copy a claimed harness to origin_harness."""
    source = record.get("identity_source")
    return source if source in ("observed", "wrapper_hint", "client_claim", "cli") else "unknown"


class AuditActor(NamedTuple):
    """Feedback, repeat counts and session metrics share the same attribution boundary."""
    harness: str
    session: str | None
    identity_source: str
    origin_harness: str | None
    origin_session: str | None
    client: str

    @classmethod
    def from_record(cls, record: dict) -> AuditActor:
        source = identity_source(record)
        harness = record.get("harness", "?")
        return cls(harness, record.get("session"), source,
                   record.get("origin_harness") if source == "observed" else None,
                   record.get("origin_session") if source == "observed" else None,
                   record.get("claimed_client") or harness)

    def recent_key(self) -> str:
        if not self.session and not self.origin_session and self.client == self.harness:
            return "unattributed"
        return hashlib.sha256(json.dumps(self).encode()).hexdigest()


def antigravity_session() -> str | None:
    """Read agy's per-conversation UUID, even in a shell without visible ancestors."""
    value = os.environ.get("ANTIGRAVITY_CONVERSATION_ID", "")
    if len(value) != 36:
        return None
    try:
        session = UUID(value)
    except ValueError:
        return None
    return str(session) if session.int and str(session) == value.lower() else None


def runtime_config_path() -> Path:
    base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "trufflepig" / "agent-runtime.json"


def runtime_settings() -> dict:
    try:
        value = json.loads(runtime_config_path().read_text())
        return value if isinstance(value, dict) else {}
    except (OSError, ValueError):
        return {}


def fallback_root() -> Path:
    configured = runtime_settings().get("runtime_dir")
    if configured:
        return Path(configured)
    base = Path(os.environ.get("TMPDIR") or Path.home() / ".cache" / "codex-tmp")
    return base / f"trufflepig-{os.getuid()}"


def board_notice_state_dir(client: str) -> Path:
    """Sandboxed and ordinary calls must share one queue and cursor per actor."""
    configured = runtime_settings().get("runtime_dir")
    state = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state")
    root = Path(configured) if configured else state / "trufflepig"
    return root / ("claude-notices" if client == "claude" else "board-notices")


def client_environment() -> dict[str, str]:
    env = dict(os.environ)
    spool = runtime_settings().get("spool_dir")
    if spool:
        env.setdefault("TRUFFLEPIG_SPOOL_DIR", spool)
    return env


def steering_mode(harness: str) -> str:
    """Resolve hook steering; harnesses without a steering hook report off."""
    defaults = {"claude": "nudge", "kimi": "block", "muse": "block"}
    if harness not in defaults:
        return "off"
    modes = {"off", "nudge", "block", "strict"}
    explicit = os.environ.get("TRUFFLEPIG_AGENT_STEER", "").lower()
    if explicit in modes:
        return explicit
    configured = runtime_settings().get("steer")
    value = str(configured.get(harness) or configured.get("default") or "").lower() \
        if isinstance(configured, dict) else ""
    return value if value in modes else defaults[harness]
