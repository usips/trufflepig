"""Exercise the wrapper boundary using an executable stand-in for the CLI."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest
from uuid import UUID
from contextlib import contextmanager
from importlib.machinery import SourceFileLoader
from unittest.mock import patch

from scratch_dir import scratch_dir

PLUGIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PLUGIN / "bin"))
from trufflepig_audit_response import parse_lines_response  # noqa: E402
from trufflepig_board_audit import audit_arguments  # noqa: E402
from trufflepig_board_notices import board_session_known, pending_after, remember_board_session  # noqa: E402


class HarnessResolutionTests(unittest.TestCase):
    def setUp(self):
        loader = SourceFileLoader("trufflepig_agent_wrapper_test", str(PLUGIN / "bin/trufflepig-agent"))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        self.wrapper = importlib.util.module_from_spec(spec)
        loader.exec_module(self.wrapper)

    @contextmanager
    def ancestry(self, names):
        """Fake /proc so the parent chain is `names`, nearest first, then init."""
        pids = [101 + index for index in range(len(names))]
        processes = {}
        for index, (pid, name) in enumerate(zip(pids, names)):
            parent = pids[index + 1] if index + 1 < len(pids) else 1
            processes[f"/proc/{pid}/comm"] = f"{name}\n"
            processes[f"/proc/{pid}/stat"] = f"{pid} ({name}) S {parent} 0\n"

        def read_text(path, *args, **kwargs):
            if str(path) not in processes:
                raise FileNotFoundError(str(path))
            return processes[str(path)]

        with (patch.object(self.wrapper.os, "getppid", return_value=pids[0] if pids else 1),
              patch.object(self.wrapper.Path, "read_text", autospec=True, side_effect=read_text)):
            yield

    def native_detection(self, environment, names):
        with patch.dict(os.environ, environment, clear=True), self.ancestry(names):
            return self.wrapper.detect_native_harness()

    def test_native_environment_priority_matches_rust_and_beats_claims(self):
        with patch.dict(os.environ, {
            "GROK_SESSION_ID": "grok-session", "OMPCODE": "1", "CLAUDECODE": "1",
            "CODEX_THREAD_ID": "codex-thread", "TRUFFLEPIG_AGENT_HARNESS": "kimi",
        }, clear=True), self.ancestry([]):
            self.assertEqual(self.wrapper.detect_native_harness(), "grok")
            self.assertEqual(self.wrapper.resolve_caller({"--client": "human"}).harness, "grok")
        with patch.dict(os.environ, {"OMPCODE": "1", "CLAUDECODE": "1"}, clear=True), self.ancestry([]):
            self.assertEqual(self.wrapper.detect_native_harness(), "omp")

    def test_nearest_process_fallback_precedes_wrapper_hint(self):
        with (patch.dict(os.environ, {"TRUFFLEPIG_AGENT_HARNESS": "kimi"}, clear=True),
              self.ancestry(["python", "codex", "claude"])):
            self.assertEqual(self.wrapper.detect_native_harness(), "codex")
            self.assertEqual(self.wrapper.resolve_caller({"--client": "claude"}).harness, "codex")

    def test_nearest_marked_ancestor_decides_between_nested_harnesses(self):
        environment = {"CLAUDECODE": "1", "TRUFFLEPIG_CLAUDE_SESSION": "claude-parent",
                       "CODEX_THREAD_ID": "codex-child"}
        self.assertEqual(self.native_detection(environment, ["bash", "codex", "claude"]), "codex")
        self.assertEqual(self.native_detection(environment, ["bash", "claude", "codex"]), "claude")
        with patch.dict(os.environ, environment, clear=True):
            self.assertEqual(self.wrapper.native_session("codex"), "codex-child")
            self.assertEqual(self.wrapper.native_session("claude"), "claude-parent")

    def test_minimax_process_detection_respects_nested_marker_precedence(self):
        self.assertEqual(self.wrapper.harness_for_process("minimax-code"), "minimax")
        for unrelated in (
            "mcode", "minimax", "minimax-code-worker", "Minimax-code", "node", "bun"
        ):
            with self.subTest(unrelated=unrelated):
                self.assertIsNone(self.wrapper.harness_for_process(unrelated))

        environment = {"CLAUDECODE": "1", "TRUFFLEPIG_AGENT_HARNESS": "codex"}
        self.assertEqual(self.native_detection(
            environment, ["bash", "minimax-code", "claude"]), "minimax")
        self.assertEqual(self.native_detection(
            environment, ["bash", "claude", "minimax-code"]), "claude")
        with patch.dict(os.environ, environment, clear=True), self.ancestry(
            ["bash", "minimax-code", "claude"]
        ):
            self.assertEqual(self.wrapper.resolve_caller({"--client": "human"}).harness, "minimax")

        self.assertEqual(self.native_detection({}, ["bash", "minimax-code"]), "minimax")
        self.assertEqual(self.native_detection(
            {}, ["bash", "codex", "minimax-code"]), "codex")

        distant_minimax = ["bash", "kimi-cli", "claude", "minimax-code"]
        self.assertEqual(self.native_detection(environment, distant_minimax), "claude")

    def test_non_minimax_processes_keep_environment_marker_precedence(self):
        self.assertEqual(self.native_detection(
            {"CLAUDECODE": "1"}, ["bash", "codex", "claude"]), "claude")

    def test_nested_markers_without_a_marked_ancestor_keep_the_fixed_order(self):
        environment = {"CLAUDECODE": "1", "TRUFFLEPIG_CLAUDE_SESSION": "claude-parent",
                       "CODEX_THREAD_ID": "codex-child"}
        for names in ([], ["bash", "zsh"]):
            with self.subTest(names=names):
                self.assertEqual(self.native_detection(environment, names), "claude")

    def test_unrelated_kimi_and_muse_variables_do_not_mark_a_shell(self):
        environment = {"KIMI_API_KEY": "key", "MUSE_MODEL": "model"}
        self.assertIsNone(self.native_detection(environment, []))
        self.assertIsNone(self.native_detection(environment, ["bash", "zsh"]))

    def test_documented_kimi_and_muse_session_markers_detect_their_harness(self):
        self.assertEqual(self.native_detection({"KIMI_SESSION_ID": "kimi-7"}, []), "kimi")
        self.assertEqual(self.native_detection({"MUSE_SESSION_ID": "muse-7"}, []), "muse")
        self.assertEqual(self.native_detection({"KIMI_API_KEY": "key"}, ["bash", "kimi-cli"]), "kimi")


class NextFooterTests(unittest.TestCase):
    def test_bare_cursor_from_every_footer_shape(self):
        handle = "0" * 12
        shapes = {
            "next: 4f2a@20": "4f2a@20",
            "next: more 4f2a@20\nhint: -n 100 raises the page size": "4f2a@20",
            "next: more 4f2a@20 (-n N raises the page size)": "4f2a@20",
            "next: more 4f2a@20 (-b N raises the token budget)": "4f2a@20",
            "next: more 4f2a@20": "4f2a@20",
            "next: show read:9c1e@4096": "read:9c1e@4096",
            "next: read:9c1e@4096": "read:9c1e@4096",
        }
        for footer, cursor in shapes.items():
            with self.subTest(footer=footer):
                page = f"{handle}:1\tsrc/a.rs:3-9\trun\n  4: fn run() {{\ncoverage: indexed 3/3\n{footer}\n"
                self.assertEqual(parse_lines_response(page.encode())["next"], cursor)


class BoardAuditVocabularyTests(unittest.TestCase):
    def test_every_board_subverb_keeps_its_structural_argument(self):
        for verb in ("feed", "attention", "history", "search", "web", "link", "unlink"):
            with self.subTest(verb=verb):
                self.assertEqual(audit_arguments("board", [verb, "P7.3"]), [verb, "P7.3"])

    def test_feedback_triage_keeps_entry_and_drops_note(self):
        self.assertEqual(audit_arguments("feedback", ["triage", "E512", "private note"]), ["triage", "E512"])


class CoverageLineTests(unittest.TestCase):
    def coverage(self, line):
        response = parse_lines_response(f"coverage: {line}\n".encode())
        members = {row["member"]: (row["state"], row["partial"], row["truncated"])
                   for row in response.get("coverage", [])} if isinstance(response.get("coverage"), list) else {}
        return members, response.get("annotations", []), response.get("scope")

    def test_member_states(self):
        shapes = {
            "lunatic complete": ("lunatic", ("searched", False, False)),
            "lunatic partial (20 unsearched: fact_limit) truncated": ("lunatic", ("searched", True, True)),
            "lunatic@lunatic-w3-L1 warming \u2192 served from lunatic index (3 files differ)":
                ("lunatic@lunatic-w3-L1", ("parent_fallback", False, False)),
            "lunatic@L1 warming \u2192 served from lunatic index (1 file differs)":
                ("lunatic@L1", ("parent_fallback", False, False)),
            "lunatic@L1 warming \u2192 served from lunatic index (no files differ)":
                ("lunatic@L1", ("parent_fallback", False, False)),
            "lunatic@L1 warming \u2192 served from lunatic index (differences unknown) truncated":
                ("lunatic@L1", ("parent_fallback", False, True)),
            "lunatic@L1 warming (no parent index)": ("lunatic@L1", ("warming", False, False)),
            "lunatic@L1 unavailable (database is locked)": ("lunatic@L1", ("unavailable", False, False)),
            "tgstation timed out": ("tgstation", ("timed_out", False, False)),
        }
        for line, (name, fields) in shapes.items():
            with self.subTest(line=line):
                self.assertEqual(self.coverage(line)[0], {name: fields})

    def test_diagnosis_parts_are_annotations_not_members(self):
        annotations = [
            "file:web/ matched 0 indexed paths (nearest: crates/web/src/lib.rs)",
            "-file:tests/ matched 0 indexed paths",
            "lang:markdown matched 0 files",
            "filters file:web/ lang:rust matched 0 files",
            "refs 14 sites in 5 files",
        ]
        for annotation in annotations:
            with self.subTest(annotation=annotation):
                members, found, scope = self.coverage(f"lunatic complete; {annotation}; scope home")
                self.assertEqual(members, {"lunatic": ("searched", False, False)})
                self.assertEqual((found, scope), ([annotation], "home"))
        members, found, scope = self.coverage(
            "lunatic@L1 warming \u2192 served from lunatic index (no files differ); refs 3 sites in 1 files; "
            "semantic partial; scope home (warming; ws:all searches 3 members)")
        self.assertEqual(list(members), ["lunatic@L1"])
        self.assertEqual(found, ["refs 3 sites in 1 files"])
        self.assertEqual(scope, "home (warming; ws:all searches 3 members)")


class AgentWrapperTests(unittest.TestCase):
    def setUp(self):
        self.scratch = scratch_dir("trufflepig-wrapper-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("TRUFFLEPIG", "ANTIGRAVITY", "GEMINI", "CODEX", "CLAUDE", "GROK", "KIMI", "MUSE", "OPENCODE", "AGENT_SESSION",
                                           "OMP", "PI_"))}
        self.env.update(HOME=str(self.root), XDG_CONFIG_HOME=str(self.root / "config"),
                        XDG_STATE_HOME=str(self.root / "state"), TMPDIR=str(self.root),
                        CODEX_THREAD_ID="thread-one")
        self.fake = self.root / "fake cli"
        self.fake.write_text('''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
argv = sys.argv[1:]
pending = ("--json" in argv and "--limit" in argv and
           any(argv[index:index + 2] == ["board", "pending"] for index in range(len(argv) - 1)))
if pending:
    with Path(os.environ["CAPTURE"] + ".pending").open("a") as handle:
        handle.write(json.dumps(argv) + "\\n")
    stdout = os.environ.get("PENDING_RESPONSE", '{"api":10,"result":{"result":"pending","data":{"notices":[],"after":null,"through":0,"server_now":0,"generation":"0000000000000000","omitted":0}}}\\n')
    stderr = os.environ.get("PENDING_STDERR", "")
    exit_code = int(os.environ.get("PENDING_EXIT", "0"))
else:
    Path(os.environ["CAPTURE"]).write_text(json.dumps({"argv": argv, "spool": os.environ.get("TRUFFLEPIG_SPOOL_DIR"), "request_id": os.environ.get("TRUFFLEPIG_REQUEST_ID")}))
    stdout = os.environ.get("RESPONSE", '{"hits":[],"truncated":false}\\n')
    stderr = os.environ.get("STDERR", "")
    exit_code = int(os.environ.get("EXIT", "0"))
sys.stdout.buffer.write(stdout.encode())
sys.stderr.buffer.write(stderr.encode())
sys.exit(exit_code)
''')
        self.fake.chmod(0o755)
        self.env.update(TRUFFLEPIG_BINARY=str(self.fake), CAPTURE=str(self.root / "capture.json"))

    def run_wrapper(self, *args, cwd=None):
        return subprocess.run([str(PLUGIN / "bin/trufflepig-agent"), *args],
                              env=self.env, cwd=cwd or self.root, capture_output=True)

    def record(self, harness="codex", base=None):
        base = base or self.root / "state/trufflepig/agent-audit"
        return json.loads((base / f"{harness}.jsonl").read_text().splitlines()[-1])

    def last_record(self):
        """The newest audit row, whichever harness file it landed in."""
        logs = sorted((self.root / "state/trufflepig/agent-audit").glob("*.jsonl"),
                      key=lambda path: path.stat().st_mtime_ns)
        return json.loads(logs[-1].read_text().splitlines()[-1])

    def capture(self):
        return json.loads((self.root / "capture.json").read_text())

    def join_board(self, session, harness="codex"):
        """Mark `session` as a Board actor, as a successful `board hello` does."""
        folder = "claude-notices" if harness == "claude" else "board-notices"
        remember_board_session(actor=f"{harness}/{session}",
                               state_dir=self.root / "state/trufflepig" / folder)

    def pending_calls(self):
        path = self.root / "capture.json.pending"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def await_poll(self, harness="codex", session="thread-one", *, queued=False, failed=False):
        folder = "claude-notices" if harness == "claude" else "board-notices"
        path = self.root / "state/trufflepig" / folder / "notices.json"
        actor = f"{harness}/{session}"
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            state = json.loads(path.read_text())
            if failed:
                if self.record(harness)["verb"] == "hook:pending":
                    return
            elif actor in state.get("ready" if queued else "watermarks", {}):
                return
            time.sleep(0.01)
        self.fail(f"pending result did not arrive for {actor}")

    def test_trace_id_is_new_for_each_invocation_and_matches_the_child(self):
        self.env["TRUFFLEPIG_REQUEST_ID"] = "inherited"
        ids = []
        for _ in range(2):
            self.run_wrapper("search", "needle")
            row = self.record()
            ids.append(row["request_id"])
            self.assertEqual(ids[-1], self.capture()["request_id"])
            self.assertEqual(UUID(ids[-1]).version, 4)
            self.assertGreaterEqual(row["total_ms"], row["elapsed_ms"] + row["notice_ms"])
        self.assertNotEqual(*ids)

    def test_thread_groups_directories_and_separates_threads(self):
        other = self.root / "other directory"
        other.mkdir()
        self.run_wrapper("search", "token refill")
        self.run_wrapper("show", "handle", cwd=other)
        self.env["CODEX_THREAD_ID"] = "thread-two"
        self.run_wrapper("search", "token refill")
        result = subprocess.run([str(PLUGIN / "bin/trufflepig-audit"), "--harness", "codex", "--json"],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        sessions = {s["session"]: s["calls"] for s in json.loads(result.stdout)["sessions"]}
        self.assertEqual(sessions, {"thread-one": 2, "thread-two": 1})

    def test_claude_agent_override_beats_inherited_parent_session(self):
        self.env.update(CLAUDECODE="1", TRUFFLEPIG_CLAUDE_SESSION="parent-session",
                        CLAUDE_CODE_SESSION_ID="parent-session",
                        CLAUDE_SESSION_ID="not-a-documented-shell-session")
        self.run_wrapper("search", "x")
        self.assertEqual(self.record("claude")["session"], "parent-session")
        self.assertNotIn("--session", self.capture()["argv"])
        self.env["TRUFFLEPIG_SESSION"] = "claude-agent-stable"
        self.run_wrapper("search", "y")
        self.assertEqual(self.record("claude")["session"], "claude-agent-stable")
        self.run_wrapper("search", "y-again")
        self.assertEqual(self.record("claude")["session"], "claude-agent-stable")
        self.run_wrapper("--session", "cli-session", "search", "z")
        self.assertEqual(self.record("claude")["session"], "cli-session")

    def test_claude_without_session_source_remains_unattributed(self):
        self.env["CLAUDE_CODE_CHILD_SESSION"] = "1"
        self.run_wrapper("search", "x")
        self.assertIsNone(self.record("claude")["session"])
        self.assertNotIn("--session", self.capture()["argv"])
        self.assertEqual(self.pending_calls(), [])

    def test_inherited_claude_session_never_claims_parent_notices(self):
        self.env.update(CLAUDECODE="1", TRUFFLEPIG_CLAUDE_SESSION="parent-session")
        self.join_board("parent-session", "claude")
        self.join_board("claude-agent-stable", "claude")
        self.run_wrapper("search", "x")
        self.assertEqual(self.record("claude")["session"], "parent-session")
        self.assertEqual(self.pending_calls(), [])
        self.env["TRUFFLEPIG_SESSION"] = "claude-agent-stable"
        self.run_wrapper("search", "y")
        self.assertEqual(self.record("claude")["session"], "claude-agent-stable")
        self.await_poll("claude", "claude-agent-stable")
        calls = self.pending_calls()
        self.assertEqual(len(calls), 1)
        self.assertNotIn("--session", calls[0])

    def test_lane_states_are_audited_and_never_shown(self):
        page = ("0123456789ab:1\ta/x.rs:1-1\ncoverage: a complete; b complete; "
                "semantic unavailable\n")
        lanes = {"a": {"semantic": "ready", "rerank": "ready", "rerank_window": 32},
                 "b": {"semantic": "unavailable", "semantic_reason": "timed out", "rerank": "not_requested"}}
        self.env["RESPONSE"] = page + "lanes: " + json.dumps(lanes) + "\n"
        result = self.run_wrapper("search", "x")
        self.assertEqual(result.stdout.decode(), page)
        record = self.record()
        self.assertEqual(record["stdout_bytes"], len(page))
        self.assertEqual(record["coverage"]["a"]["semantic_status"], "ready")
        self.assertEqual(record["coverage"]["a"]["rerank_window"], 32)
        self.assertEqual(record["coverage"]["b"]["rerank_status"], "not_requested")
        self.assertEqual((record["coverage"]["b"]["semantic_status"], record["coverage"]["b"]["semantic_reason"]),
                         ("unavailable", "timed out"))
        self.assertIn("semantic_degraded", record["signals"])
        # An older binary prints no lane line; source text is never mistaken for one.
        self.env["RESPONSE"] = page
        self.assertEqual(self.run_wrapper("search", "x").stdout.decode(), page)
        source = 'a.json lines 1-1\nlanes: {"a":{}}\n'
        self.env["RESPONSE"] = source
        self.assertEqual(self.run_wrapper("show", "path:a.json").stdout.decode(), source)

    def test_sessions_that_never_used_the_board_are_not_polled(self):
        self.run_wrapper("search", "x")
        self.assertEqual(self.pending_calls(), [])
        self.assertLess(self.record()["notice_ms"], 1000)
        self.run_wrapper("board", "post", "P1", "note", "hi")
        self.await_poll()
        self.assertEqual(len(self.pending_calls()), 1)

    def test_a_slow_hook_poll_is_audited_instead_of_lost(self):
        self.fake.write_text("#!/bin/sh\nexec sleep 20\n")
        self.env["TRUFFLEPIG_AGENT_HOOK"] = "1"
        result = self.run_wrapper("board", "pending")
        self.assertEqual(result.returncode, 124)
        record = self.record()
        self.assertEqual((record["verb"], record["error"]), ("hook:pending", "timed_out:"))

    def test_failures_on_stderr_alone_fill_the_audit_error(self):
        self.env.update(RESPONSE="", STDERR="invalid_actor: pending requires a known board actor\n", EXIT="2")
        self.run_wrapper("board", "pending")
        self.assertEqual(self.record()["error"], "invalid_actor:")
        self.env["STDERR"] = "no_definition: no indexed definition named `x`\n"
        self.run_wrapper("show", "sym:x")
        self.assertTrue(self.record()["error"].startswith("no_definition: no indexed"))

    def test_hook_board_calls_are_audited_apart_and_skip_notice_polling(self):
        self.env["TRUFFLEPIG_AGENT_HOOK"] = "1"
        self.run_wrapper("board", "bye")
        self.assertEqual(self.record("codex")["verb"], "hook:bye")
        self.assertEqual(self.pending_calls(), [])
        del self.env["TRUFFLEPIG_AGENT_HOOK"]
        self.run_wrapper("search", "x")
        self.run_wrapper("--board", "triage", "feedback", "blocked", "wrong")
        argv = self.capture()["argv"]
        recent = json.loads(argv[argv.index("--recent-calls") + 1])
        self.assertEqual([call["verb"] for call in recent], ["search"])

    def test_successful_hello_or_claim_marks_the_session_until_bye(self):
        state = self.root / "state/trufflepig/claude-notices"
        self.env.update(CLAUDECODE="1", TRUFFLEPIG_SESSION="agent-one")

        def marked():
            return board_session_known(actor="claude/agent-one", state_dir=state)

        self.run_wrapper("board", "show")
        self.env["EXIT"] = "2"
        self.run_wrapper("board", "hello", "opus")
        self.assertFalse(marked(), "reads and failed hellos must not mark a session")
        del self.env["EXIT"]
        self.run_wrapper("board", "hello", "opus")
        self.await_poll("claude", "agent-one")
        self.assertTrue(marked())
        self.run_wrapper("board", "bye")
        self.assertFalse(marked())
        self.run_wrapper("board", "claim", "P1.2")
        self.assertTrue(marked())

    def test_claude_hello_and_claim_record_process_owner_and_explicit_bye_clears(self):
        state = self.root / "state/trufflepig/claude-notices"
        self.env.update(CLAUDECODE="1", TRUFFLEPIG_SESSION="lead-owned")
        loader = SourceFileLoader("trufflepig_wrapper_owner_test", str(PLUGIN / "bin/trufflepig-agent"))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        wrapper_module = importlib.util.module_from_spec(spec)
        loader.exec_module(wrapper_module)
        with patch.object(wrapper_module, "board_notice_state_dir", return_value=state), \
                patch.object(wrapper_module, "claude_process_owner", return_value="111:1000"):
            wrapper_module.track_board_session("claude", "lead-owned", "board", ["board", "hello", "opus"], 0)
            stored = json.loads((state / "notices.json").read_text(encoding="utf-8"))
            self.assertEqual(list(stored["sessions"]["claude/lead-owned"]["owners"]), ["111:1000"])
            wrapper_module.track_board_session("claude", "lead-owned", "board", ["board", "claim", "P1.2"], 0)
            stored = json.loads((state / "notices.json").read_text(encoding="utf-8"))
            self.assertEqual(list(stored["sessions"]["claude/lead-owned"]["owners"]), ["111:1000"])
            wrapper_module.track_board_session("claude", "lead-owned", "board", ["board", "bye"], 0, hook_call=False)
            self.assertFalse(board_session_known(actor="claude/lead-owned", state_dir=state))

    def test_board_scope_flag_consumes_its_value(self):
        self.run_wrapper("--board", "triage", "feedback", "blocked", "wrong")
        self.assertEqual(self.record("codex")["verb"], "feedback")
        self.assertIn("--recent-calls", self.capture()["argv"])

    def test_public_terms_with_leading_options_consume_the_hidden_footer(self):
        body = "123456789abc:1\ta.rs:1-1\ncoverage: indexed 1/1\n"
        self.env.update(RESPONSE=body + 'lanes: {"root":{"semantic_status":"ready"}}\n')
        for args in (("-n", "10", "search", "board"), ("--root", ".", "search", "feedback")):
            self.assertEqual(self.run_wrapper(*args).stdout.decode(), body)
            self.assertEqual(self.record()["verb"], "search")
            self.assertEqual(self.record()["args"], [args[-1]])
            self.assertEqual(self.record()["hits"], 1)

    def test_project_groups_survive_subdirectories_and_respect_explicit_roots(self):
        project = self.root / "checkout"
        source = project / "src"
        source.mkdir(parents=True)
        (project / ".git").write_text("gitdir: ../.git/worktrees/linked")
        self.run_wrapper("search", "kind:file", cwd=project)
        key = self.record()["project"]
        self.run_wrapper("search", "kind:file", cwd=source)
        self.assertEqual(self.record()["project"], key)
        self.run_wrapper("--root", ".", "search", "kind:file", cwd=source)
        self.assertNotEqual(self.record()["project"], key)
        self.run_wrapper("--root", "..", "search", "kind:file", cwd=source)
        self.assertEqual(self.record()["project"], key)

    def test_help_cannot_open_or_retire_a_board_session(self):
        state = self.root / "state/trufflepig/board-notices"
        def marked():
            return board_session_known(actor="codex/thread-one", state_dir=state)

        for flag in ("--help", "-h", "--version", "-V"):
            self.run_wrapper("board", "hello", flag)
            self.assertFalse(marked())
        self.join_board("thread-one")
        self.run_wrapper("board", "bye", "--help")
        self.assertTrue(marked())
        self.assertFalse(self.pending_calls())

    def test_explicit_client_and_origin_separate_repeats_and_feedback(self):
        self.env.update(TRUFFLEPIG_SESSION="shared", ANTIGRAVITY_AGENT="1")
        for suffix, client, query in (("1", "2nd", "keep"), ("2", "2nd", "redact"),
                                      ("1", "x" * 256, "private"), ("1", "2nd", "keep")):
            conversation = "efada7ae-7587-43a1-b3a6-cedad6ac36d" + suffix
            self.env["ANTIGRAVITY_CONVERSATION_ID"] = conversation
            self.run_wrapper("--client", client, "search", query)
            row = self.record("antigravity")
            self.assertEqual(row["claimed_client"], client)
            self.assertEqual(row["origin_session"], conversation)
            if query != "keep":
                self.run_wrapper("--client", client, "search", "keep")
                self.assertEqual(self.record("antigravity")["repeat_count"], 0)
        self.assertEqual(row["repeat_count"], 1)
        self.run_wrapper("--client", "2nd", "feedback", "wrong", "issue")
        argv = self.capture()["argv"]
        recent = json.loads(argv[argv.index("--recent-calls") + 1])
        self.assertEqual([r["args"] for r in recent], [["keep"], ["keep"]])

    def test_private_payload_never_enters_audit_or_feedback_attachment(self):
        secret = "SENTINEL-DO-NOT-STORE"
        self.env.update(EXIT="2", STDERR=f"error: invalid_body: {secret}\n",
                        RESPONSE=json.dumps({"error": f"invalid_body: {secret}"}))
        for args in (["--listen", "127.0.0.1:7341", "board", "post", "P7", "note", secret],
                     ["--unknown", "x", "feedback", "wrong", secret],
                     ["--root", "board", "post", "P7", secret],
                     ["--board-payload=" + secret, "bad", secret],
                     ["--future", "search", "board", "post", secret],
                     ["--budget", secret, "board", "post", "P7", "note", secret],
                     ["board", "post", "P7", "--format=" + secret, "--diagnostics", secret],
                     ["board", "post", "P7", "-n" + secret, "-b" + secret],
                     ["search", "--", "--board-payload=" + secret]):
            with self.subTest(args=args):
                self.assertEqual(self.run_wrapper(*args).returncode, 2)
                row = self.record()
                self.assertIn(row["verb"], {"board", "private"})
                self.assertEqual(row["error_reason"], "invalid_body")
                self.assertNotIn(secret, json.dumps(row))
        self.run_wrapper("feedback", "wrong", "another issue")
        argv = self.capture()["argv"]
        self.assertNotIn(secret, argv[argv.index("--recent-calls") + 1])

    def test_explicit_client_controls_actor_and_shared_runtime_queue(self):
        runtime = self.root / "runtime"
        config = self.root / "config/trufflepig/agent-runtime.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps({"runtime_dir": str(runtime)}))
        state = runtime / "board-notices"
        for client in ("custom", "different", "2nd"):
            args = ["--session", "same", "--client", client]
            self.assertEqual(self.run_wrapper(*args, "board", "hello", "worker").returncode, 0)
            self.assertTrue(board_session_known(actor=f"{client}/same", state_dir=state))
            self.assertFalse(board_session_known(actor="codex/same", state_dir=state))
            path = state / "notices.json"
            deadline = time.monotonic() + 5
            while f"{client}/same" not in json.loads(path.read_text()).get("watermarks", {}):
                if time.monotonic() >= deadline:
                    self.fail("missing actor-specific notice receipt")
                time.sleep(0.01)
            pending = self.pending_calls()[-1]
            self.assertEqual(pending[pending.index("--client") + 1], client)
            self.assertEqual(self.record()["origin_session"], "thread-one")
        self.run_wrapper("--session", "same", "--client", "custom", "board", "bye")
        self.assertTrue(board_session_known(actor="different/same", state_dir=state))
        self.assertFalse(board_session_known(actor="custom/same", state_dir=state))

    def test_grok_session_and_explicit_override(self):
        self.env["GROK_SESSION_ID"] = "grok-session"
        self.assertEqual(self.run_wrapper("search", "x").returncode, 0)
        self.assertEqual(self.record("grok")["session"], "grok-session")
        self.assertNotIn("--session", self.capture()["argv"])
        self.run_wrapper("--session", "explicit-session", "search", "y")
        self.assertEqual(self.record("grok")["session"], "explicit-session")
        argv = self.capture()["argv"]
        self.assertEqual(argv[argv.index("--session") + 1], "explicit-session")

    def test_flags_after_command_and_cli_attribution_win(self):
        self.env.update(TRUFFLEPIG_AGENT_HARNESS="muse", TRUFFLEPIG_SESSION="env-session")
        args = ["search", "quoted 'query' $(literal)", "--json", "--session=cli-session", "--client", "custom"]
        result = self.run_wrapper(*args)
        self.assertEqual(result.returncode, 0)
        argv = self.capture()["argv"]
        self.assertNotIn("--format", argv)
        self.assertEqual(argv[-len(args):], args)
        self.assertEqual(self.record("codex")["session"], "cli-session")
        self.assertEqual(self.record("codex")["claimed_client"], "custom")
        self.assertEqual(self.record("codex")["args"], [args[1]])

    def test_explicit_client_claim_is_preserved_inside_observed_harness(self):
        result = self.run_wrapper("--client", "human", "search", "x")
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.capture()["argv"]
        client_index = argv.index("--client")
        self.assertEqual(argv[client_index + 1], "human")
        self.assertEqual(self.record("codex")["harness"], "codex")
        self.assertEqual(self.record("codex")["claimed_client"], "human")

    def test_environment_overrides_detection(self):
        self.join_board("explicit")
        self.env.update(TRUFFLEPIG_AGENT_HARNESS="kimi", TRUFFLEPIG_SESSION="explicit")
        self.run_wrapper("search", "x")
        self.assertEqual(self.record("codex")["session"], "explicit")
        self.assertNotIn("--session", self.capture()["argv"])
        self.await_poll(session="explicit")
        self.assertNotIn("--session", self.pending_calls()[0])

    def test_empty_navigation_results_signal_no_hits(self):
        hit = "0123456789ab:1\ta.rs:1-1\n  1: x\ncoverage: indexed 1/1\n"
        for args, response, stderr, code, expected in (
            (("refs", "x"), "coverage: indexed 1/1; refs 0 sites in 0 files\n", "", "0", True),
            (("map", "README.md"), "coverage: indexed 1/1\n", "", "0", True),
            (("show", "sym:x"), "", "no_definition: no indexed definition named `x`\n", "2", True),
            (("show", "path:a.rs:1-1"), "a.rs lines 1-1\n1\tfn a() {}\nverified: current file\n", "", "0", False),
            (("refs", "x"), hit, "", "0", False),
        ):
            with self.subTest(args=args, response=response):
                self.env.update(RESPONSE=response, STDERR=stderr, EXIT=code)
                self.run_wrapper(*args)
                self.assertEqual("no_hits" in self.last_record()["signals"], expected)

    def test_unattributed_calls_record_recent_use_by_directory(self):
        del self.env["CODEX_THREAD_ID"]
        self.env["TRUFFLEPIG_AGENT_HARNESS"] = "kimi"
        self.run_wrapper("search", "x")
        key = hashlib.sha256(str(self.root).encode()).hexdigest()[:12]
        recent = list((self.root / "state/trufflepig/agent-recent").glob(f"*/{key}-unattributed"))
        self.assertEqual(len(recent), 1, recent)

    def test_wrapper_harness_hint_is_used_without_native_markers(self):
        del self.env["CODEX_THREAD_ID"]
        self.env.update(TRUFFLEPIG_AGENT_HARNESS="kimi", TRUFFLEPIG_SESSION="explicit")
        self.run_wrapper("search", "x")
        self.assertEqual(self.record("kimi")["session"], "explicit")
        self.assertIsNone(self.record("kimi")["origin_harness"])

    def test_passive_notice_adds_bounded_json_and_uses_a_separate_watermark(self):
        self.join_board("thread-one")
        now = int(time.time())
        pending = {
            "notices": [{"seq": 24, "kind": "entry", "reason": "question",
                         "entry": {"id": "E24", "plan": "P7", "kind": "question",
                                   "body": "PRIVATE_BOARD_BODY", "refs": ["P7.3"],
                                   "model": "gpt-6-luna", "created_at": now - 120}}],
            "after": None, "through": 25, "server_now": now,
            "generation": "dddddddddddddddd", "omitted": 0,
        }
        self.env.update(RESPONSE='{"status":"ok","hits":[],"truncated":false}\n',
                        PENDING_RESPONSE=json.dumps({"api": 10, "result": {
                            "result": "pending", "data": pending}}) + "\n")
        first = self.run_wrapper("--json", "search", "first")
        self.assertNotIn("board_pending", json.loads(first.stdout))
        self.await_poll(queued=True)
        self.assertIsNone(pending_after("codex/thread-one", self.root / "state/trufflepig/board-notices"))
        result = self.run_wrapper("--json", "search", "needle")
        self.assertEqual(result.returncode, 0, result.stderr)
        output = json.loads(result.stdout)
        self.assertEqual(output["hits"], [])
        metadata = output["board_pending"]
        self.assertEqual(metadata["notices"], [{"seq": 24, "kind": "question",
                                                "entry_id": "E24", "task": "P7.3"}])
        self.assertNotIn("PRIVATE_BOARD_BODY", result.stdout.decode())
        self.assertLessEqual(len(json.dumps(metadata).encode()), 384)
        self.assertEqual(pending_after("codex/thread-one", self.root / "state/trufflepig/board-notices"), 25)
        calls = self.pending_calls()
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][-2:], ["board", "pending"])
        self.assertEqual(calls[0][calls[0].index("--limit") + 1], "8")
        self.assertNotIn("--session", calls[0])
        self.assertNotIn("--session", self.capture()["argv"])

        second = self.run_wrapper("--json", "search", "again")
        self.assertEqual(json.loads(second.stdout), {"status": "ok", "hits": [], "truncated": False})
        self.assertEqual(len(self.pending_calls()), 1)

    def test_lines_notice_uses_one_fixed_safe_footer(self):
        self.join_board("thread-one")
        pending = {"notices": [{"seq": 9, "kind": "entry", "reason": "claim",
                                "entry": {"id": "E9", "kind": "claim", "body": "private"}}],
                   "after": None, "through": 9, "server_now": 1000,
                   "generation": "eeeeeeeeeeeeeeee", "omitted": 0}
        self.env.update(RESPONSE="Search finished", PENDING_RESPONSE=json.dumps({"api": 10,
                        "result": {"result": "pending", "data": pending}}))
        self.assertEqual(self.run_wrapper("search", "first").stdout, b"Search finished")
        self.await_poll(queued=True)
        result = self.run_wrapper("search", "needle")
        self.assertEqual(result.stdout,
                         b"Search finished\nboard: 1 pending notice; run trufflepig-agent board pending\n")
        self.assertNotIn(b"private", result.stdout)

    def test_empty_success_can_carry_notice_footer(self):
        self.join_board("thread-one")
        pending = {"notices": [{"seq": 9, "kind": "event", "reason": "worker",
                                "event": {"seq": 9, "kind": "worker", "summary": "private"}}],
                   "after": None, "through": 9, "server_now": 1000,
                   "generation": "ffffffffffffffff", "omitted": 0}
        self.env.update(RESPONSE="", PENDING_RESPONSE=json.dumps({"api": 10,
                        "result": {"result": "pending", "data": pending}}))
        self.assertEqual(self.run_wrapper("search", "first").stdout, b"")
        self.await_poll(queued=True)
        result = self.run_wrapper("search", "quiet")
        self.assertEqual(result.stdout,
                         b"board: 1 pending notice; run trufflepig-agent board pending\n")

    def test_pending_failure_or_primary_help_preserves_output(self):
        self.join_board("thread-one")
        self.env.update(RESPONSE='{"status":"ok","hits":[]}\n', PENDING_EXIT="3",
                        PENDING_STDERR="private router failure\n")
        result = self.run_wrapper("--json", "search", "needle")
        self.assertEqual((result.returncode, result.stdout, result.stderr),
                         (0, b'{"status":"ok","hits":[]}\n', b""))
        self.await_poll(failed=True)
        self.assertEqual(len(self.pending_calls()), 1)

        self.env.pop("PENDING_EXIT")
        self.env.pop("PENDING_STDERR")
        (self.root / "capture.json.pending").unlink()
        help_result = self.run_wrapper("--help")
        self.assertEqual(help_result.stdout, b'{"status":"ok","hits":[]}\n')
        self.assertEqual(self.pending_calls(), [])

    def test_failed_primary_never_attempts_pending(self):
        self.join_board("thread-one")
        self.env.update(RESPONSE='{"error":"bad flag"}\n', STDERR="diagnostic\n", EXIT="2")
        result = self.run_wrapper("search", "x")
        self.assertEqual((result.returncode, result.stdout, result.stderr),
                         (2, b'{"error":"bad flag"}\n', b"diagnostic\n"))
        self.assertEqual(self.pending_calls(), [])

    def test_invalid_json_success_is_preserved_without_text_footer(self):
        self.join_board("thread-one")
        self.env["RESPONSE"] = '{"partial":\n'
        result = self.run_wrapper("--json", "search", "x")
        self.assertEqual((result.returncode, result.stdout, result.stderr),
                         (0, b'{"partial":\n', b""))
        self.assertEqual(self.pending_calls(), [])

    def test_existing_json_notice_metadata_is_preserved_without_repolling(self):
        self.join_board("thread-one")
        response = '{"status":"ok","board_pending":{"existing":true}}\n'
        self.env["RESPONSE"] = response
        result = self.run_wrapper("--json", "search", "x")
        self.assertEqual(result.stdout, response.encode())
        self.assertEqual(self.pending_calls(), [])

    def test_session_hook_markers_do_not_create_actor_identity(self):
        # The hook also starts the router through systemctl or the CLI; shims keep
        # both inert so the test never starts the real user service.
        shims = self.root / "shim"
        shims.mkdir()
        for name, status in (("systemctl", 1), ("trufflepig", 0)):
            (shims / name).write_text(f"#!/bin/sh\nexit {status}\n")
            (shims / name).chmod(0o755)
        hook_env = dict(self.env, PATH=f"{shims}:{self.env['PATH']}")
        payload = json.dumps({"session_id": "kimi-session", "cwd": str(self.root)})
        hook = subprocess.run(["sh", str(PLUGIN / "hooks/session-start.sh"), "kimi", "start"],
                              input=payload, env=hook_env, capture_output=True, text=True)
        self.assertEqual((hook.returncode, hook.stdout), (0, ""), hook.stderr)
        self.assertFalse((self.root / "state/trufflepig/agent-sessions").exists())
        del self.env["CODEX_THREAD_ID"]
        self.env["KIMI_CODE_HOME"] = str(self.root / "kimi")
        self.run_wrapper("search", "x")
        self.assertIsNone(self.last_record()["session"])
        other = self.root / "other directory"
        other.mkdir()
        self.run_wrapper("search", "x", cwd=other)
        self.assertIsNone(self.last_record()["session"])
        subprocess.run(["sh", str(PLUGIN / "hooks/session-start.sh"), "kimi", "end"],
                       input=payload, env=hook_env, capture_output=True, text=True)
        self.run_wrapper("search", "y")
        self.assertIsNone(self.last_record()["session"])
        self.env["KIMI_SESSION_ID"] = "native-kimi-session"
        self.run_wrapper("search", "z")
        self.assertEqual(self.last_record()["harness"], "kimi")
        self.assertEqual(self.last_record()["session"], "native-kimi-session")

    def test_codex_session_fallback_and_harness_isolation(self):
        del self.env["CODEX_THREAD_ID"]
        self.env.update(CODEX_SESSION_ID="codex-session", KIMI_SESSION_ID="unrelated")
        self.run_wrapper("search", "x")
        self.assertEqual(self.record()["session"], "codex-session")

    def test_preserves_cli_errors_and_output(self):
        self.env.update(RESPONSE='{"error":"bad flag"}\n', STDERR="diagnostic\n", EXIT="2")
        result = self.run_wrapper("search", "x")
        self.assertEqual((result.returncode, result.stdout, result.stderr),
                         (2, b'{"error":"bad flag"}\n', b'diagnostic\n'))
        self.assertIn("error", self.record()["signals"])

    def test_show_continuation_audit_does_not_count_source_rows_as_hits(self):
        self.env["RESPONSE"] = "a.rs revision 1-2\n1\tfn main() {}\nnext: read:cursor\ntruncated: true\nverified: true\n"
        self.run_wrapper("show", "handle")
        record = self.record()
        self.assertEqual(record["hits"], 0)
        self.assertTrue(record["has_next"])
        self.assertTrue(record["truncated"])

    def test_lines_page_snippets_and_scope_are_not_hits_or_members(self):
        handle = "0" * 12
        self.env["RESPONSE"] = (
            f"{handle}:1\tlunatic/src/a.rs:3-9\trun\n  4: fn run() {{\n"
            "coverage: lunatic partial (2 unsearched); semantic unavailable (cannot start ONNX Runtime, no such file); scope home (ws:all adds 2 members)\n"
        )
        self.run_wrapper("search", "run")
        record = self.record()
        self.assertEqual(record["hits"], 1)
        self.assertEqual(set(record["coverage"]), {"lunatic"}, record["coverage"])
        self.assertIn("semantic_degraded", record["signals"])

    def test_runtime_spool_and_disk_fallback(self):
        runtime = self.root / "disk runtime"
        config = self.root / "config/trufflepig/agent-runtime.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps({"runtime_dir": str(runtime), "spool_dir": str(runtime / "spool")}))
        blocked = self.root / "not-a-directory"
        blocked.write_text("block")
        self.env["XDG_STATE_HOME"] = str(blocked)
        result = self.run_wrapper("search", "x")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.capture()["spool"], str(runtime / "spool"))
        self.assertEqual(self.record(base=runtime / "agent-audit")["session"], "thread-one")
        self.env["TRUFFLEPIG_SPOOL_DIR"] = str(self.root / "override")
        self.run_wrapper("search", "y")
        self.assertEqual(self.capture()["spool"], self.env["TRUFFLEPIG_SPOOL_DIR"])

    def test_audit_orders_primary_and_fallback_by_time(self):
        self.run_wrapper("search", "x")
        primary = self.root / "state/trufflepig/agent-audit/codex.jsonl"
        record = self.record()
        record.update(ts="2026-09-16T10:00:00+0000", hits=1, signals=[])
        primary.write_text(json.dumps(record) + "\n")
        fallback = self.root / f"trufflepig-{os.getuid()}/agent-audit/codex.jsonl"
        fallback.parent.mkdir(parents=True)
        record.update(ts="2026-09-16T10:00:01+0000", verb="show", hits=0)
        fallback.write_text(json.dumps(record) + "\n")
        result = subprocess.run([str(PLUGIN / "bin/trufflepig-audit"), "--json"],
                                env=self.env, capture_output=True, text=True)
        row = json.loads(result.stdout)["sessions"][0]
        self.assertLess(row["first"], row["last"])
        self.assertEqual(row["follow_through"], "1/1")

    def test_audit_does_not_count_same_directory_twice(self):
        runtime = self.root / f"trufflepig-{os.getuid()}"
        self.env["TRUFFLEPIG_AGENT_LOG_DIR"] = str(runtime / "agent-audit")
        self.run_wrapper("search", "x")
        result = subprocess.run([str(PLUGIN / "bin/trufflepig-audit"), "--json"],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(json.loads(result.stdout)["records"], 1)


if __name__ == "__main__":
    unittest.main()
