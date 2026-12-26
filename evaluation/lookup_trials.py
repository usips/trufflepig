"""Matched first-lookup policies over frozen, labeled navigation tasks."""

import math
import re
from statistics import median

from replay import source_path

WORKFLOW = "ranked-lookups-v1"
ARMS = ("symbol", "regex", "plain")


def schedule(tasks):
    """Rotate first position across tasks without consulting relevance or results."""
    trials, excluded = [], []
    for task in tasks:
        match = re.fullmatch(r"sym:([A-Za-z_]\w*)", task["query"], re.ASCII)
        if not match or task.get("requires_ctx"):
            excluded.append(dict(task_id=task["id"], reason="requires a bare sym:NAME without ctx"))
            continue
        name = match[1]
        queries = dict(symbol=task["query"], regex="re:" + name, plain=name)
        offset = len(trials) // len(ARMS) % len(ARMS)
        for arm in ARMS[offset:] + ARMS[:offset]:
            trials.append(dict(task, query_type=arm, query=queries[arm]))
    if not trials:
        raise ValueError("no bare sym:NAME tasks without ctx in this manifest")
    return trials, excluded


def labeled_lines(root, relevant):
    """Retain the exact labeled bytes on each line even when a label spans lines."""
    for span in relevant:
        source = source_path(root, span["path"]).read_bytes()
        start = span["start"]
        number = source.count(b"\n", 0, start) + 1
        for part in source[start:span["end"]].splitlines(keepends=True):
            yield dict(path=span["path"], line=number, start=start, end=start + len(part))
            start += len(part)
            number += 1


def score(record):
    events = record["events"]
    paths = {span["path"] for span in record["task"]["relevant"]}
    hits = events[0]["identities"]
    opened = {}
    seconds = 0
    first = None
    for event in events:
        seconds += event["usage"]["elapsed_seconds"]
        if event["verified_path"]:
            # Continuations share their original search handle.
            opened.setdefault(event["identities"][0]["handle"], event["verified_path"])
        if event["first_verified_line"]:
            first = event["sequence"]
            break
    return dict(first_file_correct=hits[0]["path"] in paths if hits else None,
                first_open_correct=next(iter(opened.values())) in paths if opened else None,
                wrong_file_opens=sum(path not in paths for path in opened.values()),
                extra_calls_spent=max(0, (first or len(events)) - 2),
                calls_to_first_verified_line=first,
                seconds_to_first_verified_line=seconds if first else None,
                first_line_censored=first is None)


def latency(samples):
    ordered = sorted(samples)
    return dict(observed=len(ordered), median_seconds=median(ordered) if ordered else None,
                p95_seconds=ordered[math.ceil(0.95 * len(ordered)) - 1] if ordered else None)


def arm_summary(records):
    metrics = [r["metrics"] for r in records]
    searches = [r["events"][0] for r in records]
    top = sum(m["first_file_correct"] is True for m in metrics)
    return dict(
        tasks=len(records), first_file_correct=top, first_file_accuracy=top / len(records),
        no_first_file=sum(m["first_file_correct"] is None for m in metrics),
        first_open_correct=sum(m["first_open_correct"] is True for m in metrics),
        no_verified_open=sum(m["first_open_correct"] is None for m in metrics),
        wrong_file_opens=sum(m["wrong_file_opens"] for m in metrics),
        extra_calls_spent=sum(m["extra_calls_spent"] for m in metrics),
        search=latency(s["usage"]["elapsed_seconds"] for s in searches if s["complete_delivery"]),
        search_censored=sum(not s["complete_delivery"] for s in searches),
        search_errors=sum(s["status"] != "ok" for s in searches),
        search_truncated=sum(bool(s["truncated"]) for s in searches),
        first_verified_line=latency(m["seconds_to_first_verified_line"]
                                    for m in metrics if not m["first_line_censored"]),
        first_line_censored=sum(m["first_line_censored"] for m in metrics),
        incomplete_evidence=sum(r["outcome"]["status"] != "complete" for r in records),
        incomplete_delivery=sum(any(not e["complete_delivery"] for e in r["events"]) for r in records),
        token_cost_censored=sum(r["outcome"]["usage"]["token_cost_censored"] for r in records),
    )


def compare(pairs, baseline):
    deltas = []
    symbol_only = baseline_only = neither = 0
    for pair in pairs:
        symbol = pair["symbol"]["seconds_to_first_verified_line"]
        control = pair[baseline]["seconds_to_first_verified_line"]
        if symbol is not None and control is not None:
            deltas.append(symbol - control)
        elif symbol is not None:
            symbol_only += 1
        elif control is not None:
            baseline_only += 1
        else:
            neither += 1
    return dict(both=len(deltas), symbol_only=symbol_only, baseline_only=baseline_only,
                neither=neither, median_symbol_minus_baseline_seconds=median(deltas) if deltas else None)


def summarize(project, records):
    pairs = {}
    by_arm = {arm: [] for arm in ARMS}
    for record in records:
        task, arm = record["task"], record["query_type"]
        pair = pairs.setdefault(task["task_id"], {})
        if arm in pair:
            raise ValueError("duplicate lookup trial")
        pair[arm] = record["metrics"]
        by_arm[arm].append(record)
    if not pairs or any(pair.keys() != by_arm.keys() for pair in pairs.values()):
        raise ValueError("missing lookup trial")
    return dict(workflow_version=WORKFLOW, label="paired ranked lookup replay",
                by_project_query={project: {arm: arm_summary(group) for arm, group in by_arm.items()}},
                comparisons={arm: compare(pairs.values(), arm) for arm in ("regex", "plain")})
