"""Queue bounded Board notices for the next eligible wrapper or hook response.

A detached helper reads ``BoardReply.result.data`` from ``board pending --json``.
``PendingReply`` has ``notices``, ``after``, ``through``, ``server_now``, ``generation`` (opaque lowercase 16-hex), ``omitted``.
Each notice has ``seq``, ``kind``, ``reason``, and exactly one ``entry`` or ``event`` payload.
Projections read only typed IDs, task refs, kind, model, and age; Board text and reason are omitted.
State lives in ``notices.json`` under the caller's private state directory.
Its notifier watermark is separate from the Board inbox cursor and keyed by full actor identity.
Session markers record actors that wrote to the Board, so only those poll and are sent a bye."""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import time
from typing import Callable, Iterator

POLL_INTERVAL_SECONDS = 60
POLL_REQUEST = "TRUFFLEPIG_NOTICE_REQUEST"
# The CLI ceiling in tp-kernel's output_format. Only used for a page that could not fit one row.
MAX_PENDING_BUDGET = 1_000_000
NOTICE_TTL_SECONDS = 7 * 24 * 60 * 60
MAX_SEEN_NOTICES = 128
MAX_BOARD_SESSIONS = 128
MAX_SESSION_OWNERS = 8
# Allow one eight-row projection and compact question receipts per registered actor.
MAX_STATE_BYTES = 1024 * 1024
# Match HarnessLabel and validate_actor_component in tp-kernel.
ACTOR_COMPONENT_LIMIT = 256
ACTOR_CLIENT = re.compile(r"[a-z0-9_-]+\Z")
INVALID_SESSION = re.compile(r"[\s/@\x00-\x1f\x7f-\x9f\ud800-\udfff]")
MAX_RENDERED_BYTES = 320
MAX_METADATA_BYTES = 320
TASK_REFERENCE = re.compile(r"P[1-9][0-9]*\.[1-9][0-9]*\Z")
ENTRY_ID = re.compile(r"E[1-9][0-9]*\Z")
SAFE_KIND = re.compile(r"[a-z][a-z0-9_-]{0,23}\Z")
SAFE_MODEL = re.compile(r"[A-Za-z0-9._:+/-]{1,32}\Z")
SAFE_AGE = re.compile(r"(?:under 1m|[0-9]{1,19}[mhd])\Z")
GENERATION = re.compile(r"[0-9a-f]{16}\Z")
PROCESS_OWNER = re.compile(r"[1-9][0-9]{0,9}:[0-9]{1,20}\Z")


def pending_reply_from_json(value: object) -> dict | None:
    """Find the bounded PendingReply inside a successful BoardReply JSON value."""
    if not isinstance(value, dict):
        return None
    if value.get("error") is not None or value.get("status") not in (None, "ok"):
        return None
    if (isinstance(value.get("notices"), list)
            and isinstance(value.get("generation"), str)
            and "through" in value):
        return value
    result = value.get("result")
    if isinstance(result, dict):
        data = result.get("data")
        if isinstance(data, dict) and result.get("result") == "pending":
            return pending_reply_from_json(data)
        found = pending_reply_from_json(result)
        if found is not None:
            return found
    for key in ("data", "pending", "reply"):
        child = value.get(key)
        if isinstance(child, dict):
            found = pending_reply_from_json(child)
            if found is not None:
                return found
    return None


def pending_after(actor: str, state_dir: Path) -> int | None:
    """Return the notifier watermark for pagination, never the inbox cursor."""
    if not _valid_actor(actor):
        return None
    try:
        with _locked_state(state_dir) as state:
            return _cursor(state, _actor_key(actor))
    except OSError:
        return None


def _cursor(state: dict, actor: str) -> int | None:
    row = state["watermarks"].get(actor)
    return (_positive_sequence(row.get("seq")) or None) if isinstance(row, dict) else None


def _reserve_poll(state: dict, actor: str, now: float) -> bool:
    previous = state["polls"].get(actor)
    if isinstance(previous, (int, float)) and 0 <= now - previous < POLL_INTERVAL_SECONDS:
        return False
    _prune_state(state, now)
    state["polls"][actor] = now
    return True


def _proc_info(pid: int) -> tuple[str, str, int, str] | None:
    """Return (comm, state, ppid, starttime) or None if the process disappeared."""
    try:
        comm = Path(f"/proc/{pid}/comm").read_text(encoding="utf-8").strip()
        stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        tail = stat_text.rsplit(")", 1)[1].split()
        state = tail[0]
        ppid = int(tail[1])
        starttime = tail[19]
    except (FileNotFoundError, ProcessLookupError):
        return None
    except (IndexError, ValueError) as error:
        raise OSError("cannot verify process identity") from error
    if not starttime.isdecimal():
        raise OSError("cannot verify process start time")
    return (comm, state, ppid, starttime)


def claude_process_owner(start_pid: int | None = None) -> str | None:
    """Return `pid:starttime` for the nearest ancestor `claude` process, or None."""
    pid = os.getppid() if start_pid is None else start_pid
    for _ in range(12):
        try:
            info = _proc_info(pid)
        except OSError:
            return None
        if info is None:
            return None
        comm, _state, ppid, starttime = info
        if comm.lower() == "claude":
            owner = f"{pid}:{starttime}"
            return owner if PROCESS_OWNER.fullmatch(owner) else None
        if ppid <= 1:
            return None
        pid = ppid
    return None


def process_owner_alive(owner: str) -> bool:
    """Check a recorded owner, raising OSError if its liveness cannot be verified."""
    if not isinstance(owner, str) or not PROCESS_OWNER.fullmatch(owner):
        return False
    pid_text, expected_start = owner.split(":", 1)
    info = _proc_info(int(pid_text))
    if info is None:
        return False
    _comm, state, _ppid, starttime = info
    return starttime == expected_start and state not in {"Z", "X"}


def _session_record(value: object) -> dict | None:
    """Normalize a legacy float marker or owner-tracked session dict."""
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return {"ts": float(value), "owners": {}}
    if not isinstance(value, dict):
        return None
    ts = value.get("ts")
    if not isinstance(ts, (int, float)) or isinstance(ts, bool):
        return None
    raw_owners = value.get("owners")
    owners: dict[str, float] = {}
    if isinstance(raw_owners, dict):
        for owner, seen_at in raw_owners.items():
            if (isinstance(owner, str) and PROCESS_OWNER.fullmatch(owner)
                    and isinstance(seen_at, (int, float)) and not isinstance(seen_at, bool)):
                owners[owner] = float(seen_at)
    return {"ts": float(ts), "owners": owners}


def remember_board_session(*, actor: str, state_dir: Path, owner: str | None = None,
                           now: float | None = None) -> None:
    """Record that this actor wrote to the Board, so it polls notices and hooks may send its bye."""
    if not _valid_actor(actor):
        return
    actor = _actor_key(actor)
    current = time.time() if now is None else now
    try:
        with _locked_state(state_dir) as state:
            _prune_state(state, current)
            previous = _session_record(state["sessions"].pop(actor, None))
            owners = dict(previous["owners"]) if previous is not None else {}
            if isinstance(owner, str) and PROCESS_OWNER.fullmatch(owner):
                owners.pop(owner, None)
                owners[owner] = current
                _trim_mapping(owners, MAX_SESSION_OWNERS)
            state["sessions"][actor] = {"ts": current, "owners": owners}
            while len(state["sessions"]) > MAX_BOARD_SESSIONS:
                _close_session(state, next(iter(state["sessions"])))
    except OSError:
        pass


def board_session_known(*, actor: str, state_dir: Path) -> bool:
    """Whether this actor wrote to the Board since its last bye; raises OSError when
    the state is unreadable, so callers choose how to fail."""
    if not _valid_actor(actor):
        return False
    with _locked_state(state_dir) as state:
        return _session_record(state["sessions"].get(_actor_key(actor))) is not None


def should_bye_board_session(*, actor: str, state_dir: Path, owner: str | None = None,
                             owner_alive=None) -> bool:
    """Whether a lifecycle hook should send `board bye` for this actor and process owner."""
    if not _valid_actor(actor):
        return False
    actor = _actor_key(actor)
    is_alive = process_owner_alive if owner_alive is None else owner_alive
    with _locked_state(state_dir) as state:
        record = _session_record(state["sessions"].get(actor))
        if record is None:
            return False
        owners = record["owners"]
        if not owners:
            return True
        if owner is not None:
            if owner not in owners:
                return False
            other_alive = {other: ts for other, ts in owners.items()
                           if other != owner and is_alive(other)}
            if other_alive:
                state["sessions"][actor] = {"ts": record["ts"], "owners": other_alive}
                return False
            return True
        return not any(is_alive(other) for other in owners)


def forget_board_session(*, actor: str, state_dir: Path, owner: str | None = None,
                         owner_alive=None) -> None:
    """Drop the session marker (or only the exiting owner when other owners remain alive)."""
    if not _valid_actor(actor):
        return
    actor = _actor_key(actor)
    is_alive = process_owner_alive if owner_alive is None else owner_alive
    try:
        with _locked_state(state_dir) as state:
            if owner is None:
                _close_session(state, actor)
                return
            record = _session_record(state["sessions"].get(actor))
            if record is None:
                _close_session(state, actor)
                return
            remaining = {other: ts for other, ts in record["owners"].items()
                         if other != owner and is_alive(other)}
            if remaining:
                state["sessions"][actor] = {"ts": record["ts"], "owners": remaining}
            else:
                _close_session(state, actor)
    except OSError:
        pass


def _close_session(state: dict, actor: str) -> None:
    state["sessions"].pop(actor, None)
    # Invalidate even an outstanding fetch that returns after a new hello.
    state["polls"].pop(actor, None)
    state["ready"].pop(actor, None)


def deliver_pending(*, actor: str, state_dir: Path, command: list[str], env: dict[str, str],
                    timeout: float, emit: Callable[[dict, list[dict]], bool]) -> bool:
    """Flush one queued projection or schedule a read for a future response.

    The callback returns true only after output flushes. Never hold the shared state lock
    across Board I/O or output. A failed delivery leaves the page available to retry.
    """
    if not _valid_actor(actor):
        return False
    identity = actor
    actor = _actor_key(identity)
    emitted = False
    try:
        with ExitStack() as delivery:
            with _locked_state(state_dir, blocking=False) as state:
                now = time.time()
                record = _session_record(state["sessions"].get(actor))
                if record is None or record["ts"] < now - NOTICE_TTL_SECONDS:
                    return False
                page = _queued_page(state["ready"].get(actor))
                if page is None:
                    state["ready"].pop(actor, None)
                    if not _reserve_poll(state, actor, now):
                        return False
                    after = _cursor(state, actor)
                else:
                    delivery.enter_context(_delivery_lock(state_dir, actor))
                    reservation = state["polls"].get(actor)
                    # A previous session may have flushed a matching page while this one queued.
                    page["notices"] = _fresh_notices(state, actor, page)
                    if not page["notices"]:
                        del state["ready"][actor]
                        _acknowledge(state, actor, page, now)
                        return False
                    if state["ready"][actor] != page:
                        state["ready"][actor] = page
            if page is None:
                if after:
                    command = [*command, str(after)]
                _launch_poll(identity, state_dir, now, command, env, timeout)
                return False
            emitted = emit(page, page["notices"])
            if emitted:
                _commit_delivery(state_dir, actor, reservation, page)
    except (OSError, ValueError):
        # A busy or unavailable cache must not turn a successful command into an error.
        pass
    return emitted


def _commit_delivery(directory: Path, actor: str, reservation: float, page: dict) -> None:
    # A transient write failure after the flush can retry the commit without re-emitting.
    for _ in range(2):
        try:
            with _locked_state(directory) as state:
                if state["polls"].get(actor) == reservation and state["ready"].get(actor) == page:
                    del state["ready"][actor]
                    _acknowledge(state, actor, page, time.time())
                else:
                    # A bye during flush retires the reservation. Retain delivered IDs
                    # without advancing a reopened session's cursor from an obsolete read.
                    fresh = _fresh_notices(state, actor, page)
                    _acknowledge(state, actor, {**page, "notices": fresh, "cursor": None}, time.time())
            return
        except OSError:
            continue


@contextmanager
def _delivery_lock(directory: Path, actor: str) -> Iterator[None]:
    # Bounded lock files. A collision only defers delivery to the next eligible call.
    stripe = hashlib.blake2s(actor.encode(), digest_size=1).hexdigest()
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(directory / f".notice-{stripe}.lock", flags, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(fd)


def _launch_poll(actor: str, directory: Path, reservation: float, command: list[str],
                 env: dict[str, str], timeout: float) -> None:
    # Keep inherited session IDs out of argv. Detached helpers lose the native parent chain.
    request = json.dumps([actor, str(directory), reservation, command, timeout])
    child_env = {**env, POLL_REQUEST: request, "TRUFFLEPIG_SESSION": actor.partition("/")[2]}
    subprocess.Popen([sys.executable, __file__], env=child_env, start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                     close_fds=True)


def _read_pending(command: list[str], timeout: float) -> dict | None:
    with subprocess.Popen(command, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, start_new_session=True) as child:
        try:
            stdout, _ = child.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            # A hook may run the wrapper and the CLI. Bound the entire subprocess group.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            return None
    if child.returncode != 0:
        return None
    try:
        pending = pending_reply_from_json(json.loads(stdout))
    except ValueError:
        return None
    return _project_page(pending) if pending is not None else None


def _poll_worker(actor: str, directory: Path, reservation: float, command: list[str],
                 timeout: float) -> None:
    actor = _actor_key(actor)
    with _locked_state(directory) as state:
        if state["polls"].get(actor) != reservation or actor not in state["sessions"]:
            return
    deadline = time.monotonic() + timeout
    page = _read_pending(command, timeout)
    if page is not None and page["omitted"] and not page["notices"]:
        # The first notice can consume the whole output budget. Retry the identical cursor
        # once, within the original deadline. No visible row means no safe acknowledgement.
        larger = _larger_budget(command)
        with _locked_state(directory) as state:
            if state["polls"].get(actor) != reservation or actor not in state["sessions"]:
                return
        remaining = deadline - time.monotonic()
        if larger is None or remaining <= 0:
            return
        page = _read_pending(larger, remaining)
        if page is not None and page["omitted"] and not page["notices"]:
            return
    if page is None:
        return
    now = time.time()
    with _locked_state(directory) as state:
        _prune_state(state, now)
        if state["polls"].get(actor) != reservation or actor in state["ready"]:
            return
        page["notices"] = _fresh_notices(state, actor, page)
        if page["notices"]:
            state["ready"][actor] = page
        else:
            _acknowledge(state, actor, page, now)


def _larger_budget(command: list[str]) -> list[str] | None:
    expanded = command.copy()
    if "--budget" in expanded:
        position = expanded.index("--budget") + 1
        if position == len(expanded) or int(expanded[position]) >= MAX_PENDING_BUDGET:
            return None
        expanded[position] = str(MAX_PENDING_BUDGET)
    elif "board" in expanded:
        position = expanded.index("board")
        expanded[position:position] = ["--budget", str(MAX_PENDING_BUDGET)]
    else:
        return None
    return expanded


def _project_page(pending: dict) -> dict | None:
    """Drop free text before persistence. Never skip a malformed notice by advancing past it."""
    generation = pending.get("generation")
    through = _positive_sequence(pending.get("through"))
    notices = pending.get("notices")
    omitted = _positive_sequence(pending.get("omitted", 0))
    if (not isinstance(generation, str) or not GENERATION.fullmatch(generation)
            or through is None or omitted is None or not isinstance(notices, list)):
        return None
    views = []
    for notice in notices[:MAX_SEEN_NOTICES]:
        view = _notice_view(notice, pending) if isinstance(notice, dict) else None
        if view is None or view["seq"] > through:
            return None
        views.append(view)
    omitted += len(notices) - len(views)
    # Replayed rows on a truncated page also count towards the pagination cursor.
    cursor = max((view["seq"] for view in views), default=None) if omitted else through
    return {"generation": generation, "through": through, "omitted": omitted,
            "cursor": cursor, "notices": views}


def _queued_page(raw: object) -> dict | None:
    """Reconstruct typed fields before displaying cached JSON. A damaged page can be refetched."""
    if not isinstance(raw, dict):
        return None
    generation, rows = raw.get("generation"), raw.get("notices")
    through = _positive_sequence(raw.get("through"))
    cursor = _positive_sequence(raw.get("cursor"))
    omitted = _positive_sequence(raw.get("omitted"))
    if (not isinstance(generation, str) or not GENERATION.fullmatch(generation)
            or not isinstance(rows, list) or not 0 < len(rows) <= MAX_SEEN_NOTICES
            or through is None or cursor is None or omitted is None
            or cursor > through or (not omitted and cursor != through)):
        return None
    views = []
    for row in rows:
        if not isinstance(row, dict):
            return None
        seq, entry = _positive_sequence(row.get("seq")), row.get("entry_id")
        if seq is None or seq > cursor:
            return None
        if entry is not None and (not isinstance(entry, str) or not ENTRY_ID.fullmatch(entry)):
            return None
        identity = entry or f"event:{seq}"
        if row.get("_dedupe_id") != identity:
            return None
        view = {"seq": seq, "entry_id": entry, "_dedupe_id": identity}
        for key, pattern in (("kind", SAFE_KIND), ("task", TASK_REFERENCE),
                             ("model", SAFE_MODEL), ("age", SAFE_AGE)):
            value = row.get(key)
            view[key] = value if isinstance(value, str) and pattern.fullmatch(value) else None
        views.append(view)
    return {"generation": generation, "through": through, "cursor": cursor,
            "omitted": omitted, "notices": views}


def _question_ids(state: dict, actor: str, generation: str) -> list[str]:
    """Open questions can be returned below the cursor, even on a later page."""
    mark = state["watermarks"].get(actor)
    if not isinstance(mark, dict) or mark.get("generation") != generation:
        return []
    ids = mark.get("questions")
    if not isinstance(ids, list):
        return []
    return [entry for entry in ids[-MAX_SEEN_NOTICES:]
            if isinstance(entry, str) and ENTRY_ID.fullmatch(entry)]


def _fresh_notices(state: dict, actor: str, page: dict) -> list[dict]:
    seen = {row["id"] for row in state["seen"] if isinstance(row, dict)
            and row.get("actor") == actor and row.get("generation") == page["generation"]
            and isinstance(row.get("id"), str)}
    seen.update(_question_ids(state, actor, page["generation"]))
    fresh = []
    for view in page["notices"]:
        if view["_dedupe_id"] not in seen:
            seen.add(view["_dedupe_id"])
            fresh.append(view)
    return fresh


def _acknowledge(state: dict, actor: str, page: dict, now: float) -> None:
    seen = state["seen"]
    seen.extend({"actor": actor, "generation": page["generation"],
                 "id": view["_dedupe_id"], "seq": view["seq"], "seen_at": now}
                for view in page["notices"])
    del seen[:-MAX_SEEN_NOTICES]
    candidate = page["cursor"]
    if candidate is not None:
        sequence = max(candidate, _cursor(state, actor) or 0)
        # Keep exact IDs. An older open question may first become visible after the cursor
        # has advanced, and a change in claim or worker bindings starts a new generation.
        questions = _question_ids(state, actor, page["generation"])
        questions.extend(view["entry_id"] for view in page["notices"]
                         if view["kind"] == "question" and view["entry_id"])
        mark = {"seq": sequence, "updated_at": now}
        if questions:
            mark.update(generation=page["generation"], questions=questions[-MAX_SEEN_NOTICES:])
        state["watermarks"].pop(actor, None)
        state["watermarks"][actor] = mark
        _trim_inactive_watermarks(state, MAX_BOARD_SESSIONS)


def _trim_inactive_watermarks(state: dict, limit: int) -> None:
    watermarks = state["watermarks"]
    if len(watermarks) <= limit:
        return
    for actor in list(watermarks):
        if actor not in state["sessions"]:
            del watermarks[actor]
            if len(watermarks) <= limit:
                break


def render_notice_context(fresh: list[dict]) -> str | None:
    """Render only the typed fields of a projected notice batch."""
    if not fresh:
        return None
    labels = []
    for notice in fresh[:3]:
        label = notice.get("entry_id") or "Board update"
        kind = notice.get("kind")
        if kind:
            label += f" {kind}"
        task = notice.get("task")
        if task:
            label += f" on {task}"
        model = notice.get("model")
        if model:
            label += f" ({model}"
            age = notice.get("age")
            label += f", {age}" if age else ""
            label += ")"
        elif notice.get("age"):
            label += f" ({notice['age']})"
        labels.append(label)
    extra = len(fresh) - len(labels)
    if extra:
        labels.append(f"+{extra} more")
    rendered = "Board: " + "; ".join(labels) + ". Run trufflepig-agent board pending"
    return _bounded_text(rendered, MAX_RENDERED_BYTES)


def pending_metadata(*, pending: dict, notices: list[dict]) -> dict | None:
    """Build an 80-token-scale JSON projection without entry or event text."""
    if not notices:
        return None
    generation = _safe_text(pending.get("generation"), 32)
    result = {
        "generation": generation,
        "through": _positive_sequence(pending.get("through")),
        "notices": [
            {key: value for key, value in notice.items()
             if key in {"seq", "kind", "entry_id", "task"} and value is not None}
            for notice in notices[:3]
        ],
    }
    omitted = _positive_sequence(pending.get("omitted")) or 0
    if omitted or len(notices) > 3:
        result["omitted"] = omitted + max(0, len(notices) - 3)
    while len(json.dumps(result, ensure_ascii=True, separators=(",", ":")).encode()) > MAX_METADATA_BYTES:
        if result["notices"]:
            result["notices"].pop()
            result["omitted"] = result.get("omitted", 0) + 1
        elif result.get("generation"):
            result["generation"] = result["generation"][:12]
        else:
            return None
    return result


@contextmanager
def _locked_state(state_dir: Path, *, blocking: bool = True) -> Iterator[dict]:
    """Mutate the top-level collections by replacing whole rows, never editing a row in place."""
    directory = Path(state_dir)
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory_info = directory.lstat()
    if not stat.S_ISDIR(directory_info.st_mode) or directory_info.st_uid != os.getuid():
        raise OSError("notice state directory is not a private user-owned directory")
    if stat.S_IMODE(directory_info.st_mode) != 0o700:
        os.chmod(directory, 0o700)
    lock_path = directory / ".notices.lock"
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    lock_fd = os.open(lock_path, flags, 0o600)
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX if blocking else fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = _read_state(directory / "notices.json")
        _normalize_state(state)
        # A shallow snapshot avoids serializing unrelated actors' queued pages on every call.
        loaded = {key: rows.copy() if isinstance(rows, (dict, list)) else rows
                  for key, rows in state.items()}
        yield state
        if state == loaded:
            return
        _write_state(directory, state)
    finally:
        fcntl.flock(lock_fd, fcntl.LOCK_UN)
        os.close(lock_fd)
    # The rename publishes a complete snapshot. Subsequent readers and writers
    # can use it while we wait for the directory entry to become durable.
    dir_fd = os.open(directory, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(dir_fd)
    finally:
        os.close(dir_fd)


def _read_state(path: Path) -> dict:
    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags)
    except OSError:
        return {}
    try:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_size > MAX_STATE_BYTES):
            return {}
        with os.fdopen(fd, "rb", closefd=False) as handle:
            value = json.loads(handle.read(MAX_STATE_BYTES + 1))
        return value if isinstance(value, dict) else {}
    except (OSError, ValueError, UnicodeDecodeError):
        return {}
    finally:
        os.close(fd)


def _encode_state(state: dict) -> bytes:
    return json.dumps(state, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def _write_state(directory: Path, state: dict) -> None:
    payload = _encode_state(state)
    if len(payload) > MAX_STATE_BYTES:
        _trim_inactive_watermarks(state, 0)
        payload = _encode_state(state)
    if len(payload) > MAX_STATE_BYTES:
        state["seen"] = state["seen"][-MAX_SEEN_NOTICES // 2:]
        payload = _encode_state(state)
    if len(payload) > MAX_STATE_BYTES:
        raise OSError("notice state cache exceeds its size limit")
    temporary = directory / f".notices-{os.urandom(16).hex()}"
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as handle:
            os.fchmod(handle.fileno(), 0o600)
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, directory / "notices.json")
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def _normalize_state(state: dict) -> None:
    for key in ("polls", "watermarks", "sessions", "ready"):
        if not isinstance(state.get(key), dict):
            state[key] = {}
    if not isinstance(state.get("seen"), list):
        state["seen"] = []


def _prune_state(state: dict, now: float) -> None:
    cutoff = now - NOTICE_TTL_SECONDS
    state["seen"] = [row for row in state["seen"]
                     if isinstance(row, dict) and isinstance(row.get("seen_at"), (int, float))
                     and row["seen_at"] >= cutoff][-MAX_SEEN_NOTICES:]
    for actor in list(state["ready"]):
        if actor not in state["sessions"]:
            del state["ready"][actor]
    for actor, timestamp in list(state["polls"].items()):
        if (actor not in state["sessions"] or not isinstance(timestamp, (int, float))
                or isinstance(timestamp, bool) or timestamp < cutoff):
            del state["polls"][actor]
    for actor, raw_value in list(state["sessions"].items()):
        record = _session_record(raw_value)
        if record is None or record["ts"] < cutoff:
            _close_session(state, actor)
            continue
        owners = {owner: seen_at for owner, seen_at in record["owners"].items()
                  if seen_at >= cutoff}
        _trim_mapping(owners, MAX_SESSION_OWNERS)
        if isinstance(raw_value, (int, float)) and not owners:
            continue
        if raw_value != {"ts": record["ts"], "owners": owners}:
            state["sessions"][actor] = {"ts": record["ts"], "owners": owners}
    for actor, row in list(state["watermarks"].items()):
        if (not isinstance(row, dict) or not isinstance(row.get("updated_at"), (int, float))
                or (actor not in state["sessions"] and row["updated_at"] < cutoff)):
            del state["watermarks"][actor]


def _trim_mapping(mapping: dict, maximum: int) -> None:
    if len(mapping) <= maximum:
        return
    # Dict insertion order follows updates; remove oldest actors first.
    for actor in list(mapping)[:len(mapping) - maximum]:
        del mapping[actor]


def _notice_view(notice: dict, pending: dict) -> dict | None:
    entry, event = notice.get("entry"), notice.get("event")
    if (entry is None) == (event is None):
        return None
    payload_kind = "entry" if entry is not None else "event"
    payload = notice[payload_kind]
    if not isinstance(payload, dict) or notice.get("kind") != payload_kind:
        return None
    seq = _positive_sequence(notice.get("seq"))
    if seq is None or ("seq" in payload and _positive_sequence(payload["seq"]) != seq):
        return None
    entry_id = _safe_text(payload.get("id"), 64) if payload_kind == "entry" else ""
    if payload_kind == "entry" and not ENTRY_ID.fullmatch(entry_id):
        return None
    dedupe_id = entry_id or f"event:{seq}"
    view = {
        "seq": seq,
        "kind": _safe_label(payload.get("kind"), 24, SAFE_KIND) or None,
        "entry_id": entry_id or None,
        "task": _task_reference(payload.get("refs")),
        "model": _safe_label(payload.get("model"), 32, SAFE_MODEL) or None,
        "age": _age_label(payload.get("created_at"), pending.get("server_now")),
    }
    # Event records have no EntryId. Sequence plus generation is their stable identity.
    view["_dedupe_id"] = dedupe_id
    return view


def _task_reference(value: object) -> str | None:
    if isinstance(value, str):
        return value if TASK_REFERENCE.fullmatch(value) else None
    if isinstance(value, list):
        for item in value:
            found = _task_reference(item)
            if found:
                return found
    if isinstance(value, dict):
        for item in value.values():
            found = _task_reference(item)
            if found:
                return found
    return None


def _age_label(created_at: object, server_now: object) -> str | None:
    created = _positive_sequence(created_at)
    now = _positive_sequence(server_now)
    if created is None or now is None or now < created:
        return None
    age = now - created
    if now > 10**12:
        age //= 1000
    if age < 60:
        return "under 1m"
    if age < 3600:
        return f"{age // 60}m"
    if age < 86400:
        return f"{age // 3600}h"
    return f"{age // 86400}d"


def _positive_sequence(value: object) -> int | None:
    if type(value) is int and 0 <= value < 2**63:
        return value
    if isinstance(value, str) and value.isdecimal() and len(value) <= 19:
        try:
            number = int(value)
            return number if number < 2**63 else None
        except ValueError:
            return None
    return None


def _safe_text(value: object, maximum: int) -> str:
    if not isinstance(value, str):
        return ""
    text = " ".join(value.split())
    return text.encode("utf-8")[:maximum].decode("utf-8", "ignore")


def _safe_label(value: object, maximum: int, pattern: re.Pattern) -> str:
    text = _safe_text(value, maximum)
    return text if pattern.fullmatch(text) else ""


def _bounded_text(value: str, maximum: int) -> str:
    encoded = value.encode("utf-8")
    if len(encoded) <= maximum:
        return value
    return encoded[:maximum - 1].decode("utf-8", "ignore").rstrip() + "…"


def _valid_actor(actor: str) -> bool:
    if not isinstance(actor, str):
        return False
    client, _, session = actor.partition("/")
    return (0 < len(client) <= ACTOR_COMPONENT_LIMIT and ACTOR_CLIENT.fullmatch(client) is not None
            and bool(session) and not INVALID_SESSION.search(session)
            and len(session.encode("utf-8")) <= ACTOR_COMPONENT_LIMIT)


def _actor_key(actor: str) -> str:
    """Bound repeated keys in the shared state, keeping the full identity for Board calls."""
    encoded = actor.encode("utf-8")
    if len(encoded) <= 160:
        return actor
    # A digest without '/' cannot alias a literal client/session key.
    return hashlib.blake2s(encoded, digest_size=16).hexdigest()


if __name__ == "__main__":
    actor, directory, reservation, command, timeout = json.loads(os.environ.pop(POLL_REQUEST))
    try:
        _poll_worker(actor, Path(directory), reservation, command, timeout)
    except (OSError, ValueError):
        # No acknowledgement on failed reads. The next regular poll retries.
        pass
