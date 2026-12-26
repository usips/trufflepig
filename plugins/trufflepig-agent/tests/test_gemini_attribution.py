import json
import os
import subprocess
import unittest
from pathlib import Path

from scratch_dir import scratch_dir


PLUGIN = Path(__file__).resolve().parents[1]


class GeminiAttributionTests(unittest.TestCase):
    def setUp(self):
        self.scratch = scratch_dir("trufflepig-gemini-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        harness_prefixes = ("TRUFFLEPIG", "CODEX", "CLAUDE", "GROK", "KIMI", "MUSE", "OPENCODE", "GEMINI",
                            "ANTIGRAVITY", "AGENT_SESSION", "OMP", "PI_")
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(harness_prefixes)}
        self.env.update(HOME=str(self.root), XDG_CONFIG_HOME=str(self.root / "config"),
                        XDG_STATE_HOME=str(self.root / "state"), TMPDIR=str(self.root))
        self.fake = self.root / "fake-cli"
        self.fake.write_text('''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
argv = sys.argv[1:]
pending = any(argv[index:index + 2] == ["board", "pending"] for index in range(len(argv) - 1))
capture = os.environ["CAPTURE"] + ".pending" if pending else os.environ["CAPTURE"]
Path(capture).write_text(json.dumps(argv))
Path(capture + ".native").write_text(json.dumps(os.environ.get("ANTIGRAVITY_CONVERSATION_ID")))
sys.stdout.write('{"hits":[],"truncated":false}\\n')
''')
        self.fake.chmod(0o755)
        self.env.update(TRUFFLEPIG_BINARY=str(self.fake), CAPTURE=str(self.root / "capture.json"))

    def run_wrapper(self, *args):
        return subprocess.run([str(PLUGIN / "bin/trufflepig-agent"), *args], env=self.env,
                              cwd=self.root, capture_output=True)

    def record(self, client="gemini"):
        audit = self.root / "state/trufflepig/agent-audit" / f"{client}.jsonl"
        return json.loads(audit.read_text().splitlines()[-1])

    def test_harness_marker_without_session_remains_unattributed(self):
        self.env["GEMINI_CLI"] = "1"

        self.assertEqual(self.run_wrapper("search", "first").returncode, 0)
        first = self.record()
        self.assertEqual(first["harness"], "gemini")
        self.assertIsNone(first["session"])

        self.assertEqual(self.run_wrapper("search", "second").returncode, 0)
        self.assertIsNone(self.record()["session"])

    def test_native_session_is_used_if_available(self):
        self.env.update(GEMINI_CLI="1", GEMINI_SESSION_ID="gemini-session")

        self.assertEqual(self.run_wrapper("search", "query").returncode, 0)

        self.assertEqual(self.record()["session"], "gemini-session")
        argv = json.loads((self.root / "capture.json").read_text())
        self.assertNotIn("--session", argv)

    def test_native_marker_precedes_wrapper_hint_and_claim(self):
        self.env.update(GEMINI_CLI="1", GEMINI_SESSION_ID="gemini-session",
                        TRUFFLEPIG_AGENT_HARNESS="manual", TRUFFLEPIG_SESSION="configured-session")
        self.assertEqual(self.run_wrapper("search", "env").returncode, 0)
        self.assertEqual(self.record("gemini")["session"], "configured-session")
        self.assertEqual(self.record("gemini")["identity_source"], "observed")

        self.assertEqual(self.run_wrapper("--client", "cli", "--session", "cli-session",
                                          "search", "explicit").returncode, 0)
        record = self.record("gemini")
        self.assertEqual(record["session"], "cli-session")
        self.assertEqual(record["claimed_client"], "cli")
        self.assertEqual(self.record("gemini")["identity_source"], "observed")
        argv = json.loads((self.root / "capture.json").read_text())
        self.assertIn("--client", argv)
        self.assertEqual(argv[argv.index("--client") + 1], "cli")

    def test_antigravity_subprocesses_use_their_own_conversation(self):
        first = "e8ab233d-c77b-4c8d-a9b3-12bfa44ebe02"
        child = "380a851c-65f2-4631-816d-f2df8d68780d"
        self.env.update(GEMINI_CLI="1", GEMINI_SESSION_ID="other-session",
                        TRUFFLEPIG_AGENT_HARNESS="gemini", AGENT_SESSION_ID="fallback")
        for conversation, repeats in ((first, 0), (child, 0), (first, 1)):
            self.env["ANTIGRAVITY_CONVERSATION_ID"] = conversation
            result = self.run_wrapper("search", "query")
            self.assertEqual(result.returncode, 0, result.stderr)
            record = self.record("antigravity")
            self.assertEqual(record["identity_source"], "observed")
            self.assertEqual(record["session"], conversation)
            self.assertEqual(record["repeat_count"], repeats)
            argv = json.loads((self.root / "capture.json").read_text())
            self.assertEqual(argv[argv.index("--client") + 1], "antigravity")
            self.assertNotIn("--session", argv)
            native = json.loads((self.root / "capture.json.native").read_text())
            self.assertEqual(native, conversation)

    def test_antigravity_explicit_session_and_claim_do_not_replace_native_marker(self):
        conversation = "7de62275-345e-4547-baa7-6ad190ad16f6"
        self.env.update(ANTIGRAVITY_AGENT="1", ANTIGRAVITY_CONVERSATION_ID=conversation,
                        TRUFFLEPIG_SESSION="configured")
        self.assertEqual(self.run_wrapper("search", "query").returncode, 0)
        self.assertEqual(self.record("antigravity")["session"], "configured")
        result = self.run_wrapper("--client", "gemini", "--session", "explicit", "search", "query")
        self.assertEqual(result.returncode, 0, result.stderr)
        record = self.record("antigravity")
        self.assertEqual(record["identity_source"], "observed")
        self.assertEqual(record["claimed_client"], "gemini")
        self.assertEqual(record["session"], "explicit")
        self.assertEqual(json.loads((self.root / "capture.json.native").read_text()), conversation)

    def test_antigravity_marker_alone_never_borrows_a_gemini_session_or_secret(self):
        self.env.update(ANTIGRAVITY_AGENT="1", GEMINI_CLI="1", GEMINI_SESSION_ID="other-session",
                        ANTIGRAVITY_CSRF_TOKEN="sensitive-value")
        for invalid in ("", "sensitive-value", "00000000-0000-0000-0000-000000000000"):
            self.env["ANTIGRAVITY_CONVERSATION_ID"] = invalid
            self.assertEqual(self.run_wrapper("search", "query").returncode, 0)
            record = self.record("antigravity")
            self.assertIsNone(record["session"])
            self.assertNotIn("sensitive-value", json.dumps(record))
        self.env["AGENT_SESSION_ID"] = "fallback"
        self.assertEqual(self.run_wrapper("search", "query").returncode, 0)
        self.assertEqual(self.record("antigravity")["session"], "fallback")


if __name__ == "__main__":
    unittest.main()
