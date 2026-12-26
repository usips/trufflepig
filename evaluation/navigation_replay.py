#!/usr/bin/env python3
"""Replay bounded navigation over frozen source with oracle or ranked selection."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.parse import unquote_to_bytes, urlsplit

import lookup_trials
from records import WORKFLOW_VERSION, EventRecord, OutcomeRecord, TaskRecord, UsageRecord, record_dict
from replay import source_path, verify_snapshot

BUDGET = 600
MAX_PAGES = 3
MAX_CALLS = 8
LABEL = "oracle-assisted navigation replay"


def overlap(left, right):
    return (left["path"] == right["path"] and left["start"] < right["end"]
            and right["start"] < left["end"])


def identity(hit):
    return {key: hit[key] for key in ("file", "start_line", "end_line", "path", "revision", "start", "end", "handle")
            if key in hit}


def decoded_hit(hit):
    return {**hit, "path": os.fsdecode(unquote_to_bytes(hit["path"]))}


def located_hit(root, hit):
    """Map compact line locators to frozen-corpus byte spans for oracle selection."""
    uri = urlsplit(hit["file"])
    if uri.scheme != "file" or uri.netloc or uri.query or uri.fragment:
        raise ValueError("invalid search file URI")
    path = Path(os.fsdecode(unquote_to_bytes(uri.path))).relative_to(root)
    source = source_path(root, str(path)).read_bytes()
    lines = source.splitlines(keepends=True)
    start, end = hit["start_line"], hit["end_line"]
    if not 1 <= start <= end <= len(lines):
        raise ValueError("search line span outside frozen source")
    return dict(path=str(path), start=sum(map(len, lines[:start-1])),
                end=sum(map(len, lines[:end])))


def exact_counter():
    try:
        import tiktoken
    except ImportError:
        return None
    tokenizer = tiktoken.get_encoding("o200k_base")
    return lambda text: len(tokenizer.encode_ordinary(text))


class CommandRunner:
    """Run ordinary CLI requests; captured pipe delivery is local to this runner."""

    def __init__(self, binary, root, cache, counter=None):
        self.prefix = [str(binary), "--root", str(root), "--cache", str(cache),
                       "--no-workspace", "--no-daemon", "--json", "--budget", str(BUDGET)]
        self.counter = counter

    def __call__(self, operation, argument):
        started = time.perf_counter()
        try:
            result = subprocess.run(self.prefix + [operation, argument],
                                    capture_output=True, check=False, timeout=30)
            stdout, stderr, code, complete = result.stdout, result.stderr, result.returncode, True
        except subprocess.TimeoutExpired as error:
            stdout, stderr, code, complete = error.stdout or b"", error.stderr or b"", None, False
        elapsed = time.perf_counter() - started
        try:
            text = stdout.decode("utf-8")
        except UnicodeDecodeError:
            text = None
        try:
            response = json.loads(text) if text is not None else None
            if not isinstance(response, dict):
                raise ValueError("response is not an object")
        except ValueError:
            response = {"status": "invalid_response"}
        tokens = self.counter(text) if self.counter and text is not None else None
        status = response.get("status", "ok" if code == 0 else "error")
        if code and status == "ok":
            status = "error"
        if not complete:
            status = "timeout"
        if tokens is not None and tokens > BUDGET:
            status = "budget_exceeded"
        usage = UsageRecord(1, len(stdout), len(stderr), elapsed,
                            tokens, "o200k_base" if tokens is not None else None,
                            not complete or tokens is None)
        return response, status, complete, usage


def combined_usage(events):
    usages = [event.usage for event in events]
    known = all(item.output_tokens is not None for item in usages)
    return UsageRecord(len(events), sum(u.stdout_bytes for u in usages),
                       sum(u.stderr_bytes for u in usages), sum(u.elapsed_seconds for u in usages),
                       sum(u.output_tokens for u in usages) if known else None,
                       "o200k_base" if known else None,
                       any(u.token_cost_censored for u in usages))


def verified_lines(root, response, expected):
    """Credit only emitted original bytes at the selected immutable revision."""
    if (response.get("verified") is not True or not response.get("revision")
            or response.get("revision") != expected.get("revision")
            or response.get("path") != expected.get("path")):
        return []
    path = decoded_hit(response)["path"]
    source = source_path(root, path).read_bytes()
    spans = []
    for line in response.get("lines", []):
        start, end = line["start"], line["end"]
        if not 0 <= start < end <= len(source):
            continue
        data = source[start:end]
        if line.get("encoding") == "utf8":
            try:
                valid = data.decode("utf-8") == line.get("text")
            except UnicodeDecodeError:
                valid = False
        elif line.get("encoding") == "byte-escaped":
            valid = "".join(chr(b) if 0x20 <= b <= 0x7e and b != 92
                            else f"\\x{b:02x}" for b in data) == line.get("text")
        else:
            valid = False
        if valid:
            spans.append(dict(path=path, start=start, end=end))
    return spans


def fully_covered(label, spans):
    end = label["start"]
    for span in sorted((s for s in spans if s["path"] == label["path"]),
                       key=lambda s: s["start"]):
        if span["start"] <= end:
            end = max(end, span["end"])
    return end >= label["end"]


def read_selected(root, selected, response):
    # Compact discovery omits revisions. Pin the first verified read, then
    # require continuations to match both that revision and the selected path.
    expected = selected
    if "revision" not in selected:
        if not response.get("path") or decoded_hit(response)["path"] != located_hit(root, selected)["path"]:
            return selected, []
        expected = {**selected, "path": response["path"], "revision": response.get("revision")}
    lines = verified_lines(root, response, expected)
    return (expected if lines else selected), lines


def navigate(task, root, runner, *, ranked=False):
    relevant = task["relevant"]
    targets = list(lookup_trials.labeled_lines(root, relevant))
    events, discovered, evidence, pending, attempted = [], set(), [], [], set()
    pages, rank, context_ok = 0, 0, not task.get("requires_ctx", False)
    next_page, source_next, selected = None, None, None
    first_cost, complete_cost, reason = None, None, "exhausted"
    operation, argument = "search", task["query"]
    while len(events) < MAX_CALLS:
        response, status, delivered, usage = runner(operation, argument)
        accepted = delivered and status == "ok"
        hits = response.get("hits", []) if accepted and operation in ("search", "more") else []
        ranks = list(range(rank + 1, rank + len(hits) + 1))
        rank += len(hits)
        identities = [identity(hit) for hit in hits]
        if operation in ("search", "more"):
            pages += 1
            next_page = response.get("next") if accepted else None
            for hit, emitted in zip(hits, identities):
                location = located_hit(root, hit)
                emitted["path"] = location["path"]
                matching = {i for i, span in enumerate(relevant) if overlap(location, span)}
                discovered.update(matching)
                if (ranked or matching) and hit.get("handle"):
                    pending.append(hit)
        if selected and operation in ("show", "ctx"):
            identities.append(identity(selected))
        lines = []
        if operation == "ctx":
            context_ok = accepted and bool(response.get("relationships")) and not response.get("truncated")
        if operation == "show":
            if accepted:
                selected, lines = read_selected(root, selected, response)
            evidence.extend(lines)
            source_next = response.get("next") if lines else None
        first = next((target for line in lines for target in targets
                      if overlap(line, target) and fully_covered(target, evidence)), None)
        events.append(EventRecord(task["id"], len(events) + 1, operation, status,
                                  delivered, usage, identities, ranks,
                                  response.get("coverage"), response.get("truncated", False),
                                  verified_path=lines[0]["path"] if lines else None,
                                  first_verified_line=first))
        count = sum(fully_covered(span, evidence) for span in relevant)
        cost = combined_usage(events)
        if count and first_cost is None and not cost.token_cost_censored:
            first_cost = cost.output_tokens
        if count == len(relevant) and context_ok:
            reason = "complete_evidence"
            complete_cost = cost.output_tokens if not cost.token_cost_censored else None
            break
        if selected and not context_ok and ("ctx", selected["handle"]) not in attempted:
            operation, argument = "ctx", selected["handle"]
        elif source_next and ("show", source_next) not in attempted:
            operation, argument = "show", source_next
        else:
            source_next = None
            pending = [hit for hit in pending if ("show", hit["handle"]) not in attempted
                       and (ranked or any(overlap(located_hit(root, hit), span)
                                          and not fully_covered(span, evidence) for span in relevant))]
            if pending:
                selected = pending.pop(0)
                operation, argument = "show", selected["handle"]
            elif next_page and pages < MAX_PAGES:
                operation, argument = "more", next_page
            else:
                reason = "page_limit" if next_page else "exhausted"
                break
        attempted.add((operation, argument))
    else:
        reason = "call_limit"
    count = sum(fully_covered(span, evidence) for span in relevant)
    usage = combined_usage(events)
    outcome = OutcomeRecord(task["id"], len(discovered), count, len(relevant), context_ok,
                            "complete" if reason == "complete_evidence" else "incomplete", reason,
                            usage, first_cost, complete_cost,
                            reason != "complete_evidence" or usage.token_cost_censored)
    workflow = lookup_trials.WORKFLOW if ranked else WORKFLOW_VERSION
    return dict(task=record_dict(TaskRecord(task["id"], task["query"], relevant,
                                          task.get("snapshot", {}), task.get("requires_ctx", False),
                                          workflow_version=workflow)),
                events=[record_dict(event) for event in events], outcome=record_dict(outcome))


def replay_navigation(manifest_path, binary, *, paired_lookups=False):
    manifest = json.loads(manifest_path.read_text())
    root = (manifest_path.parent / manifest["root"]).resolve()
    verify_snapshot(root, manifest)
    scratch = Path(__file__).resolve().parents[1] / "target"
    scratch.mkdir(parents=True, exist_ok=True)
    records, excluded = [], []
    tasks = manifest["tasks"]
    if paired_lookups:
        tasks, excluded = lookup_trials.schedule(tasks)
    with tempfile.TemporaryDirectory(prefix="navigation-eval-", dir=scratch) as cache:
        indexed = subprocess.run([str(binary), "--root", str(root), "--cache", cache,
                                  "--no-workspace", "--no-daemon", "index"], capture_output=True, timeout=120)
        if indexed.returncode:
            raise RuntimeError("Trufflepig index failed")
        runner = CommandRunner(binary, root, cache, exact_counter())
        for task in tasks:
            verify_snapshot(root, manifest)
            record = navigate({**task, "snapshot": manifest["snapshot"]}, root, runner,
                              ranked=paired_lookups)
            if paired_lookups:
                record.update(query_type=task["query_type"], metrics=lookup_trials.score(record))
            records.append(record)
    verify_snapshot(root, manifest)
    report = dict(schema_version=1, workflow_version=WORKFLOW_VERSION, label=LABEL,
                  budget_tokens=BUDGET, maximum_pages=MAX_PAGES, maximum_calls=MAX_CALLS,
                  label_scope="authored fixtures; no agent effectiveness claims", records=records)
    if paired_lookups:
        report.update(lookup_trials.summarize(manifest.get("project", root.name), records),
                      excluded=excluded)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path,
                        default=Path(__file__).parent / "manifests/fixtures.json")
    parser.add_argument("--trufflepig", type=Path, required=True)
    parser.add_argument("--paired-lookups", action="store_true",
                        help="compare symbol, regex and plain searches with ranked opens")
    args = parser.parse_args()
    try:
        report = replay_navigation(args.manifest.resolve(), args.trufflepig.resolve(),
                                   paired_lookups=args.paired_lookups)
    except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"navigation evaluation failed: {error}\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
