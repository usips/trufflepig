"""Classify shell searches and translate each into its trufflepig-agent equivalent.

`classify(command, cwd, checkout)` is a pure function of the command text and the
file system under `checkout`; it returns nothing for searches the hook must not steer.
Line-range reads of indexed source (`sed -n A,Bp`, `cat`) are the `read` class.
"""
from __future__ import annotations

import os
import re
import shlex
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import quote_from_bytes

from trufflepig_shell import GrepCall, cat_files, git_subcommand, parse_grep, sed_line_range, segments, \
    strip_prefix

# Cheap prefilter: skip parsing commands that cannot contain a search program.
MAYBE_SEARCH = re.compile(r"\b(rg|grep|egrep|fgrep|ugrep|ag|ack|find|fd|bfs|sed|cat)\b")
PROGRAMS = {"grep", "egrep", "fgrep", "ugrep", "rg", "ag", "ack", "find", "bfs", "fd", "git", "sed", "cat"}
# Declaration keywords of the structurally parsed languages (Rust, TS/JS, C#, PHP, Luau, DreamMaker).
DEFINITION_KEYWORDS = ("fn", "struct", "enum", "trait", "impl", "type", "mod", "class",
                       "const", "static", "interface", "function", "proc", "union", "macro_rules!",
                       "record", "namespace")
KEYWORD_ALTERNATIVES = "|".join(re.escape(k) for k in DEFINITION_KEYWORDS)
# Applied to `normalized()` patterns: a definition keyword followed by a concrete name.
DEFINITION = re.compile(rf"(?:^|[^A-Za-z0-9_!])(?:{KEYWORD_ALTERNATIVES})\s+([A-Za-z_][A-Za-z0-9_]*)")
CSHARP_RECORD = re.compile(r"(?:^|[^A-Za-z0-9_])record\s+(?:(?:class|struct)\s+)?([A-Za-z_][A-Za-z0-9_]*)")
CSHARP_DELEGATE = re.compile(
    r"(?:^|[^A-Za-z0-9_])delegate\s+[A-Za-z_][A-Za-z0-9_.$<>?,\[\]]*\s+([A-Za-z_][A-Za-z0-9_]*)")
IDENTIFIER = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$")
# Documentation scopes: `refs` and `sym:` never see them; `re:` does.
DOCS_PATH = re.compile(r"(^|/)(docs?|documentation)(/|$)|\.(md|markdown|rst|adoc|txt)$", re.I)
# A bare all-caps word (TODO, FIXME, HTTP) is a text marker, not an identifier worth steering.
ALL_CAPS_WORD = re.compile(r"^[A-Z][A-Z0-9]*$")
NON_CODE_PATH = re.compile(r"(^|/)(target|node_modules|\.git|logs?)(/|$)|\.(log|jsonl|out|txt|csv)$|^/(tmp|proc|sys|dev)(/|$)")
EXTENSION_LANGUAGES = {"rs": "rust", "ts": "ts", "tsx": "ts", "mts": "ts", "cts": "ts",
                       "js": "js", "jsx": "js", "mjs": "js", "cjs": "js", "cs": "csharp",
                       "php": "php", "phtml": "php",
                       "luau": "luau", "lua": "luau", "dm": "dm", "dme": "dm",
                       "md": "text", "toml": "text", "txt": "text", "json": "text", "yaml": "text",
                       "yml": "text"}
TYPE_LANGUAGES = {"rust": "rust", "ts": "ts", "typescript": "ts", "js": "js", "javascript": "js",
                  "cs": "csharp", "c#": "csharp", "csharp": "csharp",
                  "php": "php", "phtml": "php",
                  "lua": "luau", "luau": "luau", "md": "text", "markdown": "text", "toml": "text",
                  "json": "text", "yaml": "text"}
STRUCTURED = {"rs", "rust", "ts", "tsx", "mts", "cts", "typescript", "js", "jsx", "mjs", "cjs", "javascript",
              "cs", "c#", "csharp",
              "php", "phtml",
              "luau", "lua", "dm", "dme", "dmf"}
MODIFIERS = {"pub", "crate", "super", "self", "async", "export", "local", "unsafe", "extern", "default",
             "test", "derive", "abstract", "public", "private", "protected", "internal", "final",
             "partial", "readonly", "required", "sealed", "virtual", "override", "new", "ref", "out",
             "params", "volatile", "using", "file"}
SHELL_VARIABLE = re.compile(r"\$[A-Za-z_{(]")
IGNORE_CASE = {"i", "--ignore-case"}
WORD_MATCH = {"w", "--word-regexp"}
LINE_MATCH = {"x", "--line-regexp"}
# These change which lines match or how the expression is interpreted.
# A strict denial needs a replacement with the same semantics.
UNSUPPORTED_MATCH = {"v", "--invert-match", "P", "--pcre2", "--perl-regexp", "--engine",
                     "U", "--multiline", "--multiline-dotall", "S", "--smart-case",
                     "--and", "--not", "--and-not", "--all-match", "f", "--file"}


@dataclass
class Search:
    """One shell search the hook may steer."""
    kind: str
    program: str
    pattern: str
    hint: str
    paths: list[str] = field(default_factory=list)


def language_filter(includes: list[str], types: list[str], paths: list[str]) -> str:
    for glob in [*includes, *(p for p in paths if "*" in p)]:
        match = re.search(r"\.\{?([A-Za-z0-9]+)", glob)
        if match and match.group(1).lower() in EXTENSION_LANGUAGES:
            return f"lang:{EXTENSION_LANGUAGES[match.group(1).lower()]}"
    for kind in types:
        if kind.lower() in TYPE_LANGUAGES:
            return f"lang:{TYPE_LANGUAGES[kind.lower()]}"
    return ""


def relative_prefix(path: str, cwd: Path, checkout: Path) -> str | None:
    """`file:` prefix for `path` relative to the indexed checkout, "" for the whole
    checkout, or None when the path lies outside it."""
    target = Path(os.path.expanduser(path))
    target = (target if target.is_absolute() else cwd / target)
    target = Path(os.path.normpath(target))
    if target == checkout:
        return ""
    if checkout not in target.parents:
        return None
    relative = target.relative_to(checkout).as_posix()
    # A missing path without an extension is most likely a directory named from
    # another checkout or a later cwd; a file-looking name stays a file.
    directory = target.is_dir() or not target.exists() and "." not in target.name
    return relative + ("/" if directory else "")


def bre_to_regex(pattern: str, call: GrepCall) -> str | None:
    """Translate basic grep syntax to the Rust regex syntax `re:` accepts."""
    if call.flags & UNSUPPORTED_MATCH:
        return None
    if call.flags & IGNORE_CASE and call.flags & {"--case-sensitive", "--no-ignore-case", "s"}:
        return None  # The parser does not retain which conflicting flag came last.
    extended = call.program in ("egrep", "rg", "ag", "ack") or {"E", "--extended-regexp"} & call.flags
    if not extended and call.program != "fgrep" and not call.flags & {"F", "--fixed-strings"}:
        if re.search(r"(?<!\\)\|", pattern):
            return None  # Bare | is literal in basic grep and alternation in Rust.
        pattern = pattern.replace(r"\|", "|").replace(r"\(", "(").replace(r"\)", ")") \
            .replace(r"\+", "+").replace(r"\?", "?").replace(r"\{", "{").replace(r"\}", "}")
    pattern = pattern.replace("[[:space:]]", r"\s").replace("[[:alnum:]_]", r"\w")
    if call.flags & LINE_MATCH:
        pattern = f"^(?:{pattern})$"
    elif call.flags & WORD_MATCH:
        # A word boundary is equivalent only when both ends consume word characters.
        if not all(IDENTIFIER.fullmatch(part) for part in pattern.split("|")):
            return None
        pattern = rf"\b(?:{pattern})\b"
    if call.flags & IGNORE_CASE:
        pattern = "(?i)" + pattern
    return pattern


def quote(text: str) -> str:
    return shlex.quote(text)


def normalized(pattern: str) -> str:
    """Pattern with regex syntax reduced to spaces; `\\w+`-style wildcards become `@` so
    a keyword followed by a wildcard is not mistaken for a named definition."""
    text = re.sub(r"\\w[+*?]?|\[[^\]]*\][+*?]?|\.[+*?]", " @ ", pattern)
    text = re.sub(r"\\[sbB<>][+*?]?|\\\(|\\\)|[()^$?+*{}]", " ", text)
    return text.replace("\\|", "|").replace("\\", "")


def definition_names(pattern: str) -> list[str]:
    names = []
    for name in DEFINITION.findall(normalized(pattern)):
        if name not in DEFINITION_KEYWORDS and name not in ("pub", "async", "unsafe", "crate", "self", "super") \
                and name not in names:
            names.append(name)
    # C# delegates put the return type between the declaration keyword and name.
    for name in [*CSHARP_RECORD.findall(normalized(pattern)), *CSHARP_DELEGATE.findall(normalized(pattern))]:
        if name not in names:
            names.append(name)
    return names


def split_alternatives(pattern: str) -> list[str]:
    parts = re.split(r"\\\||\|", pattern)
    return [re.sub(r"^\\b|\\b$|^\\<|\\>$", "", part.strip()) for part in parts]


def is_structural(alternative: str) -> bool:
    """An outline-style alternative: definition keywords and modifiers, no concrete name."""
    words = re.findall(r"[A-Za-z_][A-Za-z0-9_!]*", normalized(alternative))
    if not words:
        return "#" in alternative
    return all(w in DEFINITION_KEYWORDS or w in MODIFIERS for w in words) and \
        any(w in DEFINITION_KEYWORDS or w in ("pub", "export") for w in words)


def extensions(paths: list[str], includes: list[str], types: list[str]) -> set[str]:
    """File extensions a search is known to target, from paths, globs, and types."""
    found = {m.group(1).lower() for text in [*paths, *includes]
             for m in [re.search(r"\.\{?([A-Za-z0-9]+)\}?$", text)] if m}
    found |= {kind.lower() for kind in types}
    return found


def encode_path(path: str) -> str:
    """Match tp_kernel::path_codec on raw Unix path bytes, including literal percent signs."""
    return quote_from_bytes(os.fsencode(path), safe=PATH_SAFE)


PATH_SAFE = "".join(chr(i) for i in range(0x21, 0x7F) if chr(i) not in "%:@")


def grep_scope(prefixes: list[str], call: GrepCall) -> str | None:
    """Preserve roots and glob exclusions. A later inclusion can override an exclusion
    in ripgrep, whereas Trufflepig always applies every exclusion last."""
    if {"--iglob", "--glob-case-insensitive", "--exclude", "--exclude-dir", "--type-not", "T"} & call.flags:
        return None
    roots = [""] if "" in prefixes else list(dict.fromkeys(prefixes))
    includes, excludes = [], []
    for glob in call.includes:
        negative = call.program == "rg" and glob.startswith("!")
        value = (glob[1:] if negative else glob).removeprefix("./")
        if (not value or value == "**/" or value.startswith("/") or ".." in value.split("/") or SHELL_VARIABLE.search(value)
                or any(ch in value for ch in "[]{}\\") or not negative and excludes):
            return None
        (excludes if negative else includes).append(value)
    if includes:
        if roots == [""]:
            roots = [glob.replace("**/", "") for glob in includes]
        elif all("/" not in glob for glob in includes) and all(p.endswith("/") for p in roots):
            roots = [p + glob for p in roots for glob in includes]
        else:
            return None
    filters = ["file:" + encode_path(root) for root in roots if root]
    filters.extend("-file:" + encode_path(value.removeprefix("**/")) for value in excludes)
    return " ".join(filters)


def classify_grep(call: GrepCall, cwd: Path, checkout: Path, piped: bool) -> Search | None:
    if call.pattern is None or piped and not call.paths:
        return None
    if any(SHELL_VARIABLE.search(text) for text in (call.pattern, *call.paths)):
        return None  # shell variables are not expanded here
    if call.revisions or {"q", "c", "--quiet", "--count", "L", "--files-without-match"} & call.flags:
        return None
    literal = call.program == "fgrep" or bool({"F", "--fixed-strings"} & call.flags)
    recursive = call.program in ("rg", "ag", "ack", "git") or bool({"r", "R", "--recursive"} & call.flags)
    if not call.paths and not recursive:
        return None  # reads stdin
    paths = call.paths or ["."]
    prefixes = []
    for path in paths:
        prefix = relative_prefix(path, cwd, checkout)
        if prefix and any(ch in path for ch in "*?"):
            prefix = prefix.rstrip("/")
        if prefix is None or NON_CODE_PATH.search(path) or NON_CODE_PATH.search(prefix or ""):
            return None
        prefixes.append(prefix)
    single_files = [p for p in prefixes if p and not p.endswith("/") and not any(ch in p for ch in "*?[")]
    scope = grep_scope(prefixes, call)
    if scope is None or single_files and call.includes:
        return None
    includes = [glob for glob in call.includes if call.program != "rg" or not glob.startswith("!")]
    known = extensions(paths, includes, call.types)
    language = language_filter(includes, call.types, paths) if len(known) <= 1 else ""
    filters = " ".join(part for part in (scope, language) if part)
    pattern = call.pattern
    alternatives = split_alternatives(pattern)
    # Symbols, references, and outlines exist only for structurally parsed languages;
    # docs and files of other languages are lexical text, where `re:` still works.
    # A scope with no language evidence keeps the structural translation.
    text_scope = any(DOCS_PATH.search(text) for text in (*paths, *prefixes))
    structured = not text_scope and known <= STRUCTURED
    translated = bre_to_regex(re.escape(pattern) if literal else pattern, call)
    if translated is None:
        return None
    regex_query = "re:" + translated + (" " + filters if filters else "")
    match_flags = call.flags & (IGNORE_CASE | WORD_MATCH | LINE_MATCH)
    if alternatives and all(ALL_CAPS_WORD.match(a) for a in alternatives):
        return None
    names = [] if literal else definition_names(pattern)
    if names and all(definition_names(a) for a in alternatives) and (not structured or match_flags):
        hint = f"trufflepig-agent search {quote(regex_query)}"
        if call.after >= 5:
            hint += ", then `trufflepig-agent show HANDLE` for the surrounding lines"
        return Search("regex", call.program, pattern, hint, paths)
    if names and all(definition_names(a) for a in alternatives):
        if structured:
            query = f"sym:{names[0]}" + (f" {filters}" if filters else "")
            hint = f"trufflepig-agent search {quote(query)}"
            if len(names) > 1:
                hint += f" (one call per name: {', '.join('sym:' + n for n in names[1:3])})"
        else:
            hint = f"trufflepig-agent search {quote(regex_query)}"
        if call.after >= 5:
            if structured:
                # One call returns the verified definition body.
                hint = f"trufflepig-agent show {quote(query)}"
            else:
                hint += ", then `trufflepig-agent show HANDLE` for the surrounding lines"
            return Search("body", call.program, pattern, hint, paths)
        return Search("definition", call.program, pattern, hint, paths)
    only_files = bool(single_files) and len(single_files) == len(prefixes)
    if not literal and not match_flags and only_files and structured and all(is_structural(a) for a in alternatives):
        return Search("outline", call.program, pattern,
                      " and ".join(f"trufflepig-agent map {quote(p)}" for p in single_files[:2]), paths)
    if only_files:
        return None  # a targeted read of known files gains little from an index
    if not literal and structured and alternatives and all(IDENTIFIER.match(a) for a in alternatives) and \
            all("_" in a or "::" in a or re.search(r"[a-z][A-Z]|^[A-Z][a-z]+[A-Z]", a) for a in alternatives):
        # Alternatives are normalized for classification only. Retain anchors,
        # boundaries, escaping and matching flags in the executable suggestion.
        if not filters and IDENTIFIER.fullmatch(pattern) and translated == pattern:
            hint = f"trufflepig-agent refs {quote(alternatives[0])}"
        else:
            hint = f"trufflepig-agent search {quote(regex_query)}"
        return Search("references", call.program, pattern, hint, paths)
    if not literal and call.flags & IGNORE_CASE and not call.flags & (WORD_MATCH | LINE_MATCH) and \
            re.fullmatch(r"[a-z]+(\\\|[a-z]+)*", pattern):
        concept = " ".join(split_alternatives(pattern))
        return Search("concept", call.program, pattern,
                      f"trufflepig-agent search {quote(concept + (' ' + filters if filters else ''))}", paths)
    return Search("regex", call.program, pattern, f"trufflepig-agent search {quote(regex_query)}", paths)


FIND_FILESYSTEM_ACTIONS = {"-exec", "-execdir", "-delete", "-ok", "-okdir", "-mtime", "-mmin", "-newer",
                           "-atime", "-amin", "-ctime", "-cmin", "-size", "-empty", "-perm", "-user",
                           "-group", "-fprint", "-printf", "-ls", "-inum", "-links", "-samefile"}


def classify_find(program: str, args: list[str], cwd: Path, checkout: Path) -> Search | None:
    if FIND_FILESYSTEM_ACTIONS & set(args):
        return None
    if "-type" in args and args[args.index("-type") + 1:args.index("-type") + 2] == ["d"]:
        return None
    if any(SHELL_VARIABLE.search(arg) for arg in args):
        return None
    names = []
    for index, arg in enumerate(args[:-1]):
        excluded = index > 0 and args[index - 1] in ("-not", "!") or args[index + 2:index + 3] == ["-prune"]
        if arg in ("-name", "-iname", "-path", "-ipath") and not excluded:
            names.append(args[index + 1])
    names.sort(key=lambda name: "/" in name)  # prefer base-name patterns over path patterns
    if program == "fd":
        positional = [a for a in args if not a.startswith("-")]
        names, roots = positional[:1], positional[1:] or ["."]
    else:
        roots = []
        for arg in args:
            if arg.startswith("-") or arg in ("(", ")", "!"):
                break
            roots.append(arg)
        roots = roots or ["."]
    if not names:
        return None
    return files_search(program, names, roots, cwd, checkout)


def file_name_terms(name: str) -> str:
    """Plain-query terms for a file-name pattern. A structured extension becomes a
    `lang:` filter elsewhere, so it is dropped; any other extension stays a term,
    since `lang:text` alone also matches TOML, JSON, and license files."""
    base_name = name.rsplit("/", 1)[-1]
    match = re.search(r"\.([A-Za-z0-9]+)$", base_name)
    extension = match.group(1).lower() if match else ""
    keep_extension = bool(extension) and extension not in STRUCTURED
    if not re.search(r"[*?\[\]]", base_name):
        return base_name if keep_extension or not extension else base_name[:-len(extension) - 1]
    stem = re.sub(r"[*?\[\]]", " ", base_name[:-len(extension) - 1] if extension else base_name).strip()
    return f"{stem} .{extension}".strip() if keep_extension else stem


def files_search(program: str, names: list[str], roots: list[str], cwd: Path, checkout: Path,
                 call: GrepCall | None = None) -> Search | None:
    """Translate a file-name search. `file:` is a path prefix, so a base-name pattern
    becomes a filename-weighted plain search restricted to files."""
    prefixes = []
    for root in roots:
        prefix = relative_prefix(root, cwd, checkout)
        if prefix is None or NON_CODE_PATH.search(root):
            return None
        prefixes.append(prefix)
    if call:
        scope = grep_scope(prefixes, call)
        language = language_filter([], call.types, [])
        if scope is None or len(call.types) > 1 or call.types and not language:
            return None
        query = " ".join(part for part in (scope, language, "kind:file") if part)
        return Search("files", program, " ".join(names), f"trufflepig-agent search {quote(query)}", roots)
    language = language_filter([n for n in names if "*" in n], [], [])
    base = f"file:{encode_path(prefixes[0])}" if len(prefixes) == 1 and prefixes[0] else ""
    name = names[0] if names else ""
    query = " ".join(part for part in (file_name_terms(name), base, language, "kind:file") if part)
    return Search("files", program, name, f"trufflepig-agent search {quote(query)}", roots)


def source_prefix(path: str, cwd: Path, checkout: Path) -> str | None:
    """Checkout-relative path of a structurally parsed source file, else None."""
    prefix = relative_prefix(path, cwd, checkout)
    extension = path.rsplit(".", 1)[-1].lower() if "." in os.path.basename(path) else ""
    if not prefix or prefix.endswith("/") or NON_CODE_PATH.search(path) or extension not in STRUCTURED:
        return None
    return prefix


def classify_read(program: str, args: list[str], after: list[str] | None, cwd: Path,
                  checkout: Path) -> Search | None:
    """A line-range read of indexed source: `sed -n A,Bp FILE` (or `cat FILE | sed -n
    A,Bp`) becomes `show path:F:A-B`; a whole-file `cat` becomes `map F`. `after` is the
    command the output is piped into, if any."""
    if any(SHELL_VARIABLE.search(arg) or any(ch in arg for ch in "*?[") for arg in args):
        return None
    if program == "sed":
        lines = sed_line_range(args)
        files = lines[2] if lines else []
    else:
        files = cat_files(args) or []
        piped_lines = sed_line_range(after[1:]) if after and os.path.basename(after[0]) == "sed" else None
        if after is not None and (piped_lines is None or piped_lines[2] or len(files) != 1):
            return None  # cat feeding another filter is not a source read
        lines = (*piped_lines[:2], files) if piped_lines else None
    prefixes = [source_prefix(path, cwd, checkout) for path in files]
    if not prefixes or None in prefixes or after is not None and program == "sed":
        return None
    if lines is not None:
        if len(prefixes) != 1:
            return None  # sed numbers lines across the concatenated files
        target = f"{prefixes[0]}:{lines[0]}-{lines[1]}"
        return Search("read", program, target, f"trufflepig-agent show {quote('path:' + target)}", files)
    return Search("read", program, " ".join(prefixes[:2]),
                  " and ".join(f"trufflepig-agent map {quote(p)}" for p in prefixes[:2])
                  + " (outline), then `show 'sym:NAME'` or `show path:F:A-B`", files)


def classify(command: str, cwd: Path, checkout: Path) -> list[Search]:
    """Steerable searches inside `command`, run from `cwd` within indexed `checkout`."""
    if not MAYBE_SEARCH.search(command):
        return []
    parsed = segments(command)
    if parsed is None or any(words and os.path.basename(words[0]).startswith("trufflepig")
                             for words in (strip_prefix(segment.words) for segment in parsed)):
        return []  # a command that already runs trufflepig is advised, not steered
    found: list[Search] = []
    directory = cwd
    for position, segment in enumerate(parsed):
        words, piped = strip_prefix(segment.words), segment.piped
        if not words:
            continue
        program = os.path.basename(words[0])
        if program == "cd" and len(words) > 1:
            directory = Path(os.path.normpath(directory / os.path.expanduser(words[1])))
            continue
        if program not in PROGRAMS or program == "xargs":
            continue
        if piped and program in ("find", "bfs", "fd"):
            continue
        search = None
        if program == "git":
            subcommand = git_subcommand(words[1:], directory)
            if subcommand is None or subcommand[0][0] != "grep":
                continue
            call = parse_grep("git", subcommand[0][1:], subcommand[1])
            search = classify_grep(call, subcommand[1], checkout, piped)
        elif program in ("sed", "cat"):
            following = parsed[position + 1] if position + 1 < len(parsed) else None
            after = strip_prefix(following.words) or None if following and following.piped else None
            # `cat F > out` and `cat F | sed -n A,Bp > out` copy source; they do not read it.
            copied = segment.redirected or after is not None and following.redirected
            read_pipeline_continues = after is not None and position + 2 < len(parsed) and \
                parsed[position + 2].piped
            search = None if piped or copied or read_pipeline_continues else classify_read(
                program, words[1:], after, directory, checkout)
        elif program in ("find", "bfs", "fd"):
            search = classify_find(program, words[1:], directory, checkout)
        elif program == "rg" and "--files" in words:
            call = parse_grep("rg", [w for w in words[1:] if w != "--files"], directory)
            roots = ([call.pattern] if call.pattern else []) + call.paths
            search = None if piped else files_search("rg", call.includes, roots or ["."], directory, checkout, call)
        else:
            call = parse_grep(program, words[1:], directory)
            search = classify_grep(call, directory, checkout, piped)
        if search is not None:
            found.append(search)
    return found
