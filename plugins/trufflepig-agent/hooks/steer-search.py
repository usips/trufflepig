#!/usr/bin/env python3
"""PreToolUse/PostToolUse hook: steer shell searches toward trufflepig-agent.

Usage: steer-search.py <claude|kimi|muse>   (hook JSON payload on stdin)

Applies only inside checkouts of registered trufflepig workspace members
(`~/.config/trufflepig/workspaces.toml`), under a `trufflepig.workspace.toml`, or
in a Git root with a default index cache, linked worktrees included. Each shell search is classified (definition, body,
outline, references, regex, concept, files); pipe filters, log/output files,
other revisions, filesystem `find` actions, and paths outside the checkout are
never steered. Source reads remain observable without advice. Modes
(TRUFFLEPIG_AGENT_STEER, else `steer.<harness>` in agent-runtime.json, else
claude=nudge, kimi/muse=block, unhooked harnesses=off):
  off     do nothing;
  nudge   allow, then add the equivalent trufflepig-agent command as context
          (Claude: PostToolUse additionalContext; others: stdout) once per
          actor, checkout and equivalent lookup while the tip is recent;
  block   deny until any trufflepig-agent call from this directory in the last
          45 minutes, then allow (the original Kimi/Muse behavior);
  strict  deny definition/body/outline/references searches with the equivalent
          command unless a trufflepig call from this checkout returned no hits
          or failed in the last 10 minutes, or the command carries
          `# tp-fallback: reason`; nudge the remaining classes.
Outside `off`, a trufflepig-agent call piped or chained with other programs gets a
tip, and (Claude) a PreToolUse `Agent` call whose brief tells the subagent to grep
gets lead-facing context. PreToolUse search decisions are appended to the agent
audit log as verb "hook:steer".
"""
from __future__ import annotations

import json
import os
import re
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import trufflepig_advice as advice  # noqa: E402
import trufflepig_checkout as checkout  # noqa: E402
import trufflepig_classify as classifier  # noqa: E402
import trufflepig_identity as identity  # noqa: E402
import trufflepig_shell as shell  # noqa: E402
import trufflepig_steer as policy  # noqa: E402

GREP_TOOLS = re.compile(r"^(grep|ripgrep|rg|search_files)$", re.I)
GLOB_TOOLS = re.compile(r"^(glob|find_files|list_files)$", re.I)
SHELL_TOOLS = re.compile(r"^(bash|shell|run_command|execute|terminal)$", re.I)
AGENT_TOOLS = re.compile(r"^(agent|task)$", re.I)


def claude_output(event: str, **fields) -> None:
    sys.stdout.write(json.dumps({"hookSpecificOutput": {"hookEventName": event, **fields}}) + "\n")


def message_for(searches: list[classifier.Search], owner: checkout.IndexedRoot, blocked: bool,
                mode: str = "strict") -> str:
    if not blocked:
        return "\n".join(f"Next {search.kind} lookup -> {search.hint}" for search in searches)
    lines = [f"{owner.member} is indexed by trufflepig. Run the equivalent instead."]
    for search in searches[:3]:
        lines.append(f"- {search.kind} search `{search.pattern[:80]}` -> {search.hint}")
    if mode == "block":
        lines.append("Ordinary search is allowed again after one trufflepig-agent call from this directory.")
    else:
        lines.append("If trufflepig returns nothing useful, retry the grep with a trailing "
                     "`# tp-fallback: <reason>` comment.")
    return "\n".join(lines)


def advise(harness: str, event: str, message: str) -> None:
    if harness == "claude":
        claude_output(event, additionalContext=message)
    else:
        sys.stdout.write(message + "\n")


def fresh_lookups(actor, root, searches, *, claim):
    """Remember only the distinct suggestions that fit this message."""
    fresh = []
    for search in searches:
        if policy.first_tip(actor, root, search.hint, claim=claim):
            fresh.append(search)
            if len(fresh) == 3:
                break
    return fresh


def audit_identity(actor: tuple[str, str, str]) -> dict:
    """Keep the observed parent session distinct from the wrapper's effective actor."""
    harness, origin, agent = actor
    observed = bool(origin and harness in {"claude", "kimi", "muse"})
    session = os.environ.get("TRUFFLEPIG_SESSION") if observed else None
    if not session and harness == "claude" and identity.identity_rewrite_enabled():
        session = identity.subagent_session(origin, agent)
    return {"session": session or origin or None,
            "identity_source": "observed" if observed else "unknown",
            "origin_harness": harness if observed else None,
            "origin_session": origin if observed else None}


def agent_brief(tool_input: dict, actor: tuple[str, str, str], cwd: Path) -> None:
    """Only an explicit lookup request can add a command to a worker's brief.
    A grep instruction is advice to the lead and leaves the prompt unchanged."""
    prompt = tool_input.get("prompt")
    if not isinstance(prompt, str):
        return
    requested = advice.LOOKUP_LINE.findall(prompt)
    grep = advice.grep_brief(prompt)
    if not requested and not grep:
        return
    owner = checkout.indexed_checkout(cwd)
    if not owner:
        return
    if requested:
        if len(requested) != 1 or "```" in prompt or "trufflepig-agent search" in prompt or tool_input.get("resume"):
            return
        lookup = advice.brief_lookup(requested[0], cwd, owner.checkout)
        if lookup:
            # Each explicit handoff needs its own copy, even when another worker
            # received the same suggestion. Normal permission evaluation still applies.
            text = f"Consider `{lookup}` for your first lookup. Check coverage before relying on hits."
            claude_output("PreToolUse", additionalContext=f"Included `{lookup}` in the worker brief.",
                          updatedInput={**tool_input, "prompt": f"{prompt}\n\n{text}"})
        return
    phrase, target = grep
    lookup = advice.brief_lookup(target, cwd, owner.checkout)
    if policy.first_tip(actor, owner.checkout, "brief:" + (lookup or "generic")):
        advise("claude", "PreToolUse", advice.grep_brief_tip(phrase, owner.member, lookup))


def glob_command(pattern: str, path: str) -> str:
    """The `find` equivalent of a file-glob tool call: fixed leading components of
    the pattern extend the search root, and its last component is the name."""
    parts = pattern.split("/")
    fixed = []
    for part in parts[:-1]:
        if any(ch in part for ch in "*?[{"):
            break
        fixed.append(part)
    root = os.path.join(path, *fixed) if fixed else path
    return f"find {classifier.quote(root)} -name {classifier.quote(parts[-1] or '*')}"


def steer() -> int:
    harness = sys.argv[1] if len(sys.argv) > 1 else "unknown"
    mode = policy.steering_mode(harness)
    if mode == "off":
        return 0
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return 0
    if not isinstance(payload, dict):
        return 0
    event = str(payload.get("hook_event_name") or "PreToolUse")
    tool = str(payload.get("tool_name") or payload.get("tool") or payload.get("name") or "")
    tool_input = payload.get("tool_input") or payload.get("input") or payload.get("arguments") or {}
    if not isinstance(tool_input, dict):
        tool_input = {}
    cwd = Path(payload.get("cwd") or os.getcwd()).resolve()
    session = payload.get("session_id") or payload.get("sessionId")
    agent = payload.get("agent_id") or payload.get("agentId")
    session = session if isinstance(session, str) and session.strip() else ""
    agent = agent if isinstance(agent, str) and agent.strip() else ""
    actor = (harness, session, agent)

    if AGENT_TOOLS.match(tool):
        if harness == "claude" and event == "PreToolUse":
            agent_brief(tool_input, actor, cwd)
        return 0
    if GREP_TOOLS.match(tool):
        if tool_input.get("multiline"):
            return 0
        pattern = str(tool_input.get("pattern") or tool_input.get("query") or "")
        filters = "".join(f" --{name} {classifier.quote(str(tool_input[name]))}"
                          for name in ("glob", "type") if tool_input.get(name))
        if tool_input.get("-i") or tool_input.get("ignore_case"):
            filters += " -i"
        command = f"rg -n{filters} -- {classifier.quote(pattern)} {classifier.quote(str(tool_input.get('path') or '.'))}"
    elif GLOB_TOOLS.match(tool):
        command = glob_command(str(tool_input.get("pattern") or tool_input.get("query") or "*"),
                               str(tool_input.get("path") or "."))
    elif SHELL_TOOLS.match(tool):
        command = tool_input.get("command") or tool_input.get("cmd") or ""
        command = " ".join(map(str, command)) if isinstance(command, list) else str(command)
    else:
        return 0
    shape = advice.call_shape(command)
    if shape is not None:
        if event == ("PostToolUse" if harness == "claude" else "PreToolUse") and policy.first_tip(actor, cwd, shape):
            advise(harness, event, advice.call_shape_tip(shape))
        return 0
    if not classifier.MAYBE_SEARCH.search(command):
        return 0
    directory = shell.search_directory(command, cwd)
    owner = checkout.indexed_checkout(directory)
    if owner is None:
        return 0
    searches = classifier.classify(command, cwd, owner.checkout)
    if not searches:
        return 0
    discovery = [s for s in searches if s.kind != "read"]
    strong = [s for s in discovery if s.kind in policy.STRONG_CLASSES]
    fallback = "explicit tp-fallback" if policy.FALLBACK_MARKER.search(command) else None
    if not discovery or fallback:
        decision = "allow"
    elif mode == "block":
        decision = "allow" if policy.used_recently(harness, str(cwd)) else "block"
    elif mode == "strict" and strong:
        fallback = policy.recent_fallback_reason(harness, owner.checkout)
        decision = "allow" if fallback else "block"
    else:
        decision = "nudge"

    post = event == "PostToolUse"
    if post and (harness != "claude" or decision != "nudge"):
        return 0
    if decision == "nudge":
        discovery = fresh_lookups(actor, owner.checkout, discovery, claim=post or harness != "claude")
        if not discovery:
            decision = "suppressed"
    if directory != cwd:
        home = checkout.indexed_checkout(cwd)
        if home is None or home.checkout != owner.checkout:
            for search in discovery:
                search.hint = f"cd {classifier.quote(str(owner.checkout))} && {search.hint}"
    if post:
        if decision == "nudge":
            advise(harness, event, message_for(discovery, owner, False))
        return 0

    policy.log({
        "ts": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "harness": harness,
        **audit_identity(actor),
        "agent": agent,
        "agent_type": str(payload.get("agent_type") or ""),
        "cwd": str(cwd),
        "verb": "hook:steer",
        "args": [searches[0].program, searches[0].pattern[:120]],
        "options": {"mode": mode},
        "classes": [s.kind for s in searches],
        "hint": searches[0].hint[:200],
        "fallback": fallback or "",
        "exit_code": 2 if decision == "block" else 0,
        "elapsed_ms": 0,
        "status": decision,
        "error": "",
        "stderr": "",
        "hits": None,
        "truncated": None,
        "has_next": False,
        "stdout_bytes": 0,
        "coverage": {},
        "repeat_count": 0,
        "signals": [] if decision == "allow" else [f"steer_{decision}"],
    })
    if decision == "block":
        blocked = strong if mode == "strict" else discovery
        message = message_for(blocked, owner, True, mode)
        if harness == "claude":
            claude_output("PreToolUse", permissionDecision="deny", permissionDecisionReason=message)
            return 0
        sys.stderr.write(message + "\n")
        return 2
    if decision == "nudge" and harness != "claude":
        advise(harness, event, message_for(discovery, owner, False))
    return 0


def main() -> int:
    """Steering must never fail the tool call: errors go to stderr with exit 0."""
    try:
        return steer()
    except Exception as error:
        sys.stderr.write(f"trufflepig search steering unavailable: {error}\n")
        return 0


if __name__ == "__main__":
    sys.exit(main())
