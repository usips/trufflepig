"""Notice state is rewritten only when a poll or claim changes it."""
import sys
from pathlib import Path
import unittest
from unittest import mock

from scratch_dir import scratch_dir

PLUGIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(PLUGIN / "bin"))
import trufflepig_board_notices as notices  # noqa: E402


class NoticeStateWriteTests(unittest.TestCase):
    def setUp(self):
        scratch = scratch_dir("notice-state-")
        self.addCleanup(scratch.cleanup)
        self.state = Path(scratch.name) / "claude-notices"

    def test_rate_limited_poll_and_watermark_read_do_not_rewrite_state(self):
        notices.remember_board_session(actor="claude/s", state_dir=self.state, now=999.0)
        with mock.patch.object(notices, "_write_state", wraps=notices._write_state) as write:
            self.assertTrue(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1000.0))
            self.assertEqual(write.call_count, 1)
            self.assertFalse(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1010.0))
            self.assertIsNone(notices.pending_after("claude/s", self.state))
            self.assertEqual(write.call_count, 1)
            self.assertTrue(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1061.0))
            self.assertEqual(write.call_count, 2)

    def test_only_board_actors_poll(self):
        self.assertFalse(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1000.0))
        notices.remember_board_session(actor="claude/s", state_dir=self.state, now=1001.0)
        self.assertTrue(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1002.0))
        self.assertFalse(notices.should_poll_pending(actor="claude/other", state_dir=self.state, now=1002.0))
        notices.forget_board_session(actor="claude/s", state_dir=self.state)
        self.assertFalse(notices.should_poll_pending(actor="claude/s", state_dir=self.state, now=1100.0))

    def test_non_owner_bye_check_does_not_rewrite_state(self):
        notices.remember_board_session(
            actor="claude/s", state_dir=self.state, owner="111:1000", now=1000.0
        )
        with mock.patch.object(notices, "_write_state", wraps=notices._write_state) as write:
            self.assertFalse(
                notices.should_bye_board_session(
                    actor="claude/s",
                    state_dir=self.state,
                    owner="222:2000",
                    owner_alive=lambda owner: owner == "111:1000",
                )
            )
            self.assertEqual(write.call_count, 0)


if __name__ == "__main__":
    unittest.main()
