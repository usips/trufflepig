"""Search steering: command classification and per-harness hook decisions."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest

from scratch_dir import scratch_dir

PLUGIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PLUGIN / "hooks"))
import trufflepig_cache_key as cache_key  # noqa: E402
import trufflepig_checkout as checkout  # noqa: E402
import trufflepig_classify as classifier  # noqa: E402
import trufflepig_identity as identity  # noqa: E402
import trufflepig_shell as shell  # noqa: E402

# (command, expected class or None, fragment of the translated command)
# Drawn from real agent transcripts; `None` means the hook must stay silent.
# `{root}` is the checkout's absolute path.
CASES = [
    ('grep -rn "fn content_policy_required" crates/', "definition", "sym:content_policy_required file:crates/"),
    ('grep -n "pub struct SiteVerifyResponse" -B3 -A25 src/handlers.rs', "body", "show 'sym:SiteVerifyResponse file:src/handlers.rs'"),
    ('grep -n "fn route_table" -B3 -A12 src/http.rs', "body", "trufflepig-agent show 'sym:route_table"),
    ('grep -rn "pub fn roster\\|pub(crate) fn roster" ledger/streams/', "definition", "sym:roster"),
    ("grep -rn 'fn step' crates/ 2>&1 | head -40", "definition", "sym:step"),
    ('git grep -n "write_integrity_atomic"', "references", "refs write_integrity_atomic"),
    ("git grep -n -E 'SearchQueue' -- '*.rs' | grep -vE 'use |//'", "references", "lang:rust"),
    ('grep -rln "item_destroyed\\|ItemDestroyed" --include=\'*.rs\' .', "references", "re:item_destroyed|ItemDestroyed file:*.rs lang:rust"),
    ('grep -rn "LUNATIC_THREADS" --include=*.rs .', "references", "re:LUNATIC_THREADS file:*.rs lang:rust"),
    ("rg -n 'effect_door_command|door_command' crates --type rust", "references", "re:effect_door_command|door_command file:crates/ lang:rust"),
    ('grep -n "pub fn\\|pub async fn\\|fn \\|struct" src/fetcher.rs', "outline", "map src/fetcher.rs"),
    ('grep -n "^fn \\|#\\[test\\]" src/fetcher.rs', "outline", "map src/fetcher.rs"),
    ('grep -rn "fn parse\\|sha256\\|Bearer" crates/', "regex", "re:fn parse|sha256|Bearer"),
    ('grep -n "function logDecision" -A12 src/AbstractChecker.php', "body", "show 'sym:logDecision file:src/AbstractChecker.php'"),
    ("grep -rniw -e room -e rooms crates/", "regex", r"re:(?i)\b(?:room|rooms)\b file:crates/"),
    (r"rg -i '\bfoo_bar\b' src/", "references", r"re:(?i)\bfoo_bar\b file:src/"),
    (r"rg -i '\bfoo_bar\b|\bApiCall\b' src/", "references", r"re:(?i)\bfoo_bar\b|\bApiCall\b file:src/"),
    (r"rg '\bfoo_bar\b'", "references", r"re:\bfoo_bar\b"),
    ("rg --ignore-case foo_bar", "references", "re:(?i)foo_bar"),
    ("rg --word-regexp foo_bar src", "references", r"re:\b(?:foo_bar)\b file:src/"),
    ("rg -x foo_bar src", "references", "re:^(?:foo_bar)$ file:src/"),
    ("rg -i 'fn step' src", "regex", "re:(?i)fn step file:src/"),
    ("grep -r 'foo_bar|other_id' src", None, ""),
    ("grep -r --fixed-strings 'foo_bar|other_id' src", "regex", r"re:foo_bar\|other_id file:src/"),
    ("grep -rnF -e 'a.b' -e 'c(d' crates/", "regex", "re:a\\.b|c\\(d file:crates/"),
    ("find . -path ./target -prune -o -name '*navigation*' -print", "files", "navigation kind:file"),
    ('grep -rn "Ja4::new\\|HandshakeData\\|\\.ja4\\b" --include=*.rs src tests', "regex", "re:Ja4::new|HandshakeData"),
    ("rg -n --type rust '\\.route\\(|Router::new' crates", "regex", "file:crates/ lang:rust"),
    ("rg -n 'struct \\w+(Id|Key|Idx)\\b' crates --type rust", "regex", "re:struct \\w+(Id|Key|Idx)"),
    ('grep -rn "EquipmentSlot {\\|Vec<EquipmentSlot>" crates', "regex", "re:EquipmentSlot {|Vec<EquipmentSlot>"),
    ("grep -rln -i 'combust\\|hotspot\\|flame' crates/", "concept", "combust hotspot flame file:crates/"),
    ("rg -n 'public record struct Wallet' -g '*.cs' src", "definition", "sym:Wallet file:src/*.cs lang:csharp"),
    ("rg -n 'public record class Wallet' -g '*.cs' src", "definition", "sym:Wallet file:src/*.cs lang:csharp"),
    ("rg -n 'namespace BTCPayServer' --glob '*.cs' src", "definition", "sym:BTCPayServer file:src/*.cs lang:csharp"),
    ("rg -n 'public delegate void InvoiceChangedHandler' -g '*.cs' src", "definition", "sym:InvoiceChangedHandler file:src/*.cs lang:csharp"),
    ("rg -n 'function createInvoice' -g '*.cjs' src", "definition", "sym:createInvoice file:src/*.cjs lang:js"),
    ("rg -n 'function createInvoice' -g '*.mjs' src", "definition", "sym:createInvoice file:src/*.mjs lang:js"),
    ("rg -n 'function createInvoice' -g '*.cts' src", "definition", "sym:createInvoice file:src/*.cts lang:ts"),
    ("rg -n 'class RefreshDelegation' -g '*.php' src", "definition", "sym:RefreshDelegation file:src/*.php lang:php"),
    ("find crates -name 'staff*.rs'", "files", "staff file:crates/ lang:rust kind:file"),
    ("rg --files -g '*.luau' crates", "files", "file:crates/*.luau kind:file"),
    ("rg --files -g '*.luau' -g '!tests/**'", "files", "file:*.luau -file:tests/** kind:file"),
    ("cd sub && grep -rn 'fn step' .", "definition", "file:sub/"),
    # Lunatic audit, 2026-09.
    ("grep -rn \"fn fixture_sim\" --include='*.rs' src", "definition", "'sym:fixture_sim file:src/*.rs lang:rust'"),
    ("grep -rn 'fn fixture_sim\\|fn test_sim' --include='*.rs' src | head -2", "definition", "sym:fixture_sim"),
    ('grep -rn "pub struct ScriptStorage" -A30 script/ | head -50', "body", "show 'sym:ScriptStorage file:script/'"),
    ('grep -n "fn write_json" -A40 crates/xtask/src/dev.rs', "body", "show 'sym:write_json file:crates/xtask/src/dev.rs'"),
    ("sed -n 120,200p crates/lunatic-server/src/body.rs", "read",
     "trufflepig-agent show path:crates/lunatic-server/src/body.rs:120-200"),
    ("sed -n '90,110p' crates/lunatic-core/src/protocol.rs", "read", "show path:crates/lunatic-core/src/protocol.rs:90-110"),
    ("sed -n -e '18,30p;64,72p' src/lib.rs", "read", "show path:src/lib.rs:18-30"),
    ("sed -n 25p src/lib.rs", "read", "show path:src/lib.rs:25-25"),
    ("cat -n crates/cmd/commands_world.rs | sed -n 113,560p", "read", "show path:crates/cmd/commands_world.rs:113-560"),
    ("cat src/lib.rs", "read", "trufflepig-agent map src/lib.rs"),
    ("cat -n src/lib.rs src/handlers.rs", "read", "map src/lib.rs and trufflepig-agent map src/handlers.rs"),
    ("cd {root}/crates && sed -n 1,80p ../src/lib.rs", "read", "show path:src/lib.rs:1-80"),
    ("sed -n 25,50p src/lib.rs; trufflepig-agent -n 20 search 'sym:step'", None, ""),
    ("git -C {root} grep -n write_integrity_atomic", "references", "refs write_integrity_atomic"),
    ("git -C sub grep -n 'fn step'", "definition", "sym:step file:sub/"),
    ('git --no-pager grep -n "write_integrity_atomic"', "references", "refs write_integrity_atomic"),
    ("git -c color.ui=never grep -n -E 'SearchQueue' -- '*.rs'", "references", "lang:rust"),
    ("cd {root}/ledger && git grep -n write_integrity_atomic streams", "references", "file:ledger/streams/"),
    ("find . -name dispatch_order.rs", "files", "dispatch_order kind:file"),
    ("sed -n 1,40p src/lib.rs 2>/dev/null", "read", "show path:src/lib.rs:1-40"),
    ("cat src/lib.rs 2>&1", "read", "map src/lib.rs"),
    # Docs and unsupported languages have no symbols or references: they use `re:`,
    # and file searches keep an extension that no `lang:` filter pins down.
    ('grep -rn "def steering_mode" crates/', "regex", "search 're:def steering_mode file:crates/'"),
    ("rg -n BoardReply docs/", "regex", "search 're:BoardReply file:docs/'"),
    ("rg -n BoardReply README.md docs", "regex", "search 're:BoardReply file:README.md file:docs/'"),
    ("rg -n foo_bar --type py", "regex", "search re:foo_bar"),
    ("rg -n 'class Foo' -g '*.py' crates", "regex", "search 're:class Foo file:crates/*.py'"),
    ("rg -F 'foo_bar' crates", "regex", "search 're:foo_bar file:crates/'"),
    ("rg 'class Foo' -g 'tools/**/*.py'", "regex", "search 're:class Foo file:tools/*.py'"),
    ("rg 'class Foo' -g '*.py' -g '*.cs' crates", "regex", "search 're:class Foo file:crates/*.py file:crates/*.cs'"),
    ("rg 'fn step' -g '*.rs' -g '!tests/**'", "definition", "sym:step file:*.rs -file:tests/** lang:rust"),
    ("rg 'fn step' -g '!tests/**' -g '!fixtures/**'", "definition", "sym:step -file:tests/** -file:fixtures/**"),
    ("rg 'fn step' 'src/C++/'", "definition", "sym:step file:src/C++/"),
    ("rg 'fn step' 'src/é @:%25/'", "definition", "sym:step file:src/%C3%A9%20%40%3A%2525/"),
    ('find . -name "*.md"', "files", "search '.md lang:text kind:file'"),
    ("find . -name '*steer*.py'", "files", "search 'steer .py kind:file'"),
    ("find . -name Cargo.toml", "files", "search 'Cargo.toml kind:file'"),
    # Never steered.
    ("rg -n TODO", None, ""),
    ("rg -n 'TODO|FIXME' crates", None, ""),
    ("cargo test 2>&1 | grep FAILED", None, ""),
    ("ls -la | grep -v total", None, ""),
    ("grep -n error /tmp/build.log", None, ""),
    ("grep -rn panic target/debug/", None, ""),
    ("grep -n TODO src/lib.rs", None, ""),
    ('grep -n "pub fn\\|spawn\\|InteractionRefused" src/lib.rs', None, ""),
    ('grep -n "immutable\\|proc/dismantle" code/turf.dm', None, ""),
    ('F=src/lib.rs; rg -n "^fn apply_row" $F', None, ""),
    ("for f in a b; do grep -rn x $f; done", None, ""),
    ("grep -q foo src/lib.rs && echo yes", None, ""),
    ("grep -c foo -r src/", None, ""),
    ("find . -name '*.rs' -newer Cargo.toml", None, ""),
    ("find . -type d -name target", None, ""),
    ("find . -name '*.orig' -delete", None, ""),
    ("git grep foo HEAD~3 -- src", None, ""),
    ("grep -rn 'fn step' /somewhere/else/", None, ""),
    ("python3 - <<'EOF'\nimport os; os.system('grep -rn x .')\nEOF", None, ""),
    ("grep -rn foo $(git ls-files)", None, ""),
    ("trufflepig-agent search 'sym:step'; grep -rn step .", None, ""),
    ("echo grep", None, ""),
    ("trufflepig-agent refs mark_carrier_panel 2>&1 | head -80", None, ""),
    ("sed -i 's/a/b/' src/lib.rs", None, ""),
    ("sed -n '/fn main/,/^}/p' src/lib.rs", None, ""),
    ("sed -n 1,20p docs/notes.md", None, ""),
    ("sed -n 1,20p target/debug/build.rs", None, ""),
    ("sed -n 1,20p src/lib.rs | grep fn", None, ""),
    ("cat src/lib.rs | sed -n 1,20p | grep fn", None, ""),
    ("git log -p | sed -n 1,40p", None, ""),
    ("cat Cargo.toml", None, ""),
    ("cat src/lib.rs | wc -l", None, ""),
    ("cat /tmp/build.log", None, ""),
    ("cat src/*.rs", None, ""),
    ("git -C /somewhere/else grep -n write_integrity_atomic", None, ""),
    ("git --git-dir=/x/.git grep -n write_integrity_atomic", None, ""),
    ("git --no-pager log --oneline | grep fix", None, ""),
    # Copies, not reads.
    ("cat src/lib.rs > /tmp/copy.rs", None, ""),
    ("sed -n 1,40p src/lib.rs > out.rs", None, ""),
    ("sed -n 1,40p src/lib.rs >> out.rs", None, ""),
    ("cat -n src/lib.rs | sed -n 1,5p > out.txt", None, ""),
    ("cat src/lib.rs &> out.txt", None, ""),
]


class ClassifierTests(unittest.TestCase):
    def setUp(self):
        self.scratch = scratch_dir("trufflepig-steer-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name) / "repo"
        for directory in ("crates", "src", "ledger/streams", "sub", "target/debug", "docs"):
            (self.root / directory).mkdir(parents=True)
        (self.root / "src/handlers.rs").write_text("")
        (self.root / "src/lib.rs").write_text("")
        self.cwd = os.getcwd()
        os.chdir(self.root)
        self.addCleanup(os.chdir, self.cwd)

    def test_transcript_commands(self):
        for command, kind, fragment in CASES:
            command = command.replace("{root}", str(self.root))
            with self.subTest(command=command):
                found = classifier.classify(command, self.root, self.root)
                if kind is None:
                    self.assertEqual(found, [])
                    continue
                self.assertEqual([s.kind for s in found][:1], [kind])
                self.assertIn(fragment, found[0].hint)

    def test_search_directory_follows_cd_and_git_c(self):
        self.assertEqual(shell.search_directory("cd sub && grep -rn x .", self.root), self.root / "sub")
        self.assertEqual(shell.search_directory(f"git -C {self.root}/ledger --no-pager grep x", Path("/")),
                         self.root / "ledger")
        self.assertEqual(shell.search_directory("git --git-dir=/x grep x", self.root), self.root)
        self.assertEqual(shell.search_directory("grep -rn x . ; cd sub", self.root), self.root)
        self.assertEqual(shell.search_directory(f"echo prep && cd {self.root} && grep -rn x src", Path("/")),
                         self.root)
        self.assertEqual(shell.search_directory(f"git -C {self.root}/sub status && grep -rn x src", self.root),
                         self.root)

    def test_existence_checks_use_the_command_directory(self):
        # The hook process runs elsewhere; `streams` exists only under the `cd` target.
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir("/")
        found = classifier.classify("cd ledger && git grep -n write_integrity_atomic streams", self.root, self.root)
        self.assertEqual(found[0].hint, "trufflepig-agent search 're:write_integrity_atomic file:ledger/streams/'")

    def test_regex_translation_keeps_filters_separate_from_pattern(self):
        found = classifier.classify("grep -rni 'spawn\\(entity' crates/", self.root, self.root)
        self.assertEqual(found[0].hint, "trufflepig-agent search 're:(?i)spawn(entity file:crates/'")

    def test_normalized_wildcards_do_not_become_names(self):
        self.assertEqual(classifier.definition_names(r"struct \w+Id"), [])
        self.assertEqual(classifier.definition_names(r"^\s*pub(crate)? fn\s+spawn_body"), ["spawn_body"])
        self.assertEqual(classifier.definition_names("impl.*Display for"), [])

    def test_csharp_language_aliases_are_canonicalized(self):
        for language in ("csharp", "cs", "c#"):
            with self.subTest(language=language):
                type_arg = "'c#'" if language == "c#" else language
                found = classifier.classify(f"rg -n 'class InvoiceService' --type {type_arg} src", self.root, self.root)
                self.assertEqual(found[0].hint, "trufflepig-agent search 'sym:InvoiceService file:src/ lang:csharp'")

    def test_php_extension_aliases_are_canonicalized(self):
        for suffix in ("php", "phtml"):
            with self.subTest(suffix=suffix):
                found = classifier.classify(
                    f"rg -n 'function refreshDelegation' -g '*.{suffix}' src", self.root, self.root
                )
                self.assertEqual(
                    found[0].hint,
                    f"trufflepig-agent search 'sym:refreshDelegation file:src/*.{suffix} lang:php'",
                )


class CacheKeyTests(unittest.TestCase):
    def test_cache_key_is_blake3_of_the_root_path(self):
        self.assertEqual(cache_key.blake3_hex(b""),
                         "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262")
        self.assertEqual(cache_key.blake3_hex(b"abc"),
                         "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85")
        self.assertIsNone(cache_key.blake3_hex(b"x" * 1025))


class HookTests(unittest.TestCase):
    def setUp(self):
        self.scratch = scratch_dir("trufflepig-steer-hook-")
        self.addCleanup(self.scratch.cleanup)
        base = Path(self.scratch.name)
        self.repo = base / "repo"
        (self.repo / "crates").mkdir(parents=True)
        (self.repo / ".git").mkdir()
        config = base / "config/trufflepig"
        config.mkdir(parents=True)
        (config / "space.toml").write_text(f'[workspace]\nname = "space"\n\n[members.lunatic]\npath = "{self.repo}"\n')
        (config / "workspaces.toml").write_text('workspaces = ["space.toml"]\n')
        self.state = base / "state"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("TRUFFLEPIG", "CLAUDE"))}
        self.env.update(HOME=str(base), XDG_CONFIG_HOME=str(base / "config"), XDG_STATE_HOME=str(self.state),
                        XDG_CACHE_HOME=str(base / "cache"))

    def run_hook(self, command, harness="claude", event="PreToolUse", cwd=None, mode=None, agent="",
                 tool="Bash", tool_input=None):
        payload = {"hook_event_name": event, "tool_name": tool, "tool_input": tool_input or {"command": command},
                   "cwd": str(cwd or self.repo), "session_id": "s1", "agent_id": agent}
        env = dict(self.env, **({"TRUFFLEPIG_AGENT_STEER": mode} if mode else {}))
        return subprocess.run([sys.executable, str(PLUGIN / "hooks/steer-search.py"), harness],
                              input=json.dumps(payload), env=env, capture_output=True, text=True)

    def audit(self, harness="claude"):
        path = self.state / "trufflepig/agent-audit" / f"{harness}.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def write_call(self, signals, harness="claude", session="s1"):
        path = self.state / "trufflepig/agent-audit" / f"{harness}.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a") as handle:
            handle.write(json.dumps({"ts": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "harness": harness,
                                     "session": session, "origin_harness": harness,
                                     "identity_source": "observed", "origin_session": "s1",
                                     "cwd": str(self.repo), "verb": "search", "signals": signals}) + "\n")

    def test_claude_defaults_to_nudge_after_the_search_runs(self):
        pre = self.run_hook("grep -rn 'fn step' crates/")
        self.assertEqual((pre.returncode, pre.stdout), (0, ""))
        self.assertEqual(self.audit()[-1]["status"], "nudge")
        self.assertEqual(self.audit()[-1]["classes"], ["definition"])
        post = self.run_hook("grep -rn 'fn step' crates/", event="PostToolUse")
        output = json.loads(post.stdout)["hookSpecificOutput"]
        self.assertEqual(output["hookEventName"], "PostToolUse")
        self.assertIn("trufflepig-agent search 'sym:step file:crates/'", output["additionalContext"])
        # One PreToolUse observation per call, including suppressed repeats.
        self.run_hook("rg 'fn step' crates")
        self.assertEqual(self.audit()[-1]["signals"], ["steer_suppressed"])
        self.assertEqual(self.audit()[-1]["status"], "suppressed")
        self.assertEqual(self.run_hook("rg 'fn step' crates", event="PostToolUse").stdout, "")
        for cmd, actor, expected in [
            ("rg 'fn walk' crates", "", "sym:walk file:crates/"),
            ("rg 'fn step' .", "", "sym:step"),
            ("rg 'fn step' crates", "a2", "sym:step file:crates/"),
        ]:
            tip = self.context(self.run_hook(cmd, event="PostToolUse", agent=actor))
            self.assertIn(expected, tip)
        self.assertEqual(len(self.audit()), 2, "PostToolUse must not log a second record")

    def test_combined_search_only_nudges_unsatisfied_needs(self):
        cmd = "cat crates/body.rs; rg 'fn step' crates; rg 'fn step' crates"
        first = self.context(self.run_hook(cmd, event="PostToolUse"))
        self.assertEqual(first.count("trufflepig-agent"), 1)
        self.assertNotIn("body.rs", first)
        self.assertIn("sym:step", first)
        more = self.context(self.run_hook(cmd + "; rg 'fn walk' crates", event="PostToolUse"))
        self.assertNotIn("sym:step", more)
        self.assertIn("sym:walk", more)

    def test_distinct_exclusions_change_the_lookup_and_unrepresentable_filters_do_not_block(self):
        for directory in ("tests", "examples"):
            cmd = f"rg 'fn step' -g '*.rs' -g '!{directory}/**'"
            tip = self.context(self.run_hook(cmd, event="PostToolUse"))
            self.assertIn(f"file:*.rs -file:{directory}/**", tip)
            self.assertEqual(self.run_hook(cmd, event="PostToolUse").stdout, "")
        for flags in ("-g '!tests/**' -g 'tests/keep.rs'", "-g '!tests/[ab]*'", "--iglob '*.RS'",
                      "-g '*.{js,ts}'", "-g 'src/*.rs' crates", "--type-not rust"):
            with self.subTest(flags=flags):
                result = self.run_hook(f"rg 'fn step' {flags}", mode="strict")
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))

    def test_identifier_match_semantics_survive_steering_and_suppression(self):
        for command, expected in [
            ("rg foo_bar crates/", "re:foo_bar"),
            (r"rg '\bfoo_bar\b' crates/", r"re:\bfoo_bar\b"),
            (r"rg -i '\bfoo_bar\b' crates/", r"re:(?i)\bfoo_bar\b"),
        ]:
            tip = self.context(self.run_hook(command, event="PostToolUse"))
            self.assertIn(f"trufflepig-agent search '{expected} file:crates/'", tip)
            self.assertEqual(self.run_hook(command, event="PostToolUse").stdout, "")
        for flag in ("--invert-match", "-P", "--smart-case", "--multiline", "-is"):
            result = self.run_hook(f"rg {flag} foo_bar crates/", mode="strict")
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""), flag)

    def test_native_grep_keeps_case_mode_and_ignores_multiline_requests(self):
        options = {"pattern": r"\bfoo_bar\b", "path": "crates", "-i": True}
        tip = self.context(self.run_hook("", event="PostToolUse", tool="Grep", tool_input=options))
        self.assertIn(r"re:(?i)\bfoo_bar\b file:crates/", tip)
        result = self.run_hook("", mode="strict", tool="Grep", tool_input=dict(options, multiline=True))
        self.assertEqual(result.stdout, "")

    def test_grep_tool_preserves_kind_and_path_when_choosing_a_first_lookup(self):
        for glob, expected in [("*.py", "re:class Wallet file:crates/*.py"),
                               ("*.cs", "sym:Wallet file:crates/*.cs lang:csharp")]:
            with self.subTest(glob=glob):
                tip = self.context(self.run_hook("", event="PostToolUse", tool="Grep", tool_input={
                    "pattern": "class Wallet", "path": "crates", "glob": glob,
                }))
                self.assertIn(f"trufflepig-agent search '{expected}'", tip)

    def test_other_harnesses_nudge_at_pre_without_affecting_explicit_blocks(self):
        cmd = "rg 'fn step' crates"
        self.assertIn("sym:step", self.run_hook(cmd, harness="kimi", mode="nudge").stdout)
        self.assertEqual(self.run_hook(cmd, harness="kimi", mode="nudge").stdout, "")
        self.assertEqual(self.audit("kimi")[-1]["status"], "suppressed")
        self.assertEqual(self.run_hook(cmd, harness="kimi").returncode, 2)
        self.assertEqual(self.run_hook(cmd, harness="kimi", mode="strict").returncode, 2)
        self.assertIn("sym:step", self.run_hook(cmd, harness="muse", mode="nudge").stdout)

    def test_hook_uses_configured_mode_and_environment_override(self):
        config = Path(self.env["XDG_CONFIG_HOME"]) / "trufflepig/agent-runtime.json"
        config.write_text(json.dumps({"steer": {"claude": "strict", "default": "off"}}))
        result = self.run_hook("grep -rn 'fn step' crates/")
        self.assertEqual(json.loads(result.stdout)["hookSpecificOutput"]["permissionDecision"], "deny")
        self.assertEqual(self.audit()[-1]["options"]["mode"], "strict")
        override = self.run_hook("grep -rn 'fn step' crates/", mode="NUDGE")
        self.assertEqual(override.stdout, "")
        self.assertEqual(self.audit()[-1]["options"]["mode"], "nudge")

    def context(self, result, event="PostToolUse"):
        output = json.loads(result.stdout)["hookSpecificOutput"]
        self.assertEqual(output["hookEventName"], event)
        return output["additionalContext"]

    def test_native_reads_stay_silent_and_observable(self):
        (self.repo / "crates/body.rs").write_text("")
        for mode in ("strict", "nudge", "block"):
            for event in ("PreToolUse", "PostToolUse"):
                result = self.run_hook("sed -n 120,200p crates/body.rs", mode=mode, event=event)
                self.assertEqual((result.returncode, result.stdout), (0, ""))
        self.assertEqual([row["status"] for row in self.audit()], ["allow"] * 3)
        self.assertTrue(all(row["classes"] == ["read"] for row in self.audit()))
        legacy = self.run_hook("cat crates/body.rs", harness="kimi")
        self.assertEqual((legacy.returncode, legacy.stdout), (0, ""))
        self.assertEqual(self.run_hook("", tool="Read", tool_input={"file": "crates/body.rs"}).stdout, "")
        self.assertFalse((self.state / "trufflepig/steer-nudge").exists())

    def test_piped_and_chained_trufflepig_calls_get_a_tip(self):
        piped = self.context(self.run_hook("trufflepig-agent refs mark_carrier_panel 2>&1 | head -80",
                                           event="PostToolUse"))
        self.assertIn("drops its coverage and `next:` footer", piped)
        self.assertEqual(self.run_hook("trufflepig-agent --help | head -30", event="PostToolUse").stdout, "")
        chained = self.context(self.run_hook("sed -n 25,50p crates/a.rs; trufflepig-agent search 'sym:step'",
                                             event="PostToolUse", agent="a2"))
        self.assertIn("without `;`, `&&`", chained)
        for quiet in ("trufflepig-agent refs step 2>&1", f"cd {self.repo} && trufflepig-agent search 'sym:step'"):
            self.assertEqual(self.run_hook(quiet, event="PostToolUse", agent="a3").stdout, "", quiet)
        # The tip is delivered once, after the call ran, and never logged as an escaped search.
        self.assertEqual(self.run_hook("trufflepig-agent refs x | head").stdout, "")
        self.assertEqual(self.audit(), [])
        self.assertEqual(self.run_hook("trufflepig-agent refs x | head", event="PostToolUse", mode="off").stdout, "")

    def test_agent_briefs_that_say_grep_get_lead_facing_context(self):
        brief = {"description": "find config", "subagent_type": "Explore",
                 "prompt": "Find where the web root is set. Just grep for sccache/RUSTC_WRAPPER in crates/."}
        result = self.run_hook("", tool="Agent", tool_input=brief)
        context = self.context(result, "PreToolUse")
        self.assertIn("says `Just grep for`", context)
        self.assertIn("lunatic is indexed by trufflepig", context)
        self.assertNotIn("permissionDecision", result.stdout)
        self.assertIn("trufflepig-agent search 're:sccache/RUSTC_WRAPPER file:crates/'", context)
        self.assertNotIn("updatedInput", result.stdout)
        self.assertEqual(self.run_hook("", tool="Agent", tool_input=brief).stdout, "")
        for name in ("step", "walk"):
            other = dict(brief, prompt=f"Grep for fn {name} in crates/.")
            tip = self.context(self.run_hook("", tool="Agent", tool_input=other), "PreToolUse")
            self.assertIn(f"trufflepig-agent search 'sym:{name} file:crates/'", tip)
            self.assertEqual(self.run_hook("", tool="Agent", tool_input=other).stdout, "")
        for prompt in ("Search with trufflepig-agent; never use grep for code.",
                       "Use trufflepig-agent instead of grep for definitions.",
                       "Summarize docs/plan.md."):
            quiet = self.run_hook("", tool="Agent", tool_input=dict(brief, prompt=prompt), agent="other")
            self.assertEqual(quiet.stdout, "", prompt)
        outside = Path(self.scratch.name) / "elsewhere"
        outside.mkdir()
        self.assertEqual(self.run_hook("", tool="Agent", tool_input=brief, cwd=outside).stdout, "")
        self.assertEqual(self.run_hook("", tool="Agent", tool_input=brief, event="PostToolUse").stdout, "")

    def test_explicit_worker_lookup_reaches_the_agent_input_without_changing_permissions(self):
        for target, expected in [("fn step in crates/", "sym:step file:crates/"),
                                 ("class Wallet in lib/check.py", "re:class Wallet file:lib/check.py"),
                                 ("fn step in crates/", "sym:step file:crates/")]:
            prompt = f"Review the parser.\nTrufflepig lookup: {target}"
            brief = {"description": "parser", "subagent_type": "Explore", "prompt": prompt}
            result = self.run_hook("", tool="Agent", tool_input=brief)
            output = json.loads(result.stdout)["hookSpecificOutput"]
            self.assertNotIn("permissionDecision", output)
            updated = output["updatedInput"]
            self.assertEqual({**updated, "prompt": prompt}, brief)
            self.assertTrue(updated["prompt"].startswith(prompt + "\n"))
            for text in (updated["prompt"], output["additionalContext"]):
                self.assertIn(f"trufflepig-agent search '{expected}'", text)
        self.assertEqual(self.audit(), [])

    def test_ambiguous_or_unsafe_lookup_requests_leave_the_worker_input_untouched(self):
        line = "Trufflepig lookup: fn step in crates/"
        for prompt in (line + "; echo unexpected", line + "\n" + line, f"```\n{line}\n```",
                       "Trufflepig lookup: fn step in ../outside/", "Trufflepig lookup: $(date)"):
            self.assertEqual(self.run_hook("", tool="Agent", tool_input={"prompt": prompt}).stdout, "")
        self.assertEqual(self.run_hook("", tool="Agent", tool_input={"prompt": line}, mode="off").stdout, "")

    def test_strict_denies_strong_classes_with_the_equivalent_command(self):
        result = self.run_hook("grep -rn 'fn step' crates/", mode="strict")
        output = json.loads(result.stdout)["hookSpecificOutput"]
        self.assertEqual(output["permissionDecision"], "deny")
        self.assertIn("sym:step", output["permissionDecisionReason"])
        self.assertIn("tp-fallback", output["permissionDecisionReason"])
        # Weak classes are only nudged.
        self.assertEqual(self.run_hook("grep -rn 'a.*b' crates/", mode="strict").stdout, "")

    def test_strict_allows_explicit_and_evidence_based_fallback(self):
        marked = self.run_hook("grep -rn 'fn step' crates/  # tp-fallback: macro-generated", mode="strict")
        self.assertEqual(marked.stdout, "")
        self.assertEqual(self.audit()[-1]["fallback"], "explicit tp-fallback")
        self.write_call(["no_hits"])
        after_empty = self.run_hook("grep -rn 'fn walk' crates/", mode="strict")
        self.assertEqual(after_empty.stdout, "")
        self.assertEqual(self.audit()[-1]["fallback"], "trufflepig returned no hits")

    def test_legacy_block_for_other_harnesses_uses_exit_two(self):
        result = self.run_hook("grep -rn 'fn step' crates/", harness="kimi")
        self.assertEqual(result.returncode, 2)
        self.assertIn("allowed again after one trufflepig-agent call", result.stderr)
        recent = self.state / "trufflepig/agent-recent/kimi" / f"{checkout.cwd_key(str(self.repo))}-s1"
        recent.parent.mkdir(parents=True)
        recent.write_text("x")
        self.assertEqual(self.run_hook("grep -rn 'fn step' crates/", harness="kimi").returncode, 0)

    def test_block_translates_globs_and_unlocks_from_the_runtime_fallback(self):
        glob = {"pattern": "crates/**/*steer*.py"}
        result = self.run_hook("", harness="kimi", tool="Glob", tool_input=glob)
        self.assertEqual(result.returncode, 2)
        self.assertIn("trufflepig-agent search 'steer .py file:crates/ kind:file'", result.stderr)
        self.assertNotIn("re:", result.stderr)
        # A sandboxed wrapper without a session records its call under the runtime directory.
        runtime = Path(self.scratch.name) / "runtime"
        (Path(self.env["XDG_CONFIG_HOME"]) / "trufflepig/agent-runtime.json").write_text(
            json.dumps({"runtime_dir": str(runtime)}))
        recent = runtime / "agent-recent/kimi" / f"{checkout.cwd_key(str(self.repo))}-unattributed"
        recent.parent.mkdir(parents=True)
        recent.write_text("x")
        self.assertEqual(self.run_hook("", harness="kimi", tool="Glob", tool_input=glob).returncode, 0)

    def test_pipe_filters_unindexed_directories_and_off_mode_are_silent(self):
        self.assertEqual(self.run_hook("cargo test 2>&1 | grep FAILED", mode="strict").stdout, "")
        outside = Path(self.scratch.name) / "elsewhere"
        outside.mkdir()
        self.assertEqual(self.run_hook("grep -rn 'fn step' .", cwd=outside, mode="strict").stdout, "")
        self.assertEqual(self.run_hook("grep -rn 'fn step' crates/", mode="off").stdout, "")
        self.assertEqual(self.audit(), [])

    def test_adoption_report_counts_escaped_searches_by_scope_and_class(self):
        self.run_hook("grep -rn 'fn step' crates/")
        self.run_hook("grep -rn 'LUNATIC_THREADS' crates/", agent="sub-1")
        self.run_hook("grep -rn 'fn walk' crates/", mode="strict")
        self.run_hook("sed -n 1,40p crates/a.rs")
        self.write_call([])
        result = subprocess.run([sys.executable, str(PLUGIN / "bin/trufflepig-audit"), "--adoption", "--json",
                                 str(self.state / "trufflepig/agent-audit")], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = {row["scope"]: row for row in json.loads(result.stdout)["adoption"]}
        self.assertEqual(rows["main"]["classes"], {"definition": 1, "read": 1})
        self.assertEqual(rows["main"]["blocked"], 1)
        self.assertEqual((rows["main"]["reads"], rows["total"]["reads"]), (1, 1))
        self.assertEqual(rows["subagent"]["classes"], {"references": 1})
        self.assertEqual((rows["total"]["trufflepig"], rows["total"]["escaped"], rows["total"]["adoption"]), (1, 2, 0.333))

    def test_wrapper_and_hook_group_by_observed_origin_and_effective_actor(self):
        child = identity.subagent_session("s1", "worker")
        for agent, session in (("", "s1"), ("worker", child)):
            self.run_hook("rg 'fn step' crates", agent=agent)
            self.write_call([], session=session)
        result = subprocess.run([sys.executable, str(PLUGIN / "bin/trufflepig-audit"), "--json",
                                 "--origin-session", "s1", str(self.state / "trufflepig/agent-audit")],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = json.loads(result.stdout)["sessions"]
        self.assertCountEqual([row["session"] for row in rows], ["s1", child])
        for row in rows:
            self.assertEqual((row["identity_source"], row["origin_harness"], row["origin_session"]),
                             ("observed", "claude", "s1"))
            self.assertEqual((row["hooks"], row["calls"]), (1, 1))

    def test_sessionless_steer_records_stay_unattributed(self):
        payload = {"hook_event_name": "PreToolUse", "tool_name": "Bash", "cwd": str(self.repo),
                   "tool_input": {"command": "grep -rn 'fn step' crates/"}}
        subprocess.run([sys.executable, str(PLUGIN / "hooks/steer-search.py"), "claude"],
                       input=json.dumps(payload), env=self.env, capture_output=True, text=True, check=True)
        self.assertIsNone(self.audit()[-1]["session"])
        self.assertIsNone(self.audit()[-1]["origin_session"])
        table = subprocess.run([sys.executable, str(PLUGIN / "bin/trufflepig-audit"),
                                str(self.state / "trufflepig/agent-audit")], env=self.env, capture_output=True, text=True)
        self.assertEqual(table.stderr, "")
        self.assertIn("claude\tunattributed\t", table.stdout)

    def test_suggestions_move_into_the_checkout_the_search_ran_in(self):
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t",
                        "commit", "-q", "--allow-empty", "-m", "init"], check=True)
        worktree = Path(self.scratch.name) / "worktrees/lunatic-w4-COL"
        subprocess.run(["git", "-C", str(self.repo), "worktree", "add", "-q", str(worktree)], check=True)
        (worktree / "crates").mkdir()
        for command in (f"cd {worktree} && grep -rn 'fn tick' crates", f"git -C {worktree} grep -n 'fn tick' crates"):
            tip = self.context(self.run_hook(command, event="PostToolUse", agent=command))
            self.assertIn(f"-> cd {worktree} && trufflepig-agent search 'sym:tick file:crates/'", tip)
        # The same checkout needs no `cd`; a session outside any checkout does.
        same = self.context(self.run_hook("cd crates && grep -rn 'fn tick' .", event="PostToolUse", agent="s"))
        self.assertIn("-> trufflepig-agent search 'sym:tick file:crates/'", same)
        outside = Path(self.scratch.name) / "elsewhere"
        outside.mkdir()
        tip = self.context(self.run_hook(f"cd {self.repo} && grep -rn 'fn tick' crates", event="PostToolUse",
                                         cwd=outside))
        self.assertIn(f"-> cd {self.repo} && trufflepig-agent search", tip)

    def test_unrelated_commands_do_not_choose_the_search_checkout(self):
        outside = Path(self.scratch.name) / "elsewhere"
        outside.mkdir()
        tip = self.context(self.run_hook(f"echo prep && cd {self.repo} && grep -rn 'fn tick' crates",
                                         event="PostToolUse", cwd=outside, agent="echo-cd-search"))
        self.assertIn(f"-> cd {self.repo} && trufflepig-agent search 'sym:tick file:crates/'", tip)

    def test_malformed_payloads_never_fail_the_tool_call(self):
        for payload in ('{"cwd": 123, "tool_name": "Bash", "tool_input": {"command": "grep -rn x ."}}',
                        '{"tool_name": "Bash", "tool_input": {"command": ["grep", 5]}, "cwd": {}}', "[]", "{"):
            result = subprocess.run([sys.executable, str(PLUGIN / "hooks/steer-search.py"), "claude"],
                                    input=payload, env=self.env, capture_output=True, text=True)
            self.assertEqual((result.returncode, result.stdout), (0, ""), payload)
        self.assertIn("steering unavailable", subprocess.run(
            [sys.executable, str(PLUGIN / "hooks/steer-search.py"), "claude"],
            input='{"cwd": 123, "tool_name": "Bash", "tool_input": {"command": "grep -rn x ."}}',
            env=self.env, capture_output=True, text=True).stderr)

    def test_nested_linked_worktree_is_its_own_checkout(self):
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t",
                        "commit", "-q", "--allow-empty", "-m", "init"], check=True)
        worktree = self.repo / ".worktrees/feature"
        subprocess.run(["git", "-C", str(self.repo), "worktree", "add", "-q", str(worktree)], check=True)
        (worktree / "crates").mkdir()
        # Registry paths resolve through XDG_CONFIG_HOME, so probe in a child process.
        env =dict(os.environ, XDG_CONFIG_HOME=self.env["XDG_CONFIG_HOME"])
        probe = subprocess.run([sys.executable, "-c", (
            "import sys; sys.path.insert(0, sys.argv[1]); import trufflepig_checkout as k, trufflepig_classify as s; from pathlib import Path; "
            "c = k.indexed_checkout(Path(sys.argv[2])); print(c.checkout, c.member); "
            "print(s.classify(\"grep -rn 'fn step' crates/\", Path(sys.argv[2]).parent, c.checkout)[0].hint)"),
            str(PLUGIN / "hooks"), str(worktree / "crates")], env=env, capture_output=True, text=True)
        self.assertEqual(probe.returncode, 0, probe.stderr)
        checkout, hint = probe.stdout.splitlines()
        self.assertEqual(checkout, f"{worktree} lunatic")
        self.assertEqual(hint, "trufflepig-agent search 'sym:step file:crates/'")

    def test_runtime_config_selects_mode_per_harness(self):
        path = Path(self.env["XDG_CONFIG_HOME"]) / "trufflepig/agent-runtime.json"
        path.write_text(json.dumps({"steer": {"claude": "strict"}}))
        result = self.run_hook("grep -rn 'fn step' crates/")
        self.assertEqual(json.loads(result.stdout)["hookSpecificOutput"]["permissionDecision"], "deny")

    def test_subagents_receive_search_context_at_start(self):
        payload = {"hook_event_name": "SubagentStart", "session_id": "abc123",
                   "cwd": str(self.repo / "crates"), "agent_id": "agent-abc123",
                   "agent_type": "Explore", "transcript_path": "/home/user/.claude/projects/project/abc123.jsonl"}
        env_file = Path(self.scratch.name) / "claude.env"
        env_file.write_text("export TRUFFLEPIG_CLAUDE_SESSION=abc123\n")
        result = subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")], input=json.dumps(payload),
                                env=dict(self.env, CLAUDE_ENV_FILE=str(env_file)), capture_output=True, text=True)
        output = json.loads(result.stdout)["hookSpecificOutput"]
        self.assertEqual(output["hookEventName"], "SubagentStart")
        self.assertIn("trufflepig-agent --session claude-agent-", output["additionalContext"])
        self.assertIn("Searches need no prefix", output["additionalContext"])
        self.assertIn("trufflepig-agent search 'sym:NAME'", output["additionalContext"])
        self.assertIn("one trufflepig-agent command per Bash call", output["additionalContext"])
        self.assertIn("trufflepig-agent search 're:TEXT'", output["additionalContext"])
        self.assertIn("native reader", output["additionalContext"])
        self.assertIn("ws:home", output["additionalContext"])
        self.assertIn("ws:all", output["additionalContext"])
        self.assertNotIn("parent index", output["additionalContext"])
        self.assertNotIn("briefing subagents", output["additionalContext"])
        self.assertEqual(env_file.read_text(), "export TRUFFLEPIG_CLAUDE_SESSION=abc123\n",
                         "subagents must not rewrite the parent's session environment")
        payload["cwd"] = self.scratch.name
        result = subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")], input=json.dumps(payload),
                                env=self.env, capture_output=True, text=True)
        unindexed = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]
        self.assertIn("--session claude-agent-", unindexed)
        self.assertNotIn("trufflepig-agent search", unindexed)
        result = subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")],
                                input=json.dumps(dict(payload, cwd=str(self.repo))),
                                env=dict(self.env, TRUFFLEPIG_AGENT_STEER="off"), capture_output=True, text=True)
        steered_off = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]
        self.assertIn("--session claude-agent-", steered_off)
        self.assertNotIn("trufflepig-agent search", steered_off)

    def test_standalone_indexed_git_root_gets_session_context(self):
        standalone = Path(self.scratch.name) / "standalone"
        (standalone / ".git").mkdir(parents=True)
        (standalone / "src").mkdir()
        payload = {"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(standalone / "src")}

        def start():
            return subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")],
                                  input=json.dumps(payload), env=self.env, capture_output=True, text=True)

        self.assertEqual(start().stdout, "")
        key = cache_key.blake3_hex(os.fsencode(str(standalone.resolve())))
        cache = Path(self.env["XDG_CACHE_HOME"]) / "trufflepig" / key
        cache.mkdir(parents=True)
        (cache / "index.sqlite3").write_bytes(b"")
        context = json.loads(start().stdout)["hookSpecificOutput"]["additionalContext"]
        self.assertIn("This checkout (standalone) is indexed by trufflepig", context)
        self.assertNotIn("ws:home", context)

    def test_session_context_only_inside_indexed_checkouts(self):
        env_file = Path(self.scratch.name) / "claude.env"
        payload = {"hook_event_name": "SessionStart", "session_id": "s1", "cwd": str(self.repo / "crates")}
        result = subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")], input=json.dumps(payload),
                                env=dict(self.env, CLAUDE_ENV_FILE=str(env_file)), capture_output=True, text=True)
        context = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]
        self.assertIn("lunatic", context)
        self.assertIn("Trufflepig lookup: fn NAME in src/", context)
        self.assertIn("one first lookup with the actual target", context)
        self.assertIn("briefing subagents", context)
        payload["cwd"] = self.scratch.name
        result = subprocess.run([sys.executable, str(PLUGIN / "hooks/claude-session.py")], input=json.dumps(payload),
                                env=dict(self.env, CLAUDE_ENV_FILE=str(env_file)), capture_output=True, text=True)
        self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
