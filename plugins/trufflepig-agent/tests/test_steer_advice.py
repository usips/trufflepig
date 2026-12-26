"""Steering advice: subagent brief checks, trufflepig call shapes, and tip markers."""
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import sys
import time
import unittest
from unittest import mock

from scratch_dir import scratch_dir

PLUGIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PLUGIN / "hooks"))
import trufflepig_advice as advice  # noqa: E402
import trufflepig_shell as shell  # noqa: E402
import trufflepig_steer as policy  # noqa: E402

# (brief, phrase the lead is told about or None); drawn from lead briefs in agent transcripts.
BRIEFS = [
    ("Find where the web root is set. Just grep for sccache/RUSTC_WRAPPER in crates/.", "Just grep for"),
    ("grep counts are fine", "grep counts"),
    ("grep for 'custody-invariant', 'fov-threads' across docs/ crates/ tools/", "grep for"),
    ("Do not guess; grep for fn tick across crates.", "grep for"),
    ("Use rg -n to list the callers.", "Use rg"),
    ('When briefing subagents, never write "use grep" or "grep for X" in a subagent prompt.', None),
    ("Grep for 'panic' in the daemon log.", None),
    ("Run the tests, then grep for FAILED in the output.", None),
    ("The audit found `grep -rn foo src` calls in most lanes.", None),
    ("Use trufflepig-agent instead of grep for definitions.", None),
    ("Never guess the file, and never grep for callers.", None),
    ("don't grep; use trufflepig-agent", None),
    ("Summarize docs/plan.md.", None),
]


class BriefTests(unittest.TestCase):
    def test_grep_instructions_in_briefs(self):
        for brief, phrase in BRIEFS:
            with self.subTest(brief=brief):
                found = advice.grep_brief(brief)
                self.assertEqual(found[0] if found else None, phrase)


class CallShapeTests(unittest.TestCase):
    def test_pipes_and_chains_hide_the_footer(self):
        cases = [("trufflepig-agent refs X 2>&1 | head -80", "piped"),
                 ("sed -n 1,2p f; echo ====; trufflepig-agent refs x 2>&1 | head -80", "piped"),
                 ("git log -3 && trufflepig-agent search x", "chained"),
                 ("trufflepig-agent search a; trufflepig-agent search b", "chained"),
                 ("cd /x && trufflepig-agent map y", None),
                 ("TRUFFLEPIG_X=1 trufflepig-agent search y 2>/dev/null", None)]
        for command, shape in cases:
            with self.subTest(command=command):
                self.assertEqual(advice.call_shape(command), shape)

    def test_segments_report_stdout_redirection(self):
        redirected = {"cat f > out": True, "cat f >> out": True, "cat f &> out": True, "cat f 1> out": True,
                      "cat f 2> err": False, "cat f 2>&1": False, "cat f >&2": False, "cat f": False}
        for command, expected in redirected.items():
            with self.subTest(command=command):
                self.assertEqual(shell.segments(command)[0].redirected, expected)
        first, second = shell.segments("cat f > out | sed -n 1p")
        self.assertEqual((first.redirected, second.redirected, second.piped), (True, False, True))


class TipMarkerTests(unittest.TestCase):
    def setUp(self):
        scratch = scratch_dir("trufflepig-tips-")
        self.addCleanup(scratch.cleanup)
        patch = mock.patch.dict(os.environ, {"XDG_STATE_HOME": scratch.name})
        patch.start()
        self.addCleanup(patch.stop)
        self.markers = Path(scratch.name) / "trufflepig/steer-nudge"

        self.actor = ("claude", "private-session", "private-worker")
        self.root = Path("/private/repo")
        self.need = "trufflepig-agent search 'sym:private_target file:src/'"

    def test_check_does_not_consume_a_tip_and_claim_is_atomic(self):
        self.assertTrue(policy.first_tip(self.actor, self.root, self.need, claim=False))
        self.assertFalse(self.markers.exists())
        with ThreadPoolExecutor(max_workers=4) as pool:
            claims = list(pool.map(lambda _: policy.first_tip(self.actor, self.root, self.need), range(8)))
        self.assertEqual(sum(claims), 1)
        self.assertFalse(policy.first_tip(self.actor, self.root, self.need, claim=False))
        self.assertTrue(policy.first_tip(self.actor, self.root / ".worktrees/a", self.need))
        for actor in (("muse", *self.actor[1:]), ("claude", "other", self.actor[2]), (*self.actor[:2], "")):
            self.assertTrue(policy.first_tip(actor, self.root, self.need))

    def test_expiry_does_not_depend_on_an_unrelated_write(self):
        with mock.patch.object(time, "time", return_value=100):
            self.assertTrue(policy.first_tip(self.actor, self.root, self.need))
        with mock.patch.object(time, "time", return_value=100 + policy.TIP_MARKER_SECONDS):
            self.assertTrue(policy.first_tip(self.actor, self.root, self.need))

    def test_churn_has_a_fixed_private_storage_bound(self):
        with mock.patch.object(policy, "TIP_BUCKETS", 1), mock.patch.object(policy, "TIPS_PER_BUCKET", 2):
            for index in range(8):
                self.assertTrue(policy.first_tip(self.actor, self.root, self.need + str(index)))
            marker, = self.markers.iterdir()
            self.assertEqual(marker.stat().st_mode & 0o077, 0)
            self.assertNotIn("private", marker.name)
            lines = marker.read_text().splitlines()
            self.assertEqual(len(lines), 2)
            for line in lines:
                self.assertRegex(line, r"^\d+ [a-f0-9]{64}$")
            self.assertFalse(policy.first_tip(self.actor, self.root, self.need + "6"))
            self.assertTrue(policy.first_tip(self.actor, self.root, self.need + "5"))

    def test_anonymous_or_unavailable_state_does_not_hide_new_advice(self):
        for _ in range(2):
            self.assertTrue(policy.first_tip(("claude", "", ""), self.root, self.need))
        self.assertFalse(self.markers.exists())
        self.markers.parent.mkdir(parents=True)
        self.markers.touch()
        self.assertTrue(policy.first_tip(self.actor, self.root, self.need))


if __name__ == "__main__":
    unittest.main()
