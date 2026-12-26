"""Aggregate wrapper audit events without copying arguments, paths or error text."""
from __future__ import annotations

import hashlib
import os
from collections import Counter, defaultdict

from trufflepig_audit_response import incomplete_coverage
from trufflepig_board_audit import BOARD_ERROR_REASONS
from trufflepig_runtime import identity_source

DISCOVERY_VERBS = {"search", "refs", "map"}
FOLLOW_UP_VERBS = {"show", "ctx", "more"}
# Unknown first words can contain user input.
COMMANDS = DISCOVERY_VERBS | FOLLOW_UP_VERBS | {
    "index", "init", "status", "doctor", "hist-index", "hist-status", "hist", "since", "diff",
    "blame", "session", "audit", "forget-logs", "semantic-check", "semantic", "semantic-worker-serve",
    "ws", "system", "board", "board-serve", "feedback", "serve", "history-serve", "workspace-serve",
    "system-serve", "stop", "help",
}
HOOKS = {"hook:pending", "hook:bye", "hook:steer"}


def verb_label(record: dict) -> str:
    verb = str(record.get("verb", ""))
    if verb in COMMANDS or verb in HOOKS:
        return verb
    return "hook:other" if verb.startswith("hook:") else "other"


def failed(record: dict) -> bool:
    # A steering block uses exit 2 to communicate an intentional policy decision.
    if record.get("verb") == "hook:steer" and record.get("status") == "block":
        return False
    return (record.get("exit_code") not in (None, 0) or "error" in record.get("signals", [])
            or record.get("status") == "error")


def hit_count(record: dict) -> int | None:
    if failed(record):
        return None
    hits = record.get("hits")
    if type(hits) is int and hits >= 0:
        return hits
    return 0 if "no_hits" in record.get("signals", []) else None


def coverage_status(record: dict) -> str:
    coverage = record.get("coverage") or {}
    if "incomplete_miss" in record.get("signals", []) or incomplete_coverage(coverage):
        return "incomplete"
    if coverage and all(member.get("state") == "searched" and member.get("partial") is False
                        for member in coverage.values()):
        return "complete"
    return "unknown"


def timing(records: list[dict]) -> dict:
    """Nearest-rank percentiles, excluding stages without a measurement."""
    result = {}
    for field in ("elapsed_ms", "notice_ms", "total_ms"):
        values = sorted(r[field] for r in records if type(r.get(field)) is int and r[field] >= 0)
        if values:
            n = len(values)
            result[field] = {"samples": n, "p50": values[(n - 1) // 2], "p95": values[(95 * n - 1) // 100]}
    return result


def metrics(records: list[dict], verb: str) -> dict:
    reasons = Counter()
    for record in records:
        if failed(record):
            reason = record.get("error_reason")
            reasons[reason if isinstance(reason, str) and reason in BOARD_ERROR_REASONS else "unknown"] += 1
    row = {"calls": len(records), "errors": reasons.total(), "successful": len(records) - reasons.total(),
           "error_reasons": dict(reasons), "timing": timing(records)}
    if verb in DISCOVERY_VERBS:
        misses = Counter()
        positive = incomplete = 0
        for record in records:
            hits = hit_count(record)
            if hits is None:
                continue
            coverage = coverage_status(record)
            incomplete += coverage == "incomplete"
            if hits == 0:
                misses[coverage] += 1
            else:
                positive += 1
        row.update(with_hits=positive, no_hits=misses.total(), incomplete=incomplete,
                   unknown_hits=row["successful"] - positive - misses.total(),
                   incomplete_misses=misses["incomplete"], unknown_misses=misses["unknown"],
                   complete_misses=misses["complete"])
    return row


def by_verb(records: list[dict]) -> dict:
    groups = defaultdict(list)
    for record in records:
        groups[verb_label(record)].append(record)
    return {verb: metrics(group, verb) for verb, group in sorted(groups.items())}


def query_type(record: dict) -> str:
    words = [word for arg in record.get("args", []) for word in arg.split()]
    if not words:
        return "unknown"
    if "kind:file" in words:
        return "filename"
    for word in words:
        if word.startswith("re:"):
            return "regex"
        if word.startswith("sym:"):
            return "sym"
    filters = ("file:", "-file:", "lang:", "kind:", "in:", "ws:")
    return "filters" if all(word.startswith(filters) for word in words) else "plain"


def project_key(record: dict) -> str:
    """Group by explicit root or invocation directory using the wrapper's directory key."""
    key = record.get("project")
    if isinstance(key, str) and len(key) == 12 and all(ch in "0123456789abcdef" for ch in key):
        return key
    root = (record.get("options") or {}).get("--root", "")
    path = os.path.join(record.get("cwd") or "", root)
    return hashlib.sha256(os.path.normpath(path).encode()).hexdigest()[:12] if path else "unknown"


def search_breakdown(records: list[dict]) -> list[dict]:
    groups = defaultdict(list)
    for record in records:
        if record.get("verb") == "search" and not record.get("malformed"):
            groups[project_key(record), query_type(record), identity_source(record)].append(record)
    return [{"project": project, "query_type": kind, "identity_source": source, **metrics(group, "search")}
            for (project, kind, source), group in sorted(groups.items())]
