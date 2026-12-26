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

    def poll_attempt(self, *, actor, now):
        with (mock.patch.object(notices.time, "time", return_value=now),
              mock.patch.object(notices, "_launch_poll") as launch):
            self.assertFalse(notices.deliver_pending(
                actor=actor, state_dir=self.state, command=["board", "pending"],
                env={}, timeout=2.5, emit=lambda *_: self.fail("nothing queued"),
            ))
            return launch.called

    def test_rate_limited_poll_and_watermark_read_do_not_rewrite_state(self):
        notices.remember_board_session(actor="claude/s", state_dir=self.state, now=999.0)
        with mock.patch.object(notices, "_write_state", wraps=notices._write_state) as write:
            self.assertTrue(self.poll_attempt(actor="claude/s", now=1000.0))
            self.assertEqual(write.call_count, 1)
            self.assertFalse(self.poll_attempt(actor="claude/s", now=1010.0))
            self.assertIsNone(notices.pending_after("claude/s", self.state))
            self.assertEqual(write.call_count, 1)
            self.assertTrue(self.poll_attempt(actor="claude/s", now=1061.0))
            self.assertEqual(write.call_count, 2)

    def test_only_board_actors_poll(self):
        self.assertFalse(self.poll_attempt(actor="claude/s", now=1000.0))
        notices.remember_board_session(actor="claude/s", state_dir=self.state, now=1001.0)
        self.assertTrue(self.poll_attempt(actor="claude/s", now=1002.0))
        self.assertFalse(self.poll_attempt(actor="claude/other", now=1002.0))
        notices.forget_board_session(actor="claude/s", state_dir=self.state)
        self.assertFalse(self.poll_attempt(actor="claude/s", now=1100.0))

    def test_expired_actor_does_not_poll(self):
        notices.remember_board_session(actor="claude/s", state_dir=self.state, now=1)
        self.assertFalse(self.poll_attempt(actor="claude/s", now=2 + notices.NOTICE_TTL_SECONDS))

    def test_invalid_actor_components_cannot_mark_a_session(self):
        for actor in ("", "missing", "/s", "x/", "UPPER/s", "x/bad/session", "x/a@b",
                      "x/a b", "x/a\x00b", "x/\x81", "x/\ud800", "x" * 257 + "/s",
                      "x/" + "é" * 128 + "a"):
            with self.subTest(actor=actor):
                notices.remember_board_session(actor=actor, state_dir=self.state)
                self.assertFalse(notices.board_session_known(actor=actor, state_dir=self.state))
        self.assertFalse((self.state / "notices.json").exists())

    def test_maximum_actor_preserves_identity_through_delivery_and_replay(self):
        prefix = "2" + "a" * 255 + "/" + "é" * 127
        first, second = prefix + "ab", prefix + "ac"
        page = {"generation": "1" * 16, "through": 10, "omitted": 0,
                "notices": [{"kind": "entry", "seq": 9, "entry": {"id": "E9"}}]}
        received = []
        for actor, now in ((first, 100), (second, 100), (first, 160)):
            notices.remember_board_session(actor=actor, state_dir=self.state, now=now)
            with (mock.patch.object(notices.time, "time", return_value=now),
                  mock.patch.object(notices, "_launch_poll") as launch,
                  mock.patch.object(notices, "_read_pending", return_value=notices._project_page(page))):
                request = dict(actor=actor, state_dir=self.state, command=["board", "pending"],
                               env={}, timeout=1, emit=lambda *_: received.append(actor) or True)
                self.assertFalse(notices.deliver_pending(**request))
                identity, directory, reservation, command, _, timeout = launch.call_args.args
                self.assertEqual(identity, actor)
                if now == 160:
                    self.assertEqual(command[-1], "10")
                notices._poll_worker(identity, directory, reservation, command, timeout)
                self.assertEqual(notices.deliver_pending(**request), now == 100)
                self.assertEqual(notices.pending_after(actor, self.state), 10)
        self.assertEqual(received, [first, second])
        notices.forget_board_session(actor=first, state_dir=self.state)
        self.assertFalse(notices.board_session_known(actor=first, state_dir=self.state))
        self.assertTrue(notices.board_session_known(actor=second, state_dir=self.state))

    def test_invalid_queue_is_refetched_without_acknowledgement(self):
        actor = "claude/s"
        notices.remember_board_session(actor=actor, state_dir=self.state, now=100)
        for index, page in enumerate(({}, "untrusted", {"notices": [None]})):
            with self.subTest(page=page):
                with notices._locked_state(self.state) as state:
                    state["ready"][actor] = page
                self.assertTrue(self.poll_attempt(actor=actor, now=100 + 60 * index))
                self.assertIsNone(notices.pending_after(actor, self.state))

    def test_persisted_notice_fields_are_sanitized_before_display(self):
        actor = "claude/s"
        notices.remember_board_session(actor=actor, state_dir=self.state)
        row = {"seq": 8, "entry_id": "E8", "_dedupe_id": "E8",
               "task": "P8.1", "kind": "question\nprivate", "age": "private instructions",
               "model": "private instructions", "body": "private"}
        with notices._locked_state(self.state) as state:
            state["ready"][actor] = {"generation": "a" * 16, "notices": [row],
                                     "through": 9, "omitted": 0, "cursor": 9}

        def emit(page, rows):
            context = notices.render_notice_context(rows)
            self.assertIn("E8", context)
            self.assertIn("P8.1", context)
            self.assertNotIn("private", context)
            self.assertNotIn("private", str(page))
            return True

        self.assertTrue(notices.deliver_pending(actor=actor, state_dir=self.state,
                                                command=["fake"], env={}, timeout=1, emit=emit))
        self.assertEqual(notices.pending_after(actor, self.state), 9)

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


class NoticeActorRetentionTests(unittest.TestCase):
    def setUp(self):
        scratch = scratch_dir("notice-actors-")
        self.addCleanup(scratch.cleanup)
        self.state = Path(scratch.name) / "board-notices"
        self.actors = [f"codex/session-{i}" for i in range(128)]

    @staticmethod
    def page(*questions, generation="a" * 16, through=50):
        return notices._project_page({
            "generation": generation, "through": through,
            "notices": [{"seq": i, "kind": "entry", "entry": {"id": f"E{i}", "kind": "question"}}
                        for i in questions],
        })

    def acknowledge(self, actors, page):
        with notices._locked_state(self.state) as state:
            for actor in actors:
                state["sessions"][actor] = {"ts": 100, "owners": {}}
                notices._acknowledge(state, actor, page, 100)

    def test_two_events_per_actor_keep_all_65_poll_cursors(self):
        events = notices._project_page({
            "generation": "a" * 16, "through": 20,
            "notices": [{"seq": i, "kind": "event", "event": {"seq": i}} for i in (17, 18)],
        })
        self.acknowledge(self.actors[:65], events)
        actor = self.actors[0]
        with (mock.patch.object(notices.time, "time", return_value=161),
              mock.patch.object(notices, "_launch_poll") as launch):
            self.assertFalse(notices.deliver_pending(
                actor=actor, state_dir=self.state, command=["board", "pending"],
                env={}, timeout=1, emit=lambda *_: self.fail("event replay"),
            ))
        self.assertEqual(launch.call_args.args[3], ["board", "pending", "20"])

    def test_byte_pressure_evicts_inactive_before_registered_actors(self):
        page = self.page(12, 23)
        self.acknowledge(self.actors, page)
        with notices._locked_state(self.state) as state:
            # A recently closed actor competes with older, still registered actors.
            notices._acknowledge(state, "codex/closed", page, 101)
            limit = len(notices._encode_state(state)) - 1
        with mock.patch.object(notices, "MAX_STATE_BYTES", limit):
            # Exercise the writer directly so the smaller test cap never rejects the input file.
            notices._write_state(self.state, state)
            with notices._locked_state(self.state) as stored:
                self.assertEqual(set(stored["watermarks"]), set(self.actors))
                for actor in self.actors:
                    self.assertEqual(notices._cursor(stored, actor), 50)
                    self.assertEqual(notices._fresh_notices(stored, actor, page), [])

    def test_full_queues_and_question_receipts_survive_concurrent_registration(self):
        delivered = self.page(*range(1, 129), through=128)
        queued = self.page(*range(129, 137), through=136)
        self.acknowledge(self.actors, delivered)
        with notices._locked_state(self.state) as state:
            for actor in self.actors:
                state["polls"][actor] = 161
                state["ready"][actor] = queued
        size = (self.state / "notices.json").stat().st_size
        self.assertGreater(size, 96 * 1024)
        self.assertLessEqual(size, notices.MAX_STATE_BYTES)
        with mock.patch.object(notices, "_encode_state") as encode:
            with notices._locked_state(self.state) as stored:
                self.assertEqual(len(stored["ready"]), 128)
                for actor in self.actors:
                    self.assertEqual(notices._cursor(stored, actor), 128)
                    self.assertEqual(notices._fresh_notices(stored, actor, delivered), [])
            self.assertFalse(notices.deliver_pending(
                actor="codex/unregistered", state_dir=self.state, command=["board", "pending"],
                env={}, timeout=1, emit=lambda *_: self.fail("wrong actor"),
            ))
            encode.assert_not_called()

    def test_refreshing_session_preserves_older_cursor_until_registration_expires(self):
        actor = self.actors[0]
        self.acknowledge([actor], self.page(12))
        week = notices.NOTICE_TTL_SECONDS
        notices.remember_board_session(actor=actor, state_dir=self.state, now=week)
        notices.remember_board_session(actor=actor, state_dir=self.state, now=week + 101)
        self.assertEqual(notices.pending_after(actor, self.state), 50)
        notices.remember_board_session(actor=actor, state_dir=self.state, now=2 * week + 102)
        self.assertIsNone(notices.pending_after(actor, self.state))

    def test_reopened_session_dedupes_exact_questions_per_generation_after_actor_churn(self):
        self.acknowledge(self.actors, self.page(12, 23))
        actor = self.actors[0]
        notices.forget_board_session(actor=actor, state_dir=self.state)
        notices.remember_board_session(actor=actor, state_dir=self.state, now=161)
        with notices._locked_state(self.state) as state:
            # An older question that was never delivered must survive the higher cursor.
            fresh = notices._fresh_notices(state, actor, self.page(9, 12, 23))
            self.assertEqual([view["seq"] for view in fresh], [9])
            changed = self.page(12, 23, generation="b" * 16)
            self.assertEqual(len(notices._fresh_notices(state, actor, changed)), 2)


if __name__ == "__main__":
    unittest.main()
