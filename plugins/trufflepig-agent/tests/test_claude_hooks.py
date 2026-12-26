"""Focused contracts for Claude identity and lifecycle hooks."""
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import types
import unittest
from unittest import mock

from scratch_dir import scratch_dir

PLUGIN = Path(__file__).resolve().parents[1]
HOOK = PLUGIN / "hooks/claude-hooks.py"
SESSION_HOOK = PLUGIN / "hooks/claude-session.py"


def isolated_environment(test):
    """The process environment without harness markers, with HOME and XDG pointed at a
    scratch directory so hooks never read or write the real user state."""
    scratch = scratch_dir("trufflepig-claude-hooks-")
    test.addCleanup(scratch.cleanup)
    base = Path(scratch.name)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("TRUFFLEPIG", "ANTIGRAVITY", "GEMINI", "CLAUDE", "CODEX", "KIMI", "MUSE", "OPENCODE", "XDG_"))}
    env.update(HOME=str(base), XDG_CONFIG_HOME=str(base / "config"), XDG_STATE_HOME=str(base / "state"),
               XDG_CACHE_HOME=str(base / "cache"), TMPDIR=str(base))
    return env


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ClaudeHookIdentityTests(unittest.TestCase):
    def setUp(self):
        self.env = isolated_environment(self)

    def run_hook(self, payload, env=None):
        return subprocess.run([str(HOOK)], input=json.dumps(payload), env=self.env if env is None else env,
                              text=True, capture_output=True, check=False)

    def test_rewrite_preserves_tool_input_and_leaves_permission_evaluation_open(self):
        payload = {
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "session_id": "session-1",
            "agent_id": "agent-a",
            "tool_input": {
                "command": "cd 'repo with spaces' && trufflepig-agent board show --json",
                "timeout": 12,
                "description": "Show the board",
            },
        }
        result = self.run_hook(payload)
        self.assertEqual(result.returncode, 0, result.stderr)
        output = json.loads(result.stdout)["hookSpecificOutput"]
        self.assertEqual(output["hookEventName"], "PreToolUse")
        self.assertNotIn("permissionDecision", output)
        self.assertNotIn("permissionDecisionReason", output)
        token = load_module("trufflepig_identity_test", PLUGIN / "hooks/trufflepig_identity.py").subagent_session(
            "session-1", "agent-a")
        self.assertEqual(output["updatedInput"], {
            **payload["tool_input"],
            "command": f"cd 'repo with spaces' && trufflepig-agent --session {token} board show --json",
        })

    def test_rewrite_keeps_the_permission_prefix_after_qualified_executables(self):
        token = load_module("trufflepig_identity_prefix", PLUGIN / "hooks/trufflepig_identity.py").subagent_session(
            "session-5", "agent-e")
        for command, expected in (
            ("trufflepig-agent search 'sym:step'", f"trufflepig-agent --session {token} search 'sym:step'"),
            ("  'trufflepig-agent' board show", f"  'trufflepig-agent' --session {token} board show"),
            ("A=1 ~/.local/bin/trufflepig-agent refs x; trufflepig status",
             f"A=1 ~/.local/bin/trufflepig-agent --session {token} refs x; trufflepig --session {token} status"),
        ):
            with self.subTest(command=command):
                result = self.run_hook({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                                        "session_id": "session-5", "agent_id": "agent-e",
                                        "tool_input": {"command": command}})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)["hookSpecificOutput"]["updatedInput"]["command"],
                                 expected)

    def test_rewrite_and_session_guidance_share_the_same_hash(self):
        payload = {"hook_event_name": "SubagentStart", "session_id": "session-2",
                   "agent_id": "agent-b", "agent_type": "Explore", "cwd": "/unindexed"}
        result = subprocess.run([str(SESSION_HOOK)], input=json.dumps(payload), env=self.env,
                                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        context = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]
        identity = load_module("trufflepig_identity_parity", PLUGIN / "hooks/trufflepig_identity.py")
        token = identity.subagent_session("session-2", "agent-b")
        self.assertIn(f"`trufflepig-agent --session {token} board hello MODEL`", context)
        self.assertIn("direct calls also receive it automatically", context)
        self.assertIn("Searches need no prefix", context)
        self.assertNotIn("TRUFFLEPIG_SESSION=", context)
        self.assertIn("Claude's agent_type is not a Board role", context)
        self.assertIn("worker recipe in the lead's brief", context)
        self.assertIn("`--worker TASK/HANDLE` (e.g. P7.3/parser)", context)

        result = self.run_hook({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                                "session_id": "session-2", "agent_id": "agent-b",
                                "tool_input": {"command": "trufflepig board show"}})
        self.assertEqual(result.returncode, 0, result.stderr)
        rewritten = json.loads(result.stdout)["hookSpecificOutput"]["updatedInput"]["command"]
        self.assertEqual(rewritten, f"trufflepig --session {token} board show")

    def test_explicit_session_forms_and_unrecognized_strings_are_unchanged(self):
        commands = [
            "TRUFFLEPIG_SESSION='caller value' trufflepig-agent board show",
            "export TRUFFLEPIG_SESSION='caller value'; trufflepig-agent board show",
            "trufflepig-agent board show --session caller",
            "trufflepig-agent board show --session=caller",
            "echo 'trufflepig-agent board show'",
            "python3 -c 'print(\"trufflepig-agent board show\")'",
            "cat <<'END'\ntrufflepig-agent board show\nEND",
            "cat notes.txt",
        ]
        for command in commands:
            with self.subTest(command=command):
                result = self.run_hook({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                                        "session_id": "session-3", "agent_id": "agent-c",
                                        "tool_input": {"command": command}})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, "")

    def test_top_level_and_missing_identity_never_impersonate_a_subagent(self):
        for payload in (
            {"hook_event_name": "PreToolUse", "tool_name": "Bash", "session_id": "top",
             "tool_input": {"command": "trufflepig-agent board show"}},
            {"hook_event_name": "PreToolUse", "tool_name": "Bash", "session_id": "child",
             "tool_input": {"command": "trufflepig-agent board show"}},
        ):
            result = self.run_hook(payload)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, "")

    def test_rewrite_opt_out_keeps_manual_session_guidance(self):
        env = dict(self.env, TRUFFLEPIG_CLAUDE_IDENTITY_REWRITE="0")
        payload = {"hook_event_name": "PreToolUse", "tool_name": "Bash", "session_id": "s",
                   "agent_id": "a", "tool_input": {"command": "trufflepig-agent board show"}}
        result = self.run_hook(payload, env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")
        guidance = subprocess.run([str(SESSION_HOOK)], input=json.dumps({
            "hook_event_name": "SubagentStart", "session_id": "s", "agent_id": "a",
            "cwd": "/unindexed",
        }), env=env, text=True, capture_output=True, check=False)
        context = json.loads(guidance.stdout)["hookSpecificOutput"]["additionalContext"]
        token = load_module("trufflepig_identity_opt_out", PLUGIN / "hooks/trufflepig_identity.py").subagent_session(
            "s", "a")
        self.assertIn(f"trufflepig-agent --session {token} board hello", context)
        self.assertNotIn("automatically", context)

    def test_explicit_process_override_disables_automatic_rewrite(self):
        env = dict(self.env, TRUFFLEPIG_SESSION="caller-session")
        result = self.run_hook({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                                "session_id": "session-4", "agent_id": "agent-d",
                                "tool_input": {"command": "trufflepig-agent board show"}}, env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")


class ClaudeHookLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.hooks = load_module("claude_hooks_lifecycle", HOOK)
        self.env = isolated_environment(self)

    def test_post_tool_poll_uses_derived_actor_and_only_emits_helper_context(self):
        payload = {"hook_event_name": "PostToolUse", "session_id": "parent-session",
                   "agent_id": "agent-7", "tool_name": "Read"}
        output = io.StringIO()
        actor = "claude/" + self.hooks.identity.payload_subagent_session(payload)
        notices, state = self.notice_state()
        view = [{"entry_id": "E7", "kind": "question", "task": "P4.1"}]

        def ready(**request):
            self.assertEqual(request["actor"], actor)
            self.assertEqual(request["state_dir"], state)
            self.assertEqual(request["command"][1:],
                             ["--client", "claude", "--json", "--limit", "8",
                              "--budget", "100000", "board", "pending"])
            self.assertEqual(request["env"]["TRUFFLEPIG_SESSION"], actor.split("/")[1])
            self.assertEqual(request["env"]["TRUFFLEPIG_AGENT_HOOK"], "1")
            self.assertTrue(request["emit"]({"ignored": "private body"}, view))
            self.assertTrue(output.getvalue())
            return True

        with (mock.patch.object(notices, "deliver_pending", side_effect=ready) as poll,
              mock.patch.object(self.hooks.sys, "stdout", output),
              mock.patch.dict(os.environ, self.env, clear=True)):
            self.hooks.pending_notification(payload, "PostToolUse")
        poll.assert_called_once()
        hook = json.loads(output.getvalue())["hookSpecificOutput"]
        self.assertEqual(hook["hookEventName"], "PostToolUse")
        self.assertEqual(hook["additionalContext"], notices.render_notice_context(view))
        self.assertNotIn("private body", output.getvalue())

    def test_rate_limit_skip_and_unavailable_board_fail_open(self):
        payload = {"hook_event_name": "PostToolUseFailure", "session_id": "s", "agent_id": "a"}
        notices, _ = self.notice_state()
        with (mock.patch.object(notices, "deliver_pending", return_value=False) as poll,
              mock.patch.object(self.hooks.sys, "stdout", io.StringIO()) as output,
              mock.patch.dict(os.environ, self.env, clear=True)):
            self.hooks.pending_notification(payload, "PostToolUseFailure")
        poll.assert_called_once()
        self.assertEqual(output.getvalue(), "")

    def test_missing_subagent_id_does_not_poll_as_the_parent(self):
        payload = {"hook_event_name": "PostToolUse", "session_id": "parent",
                   "agent_type": "Explore", "tool_name": "Read"}
        fake_stdout = types.SimpleNamespace(value="", write=lambda value: setattr(fake_stdout, "value", fake_stdout.value + value))
        env = dict(self.env, TRUFFLEPIG_CLAUDE_SESSION="parent")
        with mock.patch.object(self.hooks.subprocess, "run") as run, \
                mock.patch.object(self.hooks.sys, "stdin", mock.mock_open(read_data=json.dumps(payload))()), \
                mock.patch.object(self.hooks.sys, "stdout", fake_stdout), \
                mock.patch.dict(os.environ, env, clear=True):
            self.hooks.main()
        run.assert_not_called()
        self.assertEqual(fake_stdout.value, "")

    def notice_state(self):
        import trufflepig_board_notices as notices
        return notices, Path(self.env["XDG_STATE_HOME"]) / "trufflepig/claude-notices"

    def run_lifecycle(self, payload, env=None):
        proc = subprocess.CompletedProcess([], 0, "", "")
        with mock.patch.object(self.hooks.subprocess, "run", return_value=proc) as run, \
                mock.patch.object(self.hooks.sys, "stdin", mock.mock_open(read_data=json.dumps(payload))()), \
                mock.patch.dict(os.environ, self.env if env is None else dict(self.env, **env), clear=True):
            self.hooks.main()
        return run

    def test_failed_or_timed_out_bye_retains_delivery_state(self):
        notices, state = self.notice_state()
        actor = "claude/active"
        notices.remember_board_session(actor=actor, state_dir=state)
        for failure in (subprocess.TimeoutExpired("board", 0.65), OSError("spawn"),
                        subprocess.CompletedProcess([], 2)):
            with (self.subTest(failure=failure),
                  mock.patch.object(self.hooks.subprocess, "run", side_effect=[failure]),
                  mock.patch.dict(os.environ, self.env, clear=True)):
                self.hooks.board_bye({"session_id": "active"}, "SessionEnd")
                self.assertTrue(notices.board_session_known(actor=actor, state_dir=state))

    def test_unavailable_ownership_check_skips_automatic_bye(self):
        notices, state = self.notice_state()
        actor = "claude/lead"
        notices.remember_board_session(actor=actor, state_dir=state, owner="111:1000")
        payload = {"hook_event_name": "SessionEnd", "session_id": "lead"}
        with mock.patch.object(notices, "_locked_state", side_effect=PermissionError):
            self.run_lifecycle(payload).assert_not_called()
        with mock.patch.dict(sys.modules, {"trufflepig_board_notices": None}):
            self.run_lifecycle(payload).assert_not_called()
        self.assertTrue(notices.board_session_known(actor=actor, state_dir=state))

    def test_unreadable_other_owner_is_not_assumed_dead(self):
        notices, state = self.notice_state()
        for owner in ("111:1000", "222:2000"):
            notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner)
        with (mock.patch.object(notices, "claude_process_owner", return_value="111:1000"),
              mock.patch.object(Path, "read_text", side_effect=PermissionError)):
            self.run_lifecycle({"hook_event_name": "SessionEnd", "session_id": "lead"}).assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_session_end_and_subagent_stop_bye_only_their_own_identity(self):
        notices, state = self.notice_state()
        for event, payload, expected in (
            ("SessionEnd", {"session_id": "parent"}, "parent"),
            ("SessionEnd", {"session_id": "parent", "agent_id": "child",
                             "agent_type": "Explore"},
             self.hooks.identity.subagent_session("parent", "child")),
            ("SubagentStop", {"session_id": "parent", "agent_id": "child"},
             self.hooks.identity.subagent_session("parent", "child")),
        ):
            with self.subTest(event=event):
                notices.remember_board_session(actor=f"claude/{expected}", state_dir=state)
                run = self.run_lifecycle(dict(payload, hook_event_name=event))
                self.assertEqual(run.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
                self.assertEqual(run.call_args.kwargs["env"]["TRUFFLEPIG_SESSION"], expected)
                self.assertEqual(run.call_args.kwargs["env"]["TRUFFLEPIG_AGENT_HOOK"], "1")
                self.assertFalse(notices.board_session_known(actor=f"claude/{expected}", state_dir=state))

    def test_nested_session_end_prefers_child_over_inherited_parent_session(self):
        notices, state = self.notice_state()
        child = self.hooks.identity.subagent_session("parent", "coder")
        self.assertIsNotNone(child)
        notices.remember_board_session(actor="claude/lead", state_dir=state)
        notices.remember_board_session(actor=f"claude/{child}", state_dir=state)

        run = self.run_lifecycle(
            {"hook_event_name": "SessionEnd", "session_id": "parent",
             "agent_id": "coder", "agent_type": "Explore"},
            {"TRUFFLEPIG_SESSION": "lead"},
        )

        self.assertEqual(run.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertEqual(run.call_args.kwargs["env"]["TRUFFLEPIG_SESSION"], child)
        self.assertFalse(notices.board_session_known(actor=f"claude/{child}", state_dir=state))
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_ambiguous_subagent_session_end_skips_parent_override(self):
        notices, state = self.notice_state()
        notices.remember_board_session(actor="claude/lead", state_dir=state)

        for payload in (
            {"hook_event_name": "SessionEnd", "session_id": "parent",
             "agent_type": "Explore"},
            {"hook_event_name": "SessionEnd", "agent_id": "coder"},
        ):
            with self.subTest(payload=payload):
                run = self.run_lifecycle(payload, {"TRUFFLEPIG_SESSION": "lead"})
                run.assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_top_level_session_end_keeps_explicit_session_override(self):
        notices, state = self.notice_state()
        notices.remember_board_session(actor="claude/explicit", state_dir=state)
        notices.remember_board_session(actor="claude/parent", state_dir=state)

        run = self.run_lifecycle(
            {"hook_event_name": "SessionEnd", "session_id": "parent"},
            {"TRUFFLEPIG_SESSION": "explicit"},
        )

        self.assertEqual(run.call_args.kwargs["env"]["TRUFFLEPIG_SESSION"], "explicit")
        self.assertFalse(notices.board_session_known(actor="claude/explicit", state_dir=state))
        self.assertTrue(notices.board_session_known(actor="claude/parent", state_dir=state))

    def test_bye_is_skipped_for_sessions_that_never_said_hello(self):
        notices, state = self.notice_state()
        notices.remember_board_session(actor="claude/other-session", state_dir=state)
        for payload in ({"hook_event_name": "SessionEnd", "session_id": "quiet"},
                        {"hook_event_name": "SubagentStop", "session_id": "quiet", "agent_id": "reader"}):
            with self.subTest(event=payload["hook_event_name"]):
                self.run_lifecycle(payload).assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/other-session", state_dir=state))

        payload = {"hook_event_name": "SubagentStop", "session_id": "parent"}
        with mock.patch.object(self.hooks.subprocess, "run") as run, \
                mock.patch.object(self.hooks.sys, "stdin", mock.mock_open(read_data=json.dumps(payload))()), \
                mock.patch.dict(os.environ, self.env, clear=True):
            self.hooks.main()
        run.assert_not_called()

    def run_lifecycle_as_owner(self, payload, owner, alive_owners, env=None):
        notices, _state = self.notice_state()
        proc = subprocess.CompletedProcess([], 0, "", "")
        with mock.patch.object(notices, "claude_process_owner", return_value=owner), \
                mock.patch.object(notices, "process_owner_alive", side_effect=lambda candidate: candidate in alive_owners), \
                mock.patch.object(self.hooks.subprocess, "run", return_value=proc) as run, \
                mock.patch.object(self.hooks.sys, "stdin", mock.mock_open(read_data=json.dumps(payload))()), \
                mock.patch.dict(os.environ, self.env if env is None else dict(self.env, **env), clear=True):
            self.hooks.main()
        return run

    def test_non_owner_session_end_does_not_end_live_owner_claims(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        owner_b = "222:2000"
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)

        run_b = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_b, {owner_a}
        )
        run_b.assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

        run_a = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_a, {owner_a}
        )
        self.assertEqual(run_a.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertEqual(run_a.call_args.kwargs["env"]["TRUFFLEPIG_SESSION"], "lead")
        self.assertFalse(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_multi_owner_session_end_waits_for_last_live_owner(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        owner_b = "222:2000"
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_b)

        run_b = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_b, {owner_a, owner_b}
        )
        run_b.assert_not_called()
        stored = json.loads((state / "notices.json").read_text(encoding="utf-8"))
        self.assertEqual(list(stored["sessions"]["claude/lead"]["owners"]), [owner_a])

        run_a = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_a, {owner_a}
        )
        self.assertEqual(run_a.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertFalse(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_non_owner_skips_bye_even_when_recorded_owner_is_dead(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        owner_b = "222:2000"
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)

        run = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_b, set()
        )
        run.assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_exiting_owner_sends_bye_when_other_owner_is_dead(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        owner_b = "222:2000"
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_b)

        run = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, owner_b, {owner_b}
        )
        self.assertEqual(run.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertFalse(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_unowned_session_end_respects_liveness_of_recorded_owner(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)

        run_live = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, None, {owner_a}
        )
        run_live.assert_not_called()
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))

        run_dead = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, None, set()
        )
        self.assertEqual(run_dead.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertFalse(notices.board_session_known(actor="claude/lead", state_dir=state))

    def test_legacy_float_session_marker_still_sends_bye(self):
        _notices, state = self.notice_state()
        state.mkdir(parents=True, exist_ok=True)
        (state / "notices.json").write_text(
            json.dumps({"polls": {}, "watermarks": {}, "sessions": {"claude/lead": 1000.0}, "seen": []}),
            encoding="utf-8",
        )
        run = self.run_lifecycle_as_owner(
            {"hook_event_name": "SessionEnd", "session_id": "lead"}, "222:2000", set()
        )
        self.assertEqual(run.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        stored = json.loads((state / "notices.json").read_text(encoding="utf-8"))
        self.assertNotIn("claude/lead", stored["sessions"])

    def test_subagent_stop_only_byes_derived_subagent_and_keeps_lead_owner(self):
        notices, state = self.notice_state()
        owner_a = "111:1000"
        child = self.hooks.identity.subagent_session("lead", "reviewer")
        notices.remember_board_session(actor="claude/lead", state_dir=state, owner=owner_a)
        notices.remember_board_session(actor=f"claude/{child}", state_dir=state, owner=owner_a)

        run = self.run_lifecycle_as_owner(
            {"hook_event_name": "SubagentStop", "session_id": "lead", "agent_id": "reviewer"},
            owner_a, {owner_a},
        )
        self.assertEqual(run.call_args.args[0][1:], ["--client", "claude", "board", "bye"])
        self.assertEqual(run.call_args.kwargs["env"]["TRUFFLEPIG_SESSION"], child)
        self.assertFalse(notices.board_session_known(actor=f"claude/{child}", state_dir=state))
        self.assertTrue(notices.board_session_known(actor="claude/lead", state_dir=state))


if __name__ == "__main__":
    unittest.main()
