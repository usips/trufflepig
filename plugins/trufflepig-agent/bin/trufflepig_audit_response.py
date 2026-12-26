"""Extract audit metadata from compact CLI responses without changing delivery."""
import json
import re

LANES = ("semantic", "rerank")
# A cache-free handle is opaque. Match its live-source location column.
# Ranked rows can also point to history commits and changes.
HIT_ROW = re.compile(r"^([0-9a-f]{12}:\d+|read:path:\S+(?=\t[^\t]+:\d+-\d+(?:\t|$)))\t")
UNSEARCHED_COUNTS = (
    "unsearched", "current_source_unsearched", "walk_failures", "truncated_files",
    "live_read_failures", "live_walk_failures", "live_unscanned_files", "damaged_files",
)
# `next: SET@N`, `next: more SET@N (-n N raises the page size)`, `next: show read:H@B`,
# `next: show [--member M] path:FILE:A-B`.
NEXT_FOOTER = re.compile(r"^next: (?:(?:more|show) )?(?:--member \S+ )?(\S+)")


# `NAME[@WORKTREE] STATE[ (detail)][ → served from M index (…)][ truncated]`, where the
# fallback detail is free-form (`1 file differs`, `N files differ`, `no files differ`,
# `differences unknown`); any other coverage part (`file:X matched 0 …`, `lang:`,
# `filters`, `refs T sites …`) annotates.
MEMBER_PART = re.compile(
    r"^(?P<name>[A-Za-z0-9_-]{1,64}(?:@.+?)?) "
    r"(?P<state>complete|partial|warming|unavailable|timed[ _]out|not[ _]searched|unknown|parent_fallback)"
    r"(?P<rest>(?: (?:\(|→ served from |truncated\b).*)?)$")
ANNOTATION_PREFIXES = ("file:", "-file:", "lang:", "filters ", "refs ", "index ",
                       "router_fallback ", "cache_fallback ", "served from ")


def member_part(part: str) -> dict | None:
    """Audit fields of one member's coverage part, or None for an annotation."""
    match = MEMBER_PART.match(part)
    if not match:
        return None
    state, rest = match.group("state"), match.group("rest")
    if state in ("complete", "partial"):
        state = "searched"
    elif "→ served from " in rest:
        state = "parent_fallback"
    return {"member": match.group("name"), "state": state.replace(" ", "_"),
            "partial": match.group("state") == "partial" or state == "parent_fallback" and ") partial" in rest,
            "truncated": bool(re.search(r" truncated(?:$| \()", rest))}


def coverage_parts(summary: str) -> list[str]:
    """`; `-separated parts of a coverage line; separators inside parentheses, as in
    `scope home (warming; ws:all searches 3 members)`, stay within their part."""
    parts, depth, start = [], 0, 0
    for index, char in enumerate(summary):
        depth += (char == "(") - (char == ")")
        if depth == 0 and summary.startswith("; ", index):
            parts.append(summary[start:index])
            start = index + 2
    return [*parts, summary[start:]]


def next_cursor(line: str) -> str | None:
    """The bare cursor of a `next:` footer line, without its runnable verb or hint."""
    match = NEXT_FOOTER.match(line)
    return match.group(1) if match else None


def _lines_coverage(summary: str, response: dict) -> None:
    lanes, single, members = {}, {}, []
    ambiguous = False
    for part in coverage_parts(summary):
        key, _, detail = part.partition(" ")
        member = member_part(part)
        # Lane summaries follow the coverage they qualify. A trailing
        # "semantic unavailable" could also describe a member named semantic.
        status, _, reason = detail.partition(" ")
        lane_status = status in ("partial", "unavailable") and bool(members or single)
        if key in LANES and detail and (not member or lane_status):
            if member and members and "unsearched" in reason:
                members.append(member)
                continue
            if member and members and "stateless current-source mode" not in reason:
                response.setdefault("ambiguous_lanes", {})[key] = status
            lanes[f"{key}_status"] = status
            if reason:
                lanes[f"{key}_reason"] = reason.strip("()")
        elif member:
            members.append(member)
        elif key == "scope":
            response["scope"] = detail
        elif part == "absence=not_proven":
            response["absence"] = "not_proven"
            single["absence"] = "not_proven"
        elif part == "worktree index warming":
            single["state"] = "parent_fallback"
        elif re.fullmatch(r"indexed \d+/\d+|current source \(\d+ read, \d+ prefiltered, \d+ walked\)", part):
            single["state"] = "searched"
        elif key in ("excluded", "endpoint"):
            continue
        elif key in ("walk_failures", "parse_failures", "truncated") and detail.isdecimal() and len(detail) <= 20:
            single["truncated_files" if key == "truncated" else key] = int(detail)
        elif key == "partial":
            single["partial"] = True
        elif part:
            response.setdefault("annotations", []).append(part)
            if not part.startswith(ANNOTATION_PREFIXES) and not part[0].isdigit():
                ambiguous = True
    if members:
        # A workspace prints the worst lane, not a result for every member.
        # Exact per-member states arrive separately in the hidden lanes footer.
        if len(members) == 1:
            members[0]["issues"] = lanes
        if ambiguous:
            members.append({"member": "?", "state": None})
        response["coverage"] = members
    else:
        if ambiguous:
            single["state"] = None
        response["coverage"] = {**single, **lanes}


def parse_lines_response(stdout: bytes) -> dict:
    """Rebuild the audit fields of a tab-separated CLI page."""
    response, hits = {}, []
    lines = stdout.decode("utf-8", "replace").split("\n")
    for index, line in enumerate(lines):
        if line.startswith("next: "):
            response["next"] = next_cursor(line)
        elif line.startswith("verified: "):
            # A source page has zero hit rows even when it has a cursor.
            response["hits"] = []
        elif line == "truncated: true":
            response["truncated"] = True
        elif (line.startswith("error: ") and 0 < index < len(lines) - 1
              and re.match(r"^(?:path:|#[1-9]\d*$)", lines[index - 1])
              and lines[index + 1] == "verified: false"):
            response.setdefault("reads", []).append({"error": line.removeprefix("error: ")})
        elif "coverage" not in response:
            if line.startswith("coverage: "):
                _lines_coverage(line[len("coverage: "):], response)
            elif match := HIT_ROW.match(line):
                hits.append({"handle": match[1]})
    if hits or "coverage" in response:
        response["hits"] = hits
    return response


def split_lanes(stdout: bytes) -> tuple[bytes, dict]:
    """Separate a page from its final `lanes: {...}` line, which only the audit reads."""
    body = stdout[:-1] if stdout.endswith(b"\n") else stdout
    start = body.rfind(b"\n") + 1
    if not body.startswith(b"lanes: {", start):
        return stdout, {}
    try:
        lanes = json.loads(body[start + len(b"lanes: "):])
    except (ValueError, UnicodeDecodeError):
        return stdout, {}
    return stdout[:start], lanes if isinstance(lanes, dict) else {}


def first_read_error(response: dict) -> str:
    """The first explicit failure of a multi-path show, in request order."""
    reads = response.get("reads")
    if isinstance(reads, list):
        for read in reads:
            if isinstance(read, dict) and isinstance(read.get("error"), str):
                return read["error"]
    return ""


def _partial(fields: dict) -> bool:
    """Recognize indexed, cache-free and compact cache-free source omissions."""
    current = fields.get("current_source")
    worktree = fields.get("worktree_reextraction")
    return (
        fields.get("partial") is True
        or fields.get("complete") is False
        or fields.get("absence") == "not_proven"
        or fields.get("unsearched_unknown") is True
        or any(isinstance(fields.get(key), int) and fields[key] > 0 for key in UNSEARCHED_COUNTS)
        or isinstance(current, dict) and (current.get("complete") is False or current.get("unsearched_unknown") is True)
        or isinstance(worktree, dict) and worktree.get("status") == "incomplete"
    )


def incomplete_coverage(coverage: dict) -> bool:
    """Explicit source or result omissions, independent of optional model lanes."""
    return any(
        fields.get("partial") is True or fields.get("truncated") is True
        or fields.get("state") not in (None, "unknown", "searched")
        for fields in coverage.values() if isinstance(fields, dict)
    )


def _lane_fields(fields: dict, states: dict) -> None:
    """Normalize both JSON coverage and the lines renderer's per-member footer."""
    for lane in LANES:
        status = states.get(f"{lane}_status", states.get(lane))
        if not isinstance(status, str):
            continue
        reason = states.get(f"{lane}_reason")
        if isinstance(reason, str) and ("model_dir" in reason or "not configured" in reason):
            status = "unconfigured"
        fields[f"{lane}_status"] = status
        fields[f"{lane}_reason"] = reason[:120] if isinstance(reason, str) and status != "ready" else None
    if type(states.get("rerank_window")) is int:
        fields["rerank_window"] = states["rerank_window"]


def _member_summary(row: dict, issues: dict, *, single: bool = False) -> dict:
    partial = _partial(row) or _partial(issues)
    state = row.get("state")
    if single and "state" not in row:
        current = row.get("current_source")
        if (partial or row.get("complete") is True or type(row.get("indexed_files")) is int
                or isinstance(current, dict) and current.get("complete") is True):
            state = "searched"
    fields = {
        "state": state,
        "partial": partial,
        "truncated": row.get("truncated") is True,
    }
    if issues.get("parse_failures"):
        fields["parse_failures"] = issues["parse_failures"]
    _lane_fields(fields, issues)
    return fields


def coverage_summary(response: dict, lanes: dict | None = None) -> dict:
    """Keep exact lane outcomes keyed by member and optional worktree label."""
    coverage = response.get("coverage")
    summary = {}
    if isinstance(coverage, list):
        for row in coverage:
            if not isinstance(row, dict) or not isinstance(row.get("member"), str):
                summary["?"] = {"state": None}
                continue
            name = row["member"]
            if isinstance(row.get("worktree"), str):
                name += "@" + row["worktree"]
            # Indexed responses nest lane fields in issues, cache-free pages
            # in coverage. A compact cache-free digest flattens source coverage.
            issues = row.get("issues", row.get("coverage"))
            summary[name] = _member_summary(row, issues if isinstance(issues, dict) else row)
    elif isinstance(coverage, dict):
        summary["root"] = _member_summary(coverage, coverage, single=True)
    for member, states in (lanes or {}).items():
        if isinstance(states, dict):
            _lane_fields(summary.setdefault(member, {}), states)
    ambiguous = response.get("ambiguous_lanes")
    if isinstance(ambiguous, dict) and not incomplete_coverage(summary):
        for name, status in ambiguous.items():
            if not any(isinstance(fields, dict) and fields.get(name) == status
                       for fields in (lanes or {}).values()):
                summary.setdefault(name, {"state": None})
    return summary
