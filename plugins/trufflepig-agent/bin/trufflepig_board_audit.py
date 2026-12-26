"""Keep board audit records private and attach bounded session call metadata."""
from __future__ import annotations

import json
from datetime import datetime
from pathlib import Path
import re

from trufflepig_runtime import AuditActor, audit_stem

BOARD_VERBS = {"board", "feedback"}
BOARD_SUBVERBS = {"hello", "new", "show", "post", "claim", "task", "propose", "edit", "accept", "reject", "inbox", "review", "ingest", "projects", "done", "grant", "revoke", "bye", "pending", "worker",
                  "feed", "attention", "history", "search", "web", "link", "unlink"}
FEEDBACK_REPORT_KINDS = {"blocked", "confused", "wrong", "missing"}
FEEDBACK_SUBVERBS = FEEDBACK_REPORT_KINDS | {"ls", "triage", "close"}
RECENT_CALL_LIMIT = 5
RECENT_CALL_BYTES = 2048
AUDIT_TAIL_BYTES = 64 * 1024
BOARD_REFERENCE = re.compile(r"(?:P[1-9][0-9]*(?:\.[1-9][0-9]*|@[1-9][0-9]*(?:\.\.[1-9][0-9]*)?|@[1-9][0-9]*\.\.)?|E[1-9][0-9]*)\Z")
BOARD_AUDIT_OPTIONS = {
    "--format": re.compile("lines|json"),
    "--diagnostics": re.compile("off|metadata|detailed"),
    **dict.fromkeys(("--budget", "-b", "--limit", "-n"), re.compile("[0-9]{1,7}")),
}
PRIVATE_OPTIONS = {"--body", "--scope", "--section", "--board-text", "--board-payload", "--recent-calls",
                  "--agent-model", "--agent-effort",
                  "--to", "--for", "--role", "--model", "--effort", "--files", "--head", "--step",
                  "--tests", "--gate", "--eta", "--verdict", "--worker", "--after", "--through"}
COVERAGE_FIELDS = {"state", "partial", "truncated", "semantic_status", "rerank_status", "parse_failures"}
# Earlier wrappers could record a flag value as the verb. Forward only
# identifiable commands to feedback, even when replaying old audit files.
PUBLIC_COMMANDS = {
    "search", "show", "refs", "map", "more", "ctx", "hist", "since", "diff", "blame",
    "index", "init", "status", "doctor", "hist-index", "hist-status", "session", "audit",
    "forget-logs", "semantic-check", "semantic", "semantic-worker-serve", "ws", "system",
    "serve", "history-serve", "workspace-serve", "system-serve", "stop", "help",
}
# BoardErrorCode and client-side validation/transport codes. Never promote a
# prefix from arbitrary user text or a nested diagnostic to an audit reason.
BOARD_ERROR_REASONS = frozenset({
    "board_api_mismatch", "board_initialization_required", "board_remote_unsupported",
    "board_unavailable", "budget_too_small", "claim_conflict", "daemon_busy",
    "daemon_reply_timeout", "daemon_unavailable", "database_locked", "internal_error",
    "invalid_actor", "invalid_authority", "invalid_body", "invalid_budget", "invalid_client",
    "invalid_command", "invalid_cursor", "invalid_duration", "invalid_kind", "invalid_limit",
    "invalid_metadata", "invalid_options", "invalid_origin", "invalid_path", "invalid_progress",
    "invalid_reference", "invalid_revision", "invalid_role", "invalid_scope", "invalid_state",
    "invalid_target", "invalid_verdict", "invalid_worker", "schema_newer", "stale_revision",
    "timed_out", "unknown_command", "usage", "workspace_unavailable",
})


def abbreviated(value: object, cap: int = 128) -> str:
    """Bound UTF-8 bytes, including an ellipsis when shortening text."""
    text = str(value)
    encoded = text.encode("utf-8")
    if len(encoded) <= cap:
        return text
    return encoded[:cap - 3].decode("utf-8", "ignore") + "…"


def error_prefix(value: object) -> str:
    match = re.match(r"\s*([a-z][a-z0-9_]{0,63}):", value if isinstance(value, str) else "")
    return match.group(1) + ":" if match else ""


def private_error_prefix(value: object) -> str:
    prefix = error_prefix(value)
    return prefix if prefix == "error:" or prefix[:-1] in BOARD_ERROR_REASONS else ""


def board_error_reason(error: object, stderr: str) -> str | None:
    """Accept typed codes or the leading CLI diagnostic, without parsing its payload."""
    if isinstance(error, dict):
        error = error.get("code")
    for value in (error, stderr):
        if not isinstance(value, str):
            continue
        message = value.strip().removeprefix("error: ").lstrip()
        code = message.partition(":")[0]
        if code == "database is locked":
            return "database_locked"
        if code in BOARD_ERROR_REASONS:
            return code
        if message.startswith(("unexpected argument ", "unrecognized subcommand ",
                               "the following required arguments ", "a value is required for ",
                               "invalid value ", "the argument ")):
            return "usage"
    return None


def audit_arguments(verb: str, args: list[str]) -> list[str]:
    if verb == "private":
        return []
    if verb not in BOARD_VERBS:
        return args
    if not args:
        return []
    if verb == "board" and len(args) == 1 and BOARD_REFERENCE.fullmatch(args[0]):
        return [args[0]]  # `board P7` reads as `board show P7`
    # Retain the subverb/kind and an ID, never titles, summaries, or body text.
    accepted = BOARD_SUBVERBS if verb == "board" else FEEDBACK_SUBVERBS
    structural = [args[0]] if args[0] in accepted else []
    if len(args) > 1 and BOARD_REFERENCE.fullmatch(args[1]):
        structural.append(args[1])
    return structural


def audit_options(verb: str, values: dict[str, str]) -> dict[str, str]:
    if verb == "private":
        return {}
    if verb in BOARD_VERBS:
        # A failed parse can put private free text in an otherwise public option.
        return {key: value for key, value in values.items()
                if key in BOARD_AUDIT_OPTIONS and BOARD_AUDIT_OPTIONS[key].fullmatch(value)}
    return {key: value for key, value in values.items()
            if key not in PRIVATE_OPTIONS | {"--session", "--client"}}


def tail_records(path: Path) -> list[dict]:
    """Read only a bounded tail; a partial first row is discarded."""
    try:
        with path.open("rb") as handle:
            handle.seek(0, 2)
            start = max(0, handle.tell() - AUDIT_TAIL_BYTES)
            handle.seek(start)
            data = handle.read(AUDIT_TAIL_BYTES)
        if start:
            data = data.split(b"\n", 1)[-1]
    except OSError:
        return []
    records = []
    for line in data.splitlines():
        try:
            record = json.loads(line)
        except (ValueError, UnicodeDecodeError):
            continue
        if isinstance(record, dict):
            records.append(record)
    return records


def _attachment_verb(record: dict, args: list[str]) -> str:
    verb = record.get("verb")
    if not isinstance(verb, str):
        return "private"
    if verb in BOARD_VERBS:
        return verb
    options = record.get("options", {})
    if (verb not in PUBLIC_COMMANDS or not isinstance(options, dict)
            or PRIVATE_OPTIONS.intersection(options)
            or any(arg in BOARD_VERBS or arg.partition("=")[0] in PRIVATE_OPTIONS for arg in args)):
        return "private"
    return verb


def recent_call(record: dict) -> dict:
    args = record.get("args")
    args = [arg for arg in args if isinstance(arg, str)] if isinstance(args, list) else []
    verb = _attachment_verb(record, args)
    args = audit_arguments(verb, args)
    coverage = record.get("coverage") if verb in PUBLIC_COMMANDS else None
    summary = {}
    if isinstance(coverage, dict):
        for member, fields in list(coverage.items())[:3]:
            if isinstance(fields, dict):
                summary[abbreviated(member, 40)] = {
                    key: abbreviated(value, 32) if isinstance(value, str) else value
                    for key, value in fields.items()
                    if key in COVERAGE_FIELDS and isinstance(value, (str, bool, int))
                }
    code = record.get("exit_code")
    prefix = error_prefix if verb in PUBLIC_COMMANDS else private_error_prefix
    reason = record.get("error_reason")
    recorded_prefix = (reason + ":" if isinstance(reason, str) and reason in BOARD_ERROR_REASONS
                       else prefix(record.get("error")) or prefix(record.get("stderr")) or None)
    return {"verb": verb, "args": [abbreviated(arg) for arg in args[:3]],
            "exit_code": code if type(code) is int and -(2**31) <= code < 2**31 else None,
            "error_prefix": recorded_prefix,
            "truncated": record.get("truncated") if isinstance(record.get("truncated"), bool) else None,
            "coverage": json.dumps(summary, separators=(",", ":"), ensure_ascii=False) if summary else None}


def recent_calls(log_roots: list[Path], actor: AuditActor) -> str:
    """The last five same-session calls, without output bodies, within 2 KiB."""
    records, seen = [], set()
    for root in log_roots:
        path = root / f"{audit_stem(actor.harness)}.jsonl"
        resolved = path.resolve()
        if resolved in seen:
            continue
        seen.add(resolved)
        records.extend(record for record in tail_records(path)
                       if AuditActor.from_record(record) == actor
                       and not str(record.get("verb", "")).startswith("hook:"))
    def order(record: dict) -> int:
        if type(record.get("ts_ns")) is int:
            return record["ts_ns"]
        try:
            return int(datetime.fromisoformat(str(record.get("ts", ""))).timestamp() * 1_000_000_000)
        except (ValueError, OverflowError, OSError):
            return 0
    records.sort(key=order)
    calls = [recent_call(record) for record in records[-RECENT_CALL_LIMIT:]]
    encode = lambda: json.dumps(calls, separators=(",", ":"), ensure_ascii=False)
    # Trim metadata first so the five most recent calls usually all survive.
    while len(encode().encode("utf-8")) > RECENT_CALL_BYTES:
        expanded = next((call for call in calls if call["coverage"] is not None), None)
        if expanded is not None:
            expanded["coverage"] = None
        else:
            next(call for call in calls if call["args"])["args"].pop()
    return encode()
