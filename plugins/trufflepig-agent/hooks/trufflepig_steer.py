"""Steering policy: per-harness mode, fallback evidence, tip cadence, audit records.

Shared by `steer-search.py` (PreToolUse/PostToolUse) and `claude-session.py`.
"""
from __future__ import annotations

import fcntl
import hashlib
import json
import os
import re
import stat
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bin"))
from trufflepig_runtime import fallback_root, steering_mode
from trufflepig_checkout import config_dir, cwd_key, state_dir

# Classes where the translated command answers the same question in one call.
STRONG_CLASSES = {"definition", "body", "outline", "references"}
FALLBACK_MARKER = re.compile(r"#\s*tp-fallback\b")
FALLBACK_WINDOW_SECONDS = 10 * 60
UNLOCK_WINDOW_SECONDS = 45 * 60
TIP_MARKER_SECONDS = 24 * 60 * 60
TIP_BUCKETS = 64
TIPS_PER_BUCKET = 64


def audit_dirs() -> list[Path]:
    primary = Path(os.environ.get("TRUFFLEPIG_AGENT_LOG_DIR") or state_dir() / "agent-audit")
    directories = [primary]
    try:
        runtime = json.loads((config_dir() / "agent-runtime.json").read_text()).get("runtime_dir")
        if runtime:
            directories.append(Path(runtime) / "agent-audit")
    except (OSError, ValueError, AttributeError):
        pass
    return directories


def recent_records(harness: str, within: float, tail_bytes: int = 262144) -> list[dict]:
    """Audit records for `harness` from the last `within` seconds (tail of each log)."""
    cutoff = time.time() - within
    records: list[dict] = []
    for directory in audit_dirs():
        path = directory / f"{harness}.jsonl"
        try:
            with path.open("rb") as handle:
                handle.seek(0, os.SEEK_END)
                handle.seek(max(0, handle.tell() - tail_bytes))
                lines = handle.read().splitlines()[1:] if handle.tell() > tail_bytes else handle.read().splitlines()
        except OSError:
            continue
        for line in lines:
            try:
                record = json.loads(line)
                stamp = time.mktime(time.strptime(record["ts"][:19], "%Y-%m-%dT%H:%M:%S"))
            except (ValueError, KeyError, TypeError):
                continue
            if stamp >= cutoff:
                records.append(record)
    return records


def recent_fallback_reason(harness: str, checkout: Path) -> str | None:
    """Why ordinary search is justified: a recent trufflepig call from this checkout
    that returned nothing or failed."""
    for record in reversed(recent_records(harness, FALLBACK_WINDOW_SECONDS)):
        if str(record.get("verb", "")).startswith("hook:"):
            continue
        cwd = Path(str(record.get("cwd") or "/"))
        if cwd != checkout and checkout not in cwd.parents:
            continue
        signals = set(record.get("signals") or [])
        if "no_hits" in signals:
            return "trufflepig returned no hits"
        if "error" in signals:
            return "trufflepig failed"
    return None


def used_recently(harness: str, cwd: str) -> bool:
    """`block` policy: any trufflepig-agent call from this directory recently, with or
    without a session, in the state directory or the wrapper's runtime fallback."""
    now = time.time()
    for base in (state_dir(), fallback_root()):
        for path in (base / "agent-recent" / harness).glob(f"{cwd_key(cwd)}-*"):
            try:
                if now - path.stat().st_mtime <= UNLOCK_WINDOW_SECONDS:
                    return True
            except OSError:
                continue
    return False


def first_tip(actor: tuple[str, str, str], checkout: Path, need: str, *, claim: bool = True) -> bool:
    """Check or atomically claim advice for one harness/session/agent, checkout and need.
    Claude probes at PreToolUse and claims only on delivery. Unattributed sessions
    and unavailable state cannot safely suppress advice across calls."""
    if not actor[1]:
        return True
    digest = hashlib.sha256(json.dumps([actor, str(checkout), need]).encode()).hexdigest()
    directory = state_dir() / "steer-nudge"
    path = directory / f"tips-{int(digest[:2], 16) % TIP_BUCKETS:02x}"
    try:
        if claim:
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        if directory.is_symlink():
            return True
        flags = os.O_RDWR | os.O_CREAT if claim else os.O_RDONLY
        fd = os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
        with os.fdopen(fd, "r+b" if claim else "rb") as handle:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1:
                return True
            fcntl.flock(fd, fcntl.LOCK_EX if claim else fcntl.LOCK_SH)
            if info.st_mode & 0o077:
                return True
            now = int(time.time())
            # Persist only digests and timestamps, with a fixed bound even under churn.
            recent = []
            for row in handle.read(80 * TIPS_PER_BUCKET).splitlines():
                if not re.fullmatch(rb"[0-9]{1,14} [0-9a-f]{64}", row):
                    continue
                stamp, key = row.split()
                if 0 <= now - int(stamp) < TIP_MARKER_SECONDS:
                    if key == digest.encode():
                        return False
                    recent.append(row)
            if claim:
                recent.append(f"{now} {digest}".encode())
                handle.seek(0)
                handle.write(b"\n".join(recent[-TIPS_PER_BUCKET:]) + b"\n")
                handle.truncate()
    except OSError:
        pass
    return True


def log(record: dict) -> None:
    for target in audit_dirs():
        try:
            target.mkdir(parents=True, exist_ok=True)
            with (target / f"{record['harness']}.jsonl").open("a", encoding="utf-8") as handle:
                handle.write(json.dumps(record, separators=(",", ":")) + "\n")
            return
        except OSError:
            continue
