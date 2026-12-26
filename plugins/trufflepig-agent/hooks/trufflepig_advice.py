"""Advice beyond search translation: `trufflepig-agent` calls whose footer a pipe or
chain hides, and subagent briefs that tell the subagent to grep code.

`steer-search.py` decides delivery and cadence.
"""
from __future__ import annotations

import os
import re
from pathlib import Path

import trufflepig_classify as classifier
from trufflepig_shell import segments, strip_prefix

# Directory changes before the call keep its output and exit status intact.
TRANSPARENT = {"cd", "pushd"}
GREP_BRIEF = re.compile(
    r"\b(?:use|using|just|run|via|with|try)\s+`?(?:git\s+grep|grep|rg|ripgrep)\b(?:`?\s+for\b)?"
    r"|\b(?:git\s+grep|grep|rg)\s+(?:for|across|through|counts?|is\s+fine|-[A-Za-z]*[rRnlw])\b"
    r"|\bgrep(?:ping)?\s+(?:the\s+)?(?:code|codebase|repo|source|crates?)\b", re.I)
# Quoted and backticked text is cited, not instructed; its span is blanked before matching.
QUOTED = re.compile(r"`[^`\n]*`|\"[^\"\n]*\"|\u201c[^\u201d\n]*\u201d|(?<!\w)'[^'\n]*'(?!\w)")
SENTENCE_END = re.compile(r"[.!?;:](?=\s|$)|\n")
NEGATION = re.compile(r"\b(?:not|never|don'?t|avoid|instead\s+of|rather\s+than|without)\b", re.I)
LOG_TARGET = re.compile(r"\b(?:logs?|output|stdout|stderr|journal(?:ctl)?|transcripts?)\b|\.(?:log|jsonl|txt)\b", re.I)


def call_shape(command: str) -> str | None:
    """`piped` when a trufflepig-agent call's output feeds a pipe, `chained` when the
    call shares its shell command with other programs, else None."""
    if "trufflepig-agent" not in command:
        return None
    parsed = segments(command)
    if not parsed:
        return None
    programs = []
    for segment in parsed:
        words = strip_prefix(segment.words)
        programs.append((os.path.basename(words[0]) if words else "", segment.piped))
    calls = [index for index, (program, _) in enumerate(programs) if program == "trufflepig-agent"]
    if not calls:
        return None
    if any(index + 1 < len(programs) and programs[index + 1][1] for index in calls):
        return "piped"
    others = [program for index, (program, _) in enumerate(programs)
              if index not in calls and program not in TRANSPARENT and program]
    return "chained" if others or len(calls) > 1 else None


def call_shape_tip(shape: str) -> str:
    if shape == "piped":
        return ("trufflepig: piping `trufflepig-agent` output (`| head`, `| grep`, `2>&1 | ...`) drops its "
                "coverage and `next:` footer and hides its exit status. Run it as its own Bash call; "
                "`next:` is a display label: `next: more SET@OFFSET` continues with "
                "`trufflepig-agent more SET@OFFSET`, while `next: show read:H@B` inspects with "
                "`trufflepig-agent show read:H@B`. A separate `hint: -n N...` is optional and is not "
                "part of the cursor; for example, `trufflepig-agent -n 100 more SET@OFFSET`.")
    return ("trufflepig: run `trufflepig-agent` as its own Bash call, without `;`, `&&`, or `echo` "
            "separators; its exit status and footer are the result. `cd DIR && trufflepig-agent ...` is fine.")


def grep_brief(prompt: str) -> tuple[str, str] | None:
    """The phrase in a subagent brief that tells it to grep code, if any. Quoted or
    backticked mentions, a negation earlier in the same sentence ("never use grep"),
    and searches of logs or command output later in it do not count."""
    text = QUOTED.sub(lambda quoted: " " * len(quoted.group(0)), prompt)
    for match in GREP_BRIEF.finditer(text):
        start = max((end.end() for end in SENTENCE_END.finditer(text, 0, match.start())), default=0)
        following = SENTENCE_END.search(text, match.end())
        stop = following.start() if following else len(text)
        if NEGATION.search(text, start, match.start()) or LOG_TARGET.search(prompt, match.end(), stop):
            continue
        return match.group(0).strip("` "), prompt[match.end():stop].strip()
    return None


LOOKUP_LINE = re.compile(r"^Trufflepig lookup: ([^\n]+)$", re.M)
LOOKUP_TARGET = re.compile(
    r"(?:-[rRn]+\s+)?(?P<quote>[`'\"]?)(?:(?P<keyword>fn|struct|enum|trait|function|class|def)\s+)?"
    r"(?P<name>[a-zA-Z_][\w/-]{0,127})(?P=quote)"
    r"(?:\s+(?:(?:in|across)\s+)?(?P<path>[\w./+-]{1,256}))?")


def brief_lookup(target: str, cwd: Path, root: Path) -> str | None:
    """Build a single lookup from an unambiguous target. Never interpolate free-form prompt text."""
    match = LOOKUP_TARGET.fullmatch(target.removesuffix("."))
    if not match:
        return None
    keyword, name, path = match.group("keyword", "name", "path")
    if name in ("to", "for", "the", "code", "repo", "across", "in"):
        return None
    scope = ""
    if path:
        if path.startswith("/") or ".." in path.split("/") or classifier.NON_CODE_PATH.search(path):
            return None
        prefix = classifier.relative_prefix(path, cwd, root)
        if prefix is None or not re.fullmatch(r"[\w./+-]*", prefix):
            return None
        if prefix:
            scope = " file:" + classifier.encode_path(prefix)
    structural = (keyword and keyword != "def" and classifier.IDENTIFIER.fullmatch(name)
                  and not classifier.DOCS_PATH.search(path or "")
                  and classifier.extensions([path or ""], [], []) <= classifier.STRUCTURED)
    literal = f"{keyword} {name}" if keyword else name
    query = "sym:" + name if structural else "re:" + literal
    return f"trufflepig-agent search '{query}{scope}'"


def grep_brief_tip(phrase: str, member: str, lookup: str | None) -> str:
    suggestion = (f"Include `{lookup}` as the worker's first lookup." if lookup else
                  "Give the worker a lookup for the actual target. Use `sym:` for a known definition, "
                  "`re:` for text and `file:` only for known paths.")
    return (f"This subagent brief says `{phrase}`. {member} is indexed by trufflepig. "
            f"{suggestion} Native readers can open hits.")
