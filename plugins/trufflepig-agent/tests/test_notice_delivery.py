"""Passive notices are delayed until an eligible response can deliver them safely."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from threading import Barrier, Event
import time
import unittest
from unittest.mock import patch

from scratch_dir import scratch_dir

BIN = Path(__file__).resolve().parents[1] / "bin"
sys.path.insert(0, str(BIN))
import trufflepig_board_notices as notices  # noqa: E402


PENDING = {
    "generation": "1111111111111111", "through": 18, "omitted": 0,
    "notices": [{"seq": 17, "kind": "event", "reason": "mention",
                 "event": {"seq": 17, "kind": "worker", "body": "private board text"}}],
}

CALLER = """
import os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import trufflepig_board_notices as notices
notices.deliver_pending(actor="codex/session", state_dir=Path("state"),
                        command=[sys.executable, "-c", sys.argv[2]],
                        env=dict(os.environ), timeout=8, emit=lambda *_: False)
print("primary answer")
"""

SLOW_BOARD = """
import os, sys, time
from pathlib import Path
Path("started").write_text(os.environ["TRUFFLEPIG_SESSION"])
assert sys.stdin.read() == ""
while not Path("release").exists():
    time.sleep(.01)
print("private diagnostic", file=sys.stderr)
print(os.environ["FAKE_REPLY"])
"""


class NoticeDeliveryTests(unittest.TestCase):
    def setUp(self):
        scratch = scratch_dir("notice-delivery-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.state = self.root / "state"
        self.actor = "codex/session"
        notices.remember_board_session(actor=self.actor, state_dir=self.state)

    def stored(self):
        return json.loads((self.state / "notices.json").read_text())

    def deliver(self, emit=None, actor=None):
        return notices.deliver_pending(
            actor=actor or self.actor, state_dir=self.state,
            command=["fake", "board", "pending"], env={}, timeout=2.5,
            emit=emit or (lambda *_: self.fail("unexpected notice")),
        )

    def reserve(self):
        with patch.object(notices, "_launch_poll") as launch:
            self.assertFalse(self.deliver())
            launch.assert_called_once()
        actor, state, reservation, command, _, timeout = launch.call_args.args
        return actor, state, reservation, command, timeout

    def queue(self):
        with patch.object(notices, "_read_pending", return_value=notices._project_page(PENDING)):
            notices._poll_worker(*self.reserve())

    def wait_until(self, condition):
        end = time.monotonic() + 3
        while time.monotonic() < end:
            if condition():
                return
            time.sleep(.01)
        self.fail("notice worker did not reach the expected state")

    def test_captured_answer_exits_before_board_is_released(self):
        env = dict(os.environ, TRUFFLEPIG_SESSION="unrelated", FAKE_REPLY=json.dumps(PENDING))
        try:
            result = subprocess.run([sys.executable, "-B", "-c", CALLER, str(BIN), SLOW_BOARD],
                                    cwd=self.root, env=env, capture_output=True, timeout=3, check=True)
            self.assertEqual((result.stdout, result.stderr), (b"primary answer\n", b""))
            started = self.root / "started"
            self.wait_until(lambda: started.exists() and started.read_text())
            self.assertEqual(started.read_text(), "session")
            self.assertNotIn(self.actor, self.stored()["ready"])
        finally:
            (self.root / "release").touch()
        self.wait_until(lambda: self.actor in self.stored()["ready"])
        # Observe publication through the same lock as other readers.
        self.assertIsNone(notices.pending_after(self.actor, self.state))
        self.assertNotIn("private", json.dumps(self.stored()))
        self.assertEqual((self.state / "notices.json").stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o700)
        self.assertTrue(self.deliver(lambda page, rows: rows[0]["seq"] == 17))

    def test_failed_output_is_retried_before_any_new_poll(self):
        def broken_output(*_):
            raise BrokenPipeError

        self.queue()
        with patch.object(notices, "_launch_poll") as launch:
            self.assertFalse(self.deliver(actor="codex/other"))
            self.assertFalse(self.deliver(lambda *_: False))
            self.assertFalse(self.deliver(broken_output))
            self.assertIsNone(notices.pending_after(self.actor, self.state))
            self.assertEqual(self.stored()["seen"], [])
            self.assertTrue(self.deliver(lambda *_: True))
            self.assertEqual(notices.pending_after(self.actor, self.state), 18)
            self.assertFalse(self.deliver())
            launch.assert_not_called()
        self.assertEqual(len(self.stored()["seen"]), 1)
        self.assertEqual(self.stored()["ready"], {})

    def test_queued_notice_is_readable_during_directory_sync(self):
        reservation = self.reserve()
        published, release = Event(), Event()
        sync = os.fsync

        def delay_publication_sync(fd):
            if stat.S_ISDIR(os.fstat(fd).st_mode) and not published.is_set():
                published.set()
                self.assertTrue(release.wait(5))
            sync(fd)

        page = notices._project_page(PENDING)
        with (ThreadPoolExecutor(max_workers=7) as pool,
              patch.object(notices, "_read_pending", return_value=page),
              patch.object(os, "fsync", side_effect=delay_publication_sync)):
            worker = pool.submit(notices._poll_worker, *reservation)
            try:
                self.assertTrue(published.wait(2))
                self.assertIn(self.actor, self.stored()["ready"])
                replies = list(pool.map(lambda _: self.deliver(lambda *_: True), range(6)))
                self.assertEqual(sum(replies), 1)
            finally:
                release.set()
            worker.result()
        self.assertFalse(self.deliver())
        self.assertEqual(notices.pending_after(self.actor, self.state), 18)

    def test_busy_state_does_not_acknowledge_a_waiting_notice(self):
        self.queue()
        with notices._locked_state(self.state) as state:
            self.assertFalse(self.deliver())
            self.assertIn(self.actor, state["ready"])
            self.assertNotIn(self.actor, state["watermarks"])
            self.assertEqual(state["seen"], [])
        self.assertTrue(self.deliver(lambda *_: True))
        self.assertFalse(self.deliver())
        self.assertEqual(notices.pending_after(self.actor, self.state), 18)

    def test_transient_ack_write_failure_retries_without_reemitting(self):
        self.queue()
        original = notices._write_state
        flushed = []

        def fail_once(*args):
            if write.call_count == 1:
                raise OSError
            original(*args)

        with patch.object(notices, "_write_state", side_effect=fail_once) as write:
            self.assertTrue(self.deliver(lambda page, rows: flushed.extend(rows) or True))
            self.assertFalse(self.deliver())
        self.assertEqual(len(flushed), 1)
        self.assertEqual(notices.pending_after(self.actor, self.state), 18)

    def test_concurrent_polls_only_launch_one_worker(self):
        barrier = Barrier(6)

        def respond(_):
            barrier.wait()
            return self.deliver()

        with patch.object(notices, "_launch_poll") as launch, ThreadPoolExecutor(max_workers=6) as pool:
            self.assertEqual(list(pool.map(respond, range(6))), [False] * 6)
            launch.assert_called_once()

    def test_slow_output_does_not_lock_shared_state_or_allow_double_emission(self):
        self.queue()
        started, release = Event(), Event()

        def slow_emit(*_):
            started.set()
            return release.wait(3)

        with ThreadPoolExecutor(max_workers=1) as pool:
            delivery = pool.submit(self.deliver, slow_emit)
            try:
                self.assertTrue(started.wait(2))
                self.assertFalse(self.deliver())
                self.assertIsNone(notices.pending_after(self.actor, self.state))
                notices.remember_board_session(actor="codex/other", state_dir=self.state)
                with patch.object(notices, "_launch_poll") as launch:
                    self.assertFalse(self.deliver(actor="codex/other"))
                    launch.assert_called_once()
            finally:
                release.set()
            self.assertTrue(delivery.result())
        self.assertEqual(notices.pending_after(self.actor, self.state), 18)

    def test_bye_invalidates_queued_and_in_flight_reads_even_after_reopen(self):
        self.queue()
        notices.forget_board_session(actor=self.actor, state_dir=self.state)
        self.assertEqual(self.stored()["ready"], {})
        self.assertIsNone(notices.pending_after(self.actor, self.state))
        notices.remember_board_session(actor=self.actor, state_dir=self.state)

        def reopen(*_):
            notices.forget_board_session(actor=self.actor, state_dir=self.state)
            notices.remember_board_session(actor=self.actor, state_dir=self.state)
            self.reserve()
            return notices._project_page(PENDING)

        with patch.object(notices, "_read_pending", side_effect=reopen):
            notices._poll_worker(*self.reserve())
        self.assertEqual(self.stored()["ready"], {})
        self.assertIsNone(notices.pending_after(self.actor, self.state))

    def test_another_live_owner_keeps_the_ready_page(self):
        for owner in ("111:1", "222:2"):
            notices.remember_board_session(actor=self.actor, state_dir=self.state, owner=owner)
        self.queue()
        notices.forget_board_session(actor=self.actor, state_dir=self.state, owner="111:1",
                                     owner_alive=lambda owner: owner == "222:2")
        self.assertTrue(self.deliver(lambda *_: True))

    def test_reopen_during_flush_deduplicates_already_queued_replay(self):
        self.queue()
        writing, release = Barrier(2), Event()

        def flush(*_):
            writing.wait(timeout=3)
            return release.wait(3)

        with ThreadPoolExecutor(max_workers=1) as pool:
            delivery = pool.submit(self.deliver, flush)
            try:
                writing.wait(timeout=3)
                notices.forget_board_session(actor=self.actor, state_dir=self.state)
                notices.remember_board_session(actor=self.actor, state_dir=self.state)
                self.queue()
                self.assertFalse(self.deliver())
            finally:
                release.set()
            self.assertTrue(delivery.result())
        self.assertIsNone(notices.pending_after(self.actor, self.state))
        self.assertFalse(self.deliver())
        self.assertEqual(notices.pending_after(self.actor, self.state), 18)
        self.assertEqual(len(self.stored()["seen"]), 1)

    def test_oversize_entry_does_not_hide_itself_or_a_following_notice(self):
        actor, state, reservation, _, timeout = self.reserve()
        board = """
import json, sys
budget = int(sys.argv[sys.argv.index("--budget") + 1])
rows = [{"seq": i, "kind": "entry", "entry": {"id": f"E{i}", "body": "x" * size}}
        for i, size in [(17, 16000), (18, 1)]]
visible = rows if budget >= 16000 else []
print(json.dumps(dict(generation="1" * 16, through=18, omitted=2 - len(visible), notices=visible)))
"""
        command = [sys.executable, "-c", board, "--budget", "1500", "board", "pending"]
        notices._poll_worker(actor, state, reservation, command, timeout)
        self.assertIsNone(notices.pending_after(actor, state))
        self.assertTrue(self.deliver(lambda _, rows: [r["entry_id"] for r in rows] == ["E17", "E18"]))
        self.assertEqual(notices.pending_after(actor, state), 18)

    def test_unrenderable_page_stops_after_one_retry_without_skipping(self):
        empty = notices._project_page(dict(PENDING, omitted=1, notices=[]))
        with patch.object(notices, "_read_pending", return_value=empty) as read:
            notices._poll_worker(*self.reserve())
            self.assertEqual(read.call_count, 2)
        self.assertIsNone(notices.pending_after(self.actor, self.state))
        self.assertEqual(self.stored()["ready"], {})

    def test_ambiguous_notice_data_cannot_skip_a_page(self):
        event = PENDING["notices"][0]
        for row in (dict(event, seq=16), dict(event, kind="entry"),
                    dict(event, entry={"id": "E17"}), dict(event, seq=19, event={"seq": 19})):
            with self.subTest(row=row):
                self.assertIsNone(notices._project_page(dict(PENDING, notices=[event, row])))

    def test_timeout_failure_and_malformed_page_never_advance_or_retry_early(self):
        commands = ("import time; time.sleep(10)", "raise SystemExit(2)", "print('broken')",
                    f"print({json.dumps(dict(PENDING, notices=[None]))!r})")
        start = time.time()
        for index, source in enumerate(commands):
            now = start + index * 60
            with self.subTest(source=source), patch.object(notices.time, "time", return_value=now):
                actor, state, reservation, _, _ = self.reserve()
                notices._poll_worker(actor, state, reservation, [sys.executable, "-c", source], .25)
                self.assertIsNone(notices.pending_after(self.actor, self.state))
                self.assertEqual(self.stored()["ready"], {})
                with patch.object(notices, "_launch_poll") as launch:
                    self.assertFalse(self.deliver())
                    launch.assert_not_called()
        with patch.object(notices.time, "time", return_value=start + len(commands) * 60):
            self.queue()
            self.assertTrue(self.deliver(lambda *_: True))

    def test_launch_failure_and_busy_cache_defer_delivery(self):
        with notices._locked_state(self.state), patch.object(notices, "_launch_poll") as launch:
            self.assertFalse(self.deliver())
            launch.assert_not_called()
        with patch.object(notices, "_launch_poll", side_effect=OSError) as launch:
            self.assertFalse(self.deliver())
            self.assertFalse(self.deliver())
            launch.assert_called_once()
        self.assertIsNone(notices.pending_after(self.actor, self.state))

    def test_replay_uses_acked_cursor_without_repeating_after_omissions(self):
        self.queue()
        self.assertTrue(self.deliver(lambda *_: True))
        with patch.object(notices.time, "time", return_value=time.time() + 61):
            actor, state, reservation, command, timeout = self.reserve()
            self.assertEqual(command[-1], "18")
            page = notices._project_page(dict(PENDING, omitted=1, through=23))
            with patch.object(notices, "_read_pending", return_value=page):
                notices._poll_worker(actor, state, reservation, command, timeout)
            self.assertFalse(self.deliver())
            self.assertEqual(notices.pending_after(self.actor, self.state), 18)


if __name__ == "__main__":
    unittest.main()
