"""Audit evidence from current-source, indexed, multi-path and private CLI replies."""
import json
import unittest

import test_agent_wrapper as wrapper_tests
from trufflepig_audit_response import (
    coverage_summary,
    first_read_error,
    incomplete_coverage,
    parse_lines_response,
)
from trufflepig_board_audit import (
    PRIVATE_OPTIONS,
    audit_arguments,
    audit_options,
    board_error_reason,
    private_error_prefix,
    recent_call,
)


def lines_coverage(summary):
    return coverage_summary(parse_lines_response(f"coverage: {summary}\n".encode()))


class CoverageEvidenceTests(unittest.TestCase):
    def test_worktree_spaces_and_member_names_do_not_hide_missing_coverage(self):
        rows = [
            {"member": "app", "worktree": "feature one", "state": "unavailable"},
            {"member": "scope", "state": "timed_out"},
            {"member": "indexed", "state": "warming"},
            {"member": "filters", "state": "not_searched"},
            {"member": "refs", "state": "searched", "partial": True},
            {"member": "lib", "state": "searched"},
        ]
        page = ("app@feature one unavailable (root missing); scope timed out; indexed warming; "
                "filters not searched; refs partial (2 unsearched); lib complete; "
                "refs 2 sites in 2 files; scope home")
        evidence = lines_coverage(page)
        self.assertEqual(evidence, coverage_summary({"coverage": rows}))
        self.assertTrue(incomplete_coverage(evidence))
        for missing in ("app@feature one unavailable (root missing)", "scope unavailable",
                        "indexed partial", "filters timed out", "refs warming"):
            with self.subTest(missing=missing):
                self.assertTrue(incomplete_coverage(lines_coverage(f"{missing}; lib complete")))

    def test_unknown_coverage_is_neither_complete_nor_explicitly_incomplete(self):
        for evidence in (lines_coverage("app@unrecognized label; lib complete"),
                         lines_coverage("lib complete; semantic unavailable"),
                         lines_coverage("scope home"), coverage_summary({"coverage": {}}),
                         coverage_summary({"coverage": [{"member": "app"}, {"member": "lib", "state": "searched"}]})):
            with self.subTest(evidence=evidence):
                self.assertFalse(incomplete_coverage(evidence))
                self.assertTrue(any(row.get("state") is None for row in evidence.values()))
        self.assertEqual(lines_coverage("current source (1 read, 3 prefiltered, 4 walked)"),
                         coverage_summary({"coverage": {"current_source": {"complete": True}}}))

    def test_missing_lexical_evidence_has_distinct_causes(self):
        cases = [
            ("indexed 1/8; walk_failures 1", {"walk_failures": 1}),
            ("indexed 2/2; truncated 1", {"truncated_files": 1}),
            ("indexed 0/0; partial (unsearched unknown: deadline)",
             {"current_source": {"unsearched_unknown": True}}),
            ("indexed 2/3; partial (read_error 1; damaged_contents 1)",
             {"live_read_failures": 1, "damaged_files": 1}),
            ("indexed 2/2; partial (worktree_reextraction incomplete)",
             {"worktree_reextraction": {"status": "incomplete"}}),
            ("indexed 1/9; absence=not_proven", {"absence": "not_proven"}),
            ("indexed 2/2; worktree index warming; served from main", {"state": "parent_fallback"}),
            ("a not searched", [{"member": "a", "state": "not_searched"}]),
            ("a timed out", [{"member": "a", "state": "timed_out"}]),
            ("a complete truncated (refs 4 sites in 1 files)",
             [{"member": "a", "state": "searched", "truncated": True}]),
            ("a@topic warming → served from a index (1 file differs) partial (1 unsearched)",
             [{"member": "a", "worktree": "topic", "state": "parent_fallback", "partial": True}]),
        ]
        for summary, coverage in cases:
            with self.subTest(summary=summary):
                evidence = lines_coverage(summary)
                self.assertEqual(evidence, coverage_summary({"coverage": coverage}))
                self.assertTrue(incomplete_coverage(evidence))

    def test_workspace_partial_survives_stateless_digest(self):
        expected = lines_coverage("a complete; b partial (2 unsearched: deadline; count unknown)")
        self.assertTrue(incomplete_coverage(expected))
        for fields in ({"coverage": {"current_source": {"complete": False}}},
                       {"coverage": {"current_source_unsearched": 2}},
                       {"complete": False}, {"unsearched": 2}, {"unsearched_unknown": True},
                       {"absence": "not_proven"}):
            with self.subTest(fields=fields):
                rows = [{"member": "a", "state": "searched"},
                        {"member": "b", "state": "searched", **fields}]
                self.assertEqual(coverage_summary({"coverage": rows}), expected)

    def test_model_degradation_and_file_filter_are_not_lexical_omissions(self):
        summary = lines_coverage("indexed 1/42; excluded 2; parse_failures 1; "
                                 "semantic partial (loading); rerank unavailable (worker busy)")
        self.assertFalse(incomplete_coverage(summary))
        self.assertEqual(summary["root"]["semantic_reason"], "loading")
        self.assertEqual(summary["root"]["rerank_reason"], "worker busy")
        self.assertEqual(summary["root"]["parse_failures"], 1)
        self.assertNotIn("hits", parse_lines_response(b"Usage: trufflepig search\n"))

    def test_multi_path_error_uses_first_failed_read_only(self):
        source = (b"one lines 1-3\n1\tpath:x\n2\terror: secret\n3\tverified: false\n"
                  b"verified: current file\n")
        self.assertFalse(first_read_error(parse_lines_response(source)))
        failure = (b"path:two\nerror: source_unavailable: missing\nverified: false\n"
                   b"path:three\nerror: invalid_range: empty\nverified: false\n")
        reads = [{"verified": True}, {"error": "source_unavailable: missing", "verified": False},
                 {"error": "invalid_range: empty", "verified": False}]
        self.assertEqual(first_read_error(parse_lines_response(source + failure)),
                         first_read_error({"reads": reads}))
        self.assertEqual(first_read_error({"reads": reads}), "source_unavailable: missing")
        tiny = b"#2\nerror: source_unavailable\nverified: false\n"
        self.assertEqual(first_read_error(parse_lines_response(tiny)), "source_unavailable")

    def test_feedback_carries_known_board_reason_without_legacy_coverage_or_text(self):
        record = {"verb": "board", "error": "error: private_body", "error_reason": "usage",
                  "coverage": {"private_body": {"partial": True}}}
        call = recent_call(record)
        self.assertEqual(call["error_prefix"], "usage:")
        self.assertNotIn("private_body", json.dumps(call))
        record.update(error="private_body: invalid_actor: fake", error_reason="private_body")
        self.assertIsNone(recent_call(record)["error_prefix"])

    def test_ambiguous_recent_calls_drop_verb_arguments_and_output(self):
        self.assertIn("--board-payload", PRIVATE_OPTIONS)
        self.assertEqual(audit_options("search", {"--board-payload": "private_body"}), {})
        self.assertEqual(audit_options("private", {"--root": "private_body"}), {})
        self.assertEqual(audit_arguments("private", ["private_body"]), [])
        for record in [
            {"verb": "private", "args": ["private_body"]},
            {"verb": "private_body", "args": ["board", "post", "P7", "note", "private_body"]},
            {"verb": "search", "args": ["board", "new", "private_body"]},
            {"verb": "status", "args": ["feedback", "wrong", "private_body"]},
            {"verb": "private_body", "args": []},
            {"verb": "show", "options": {"--board-payload": "private_body"}, "args": ["private_body"]},
        ]:
            with self.subTest(record=record):
                call = recent_call(dict(record, stderr="private_body: echoed",
                                        coverage={"private_body": {"partial": True}}))
                self.assertEqual((call["verb"], call["args"]), ("private", []))
                self.assertNotIn("private_body", json.dumps(call))


class WrapperEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.cli = wrapper_tests.AgentWrapperTests()
        self.addCleanup(self.cli.doCleanups)
        self.cli.setUp()

    def record(self, *args, stdout="", stderr="", code=0):
        self.cli.env.update(RESPONSE=stdout, STDERR=stderr, EXIT=str(code))
        result = self.cli.run_wrapper(*args)
        self.assertEqual(result.returncode, code, result.stderr)
        self.assertEqual(result.stdout, stdout.partition("\nlanes: ")[0].encode()
                         + (b"\n" if "\nlanes: " in stdout else b""))
        self.assertEqual(result.stderr, stderr.encode())
        return self.cli.last_record()

    def test_stateless_hits_survive_compact_rendering_and_cursors_do_not_count(self):
        path = "src/with%20spaces%3A%25.rs"
        handle = f"read:path:{'a' * 64}:{path}:2427-2476@{'f' * 64}@2427"
        handles = [handle, "read:path:root-digest:x.rs:0-1@revision"]
        page = (f"{handle}\tpkg/{path}:30-32\n  30: {handle}\tfile.rs:8-9\n"
                f"{handles[1]}\tpkg/x.rs:1-1\tname\ncoverage: pkg complete\n"
                f"next: show {handle}\n{handle}\tpkg/after.rs:1-1\n")
        expected = [{"handle": value} for value in handles]
        self.assertEqual(parse_lines_response(page.encode())["hits"], expected)
        lines = self.record("--no-cache", "search", "needle", stdout=page)
        response = {"hits": expected, "coverage": [{"member": "pkg", "state": "searched"}]}
        raw = self.record("--json", "--no-cache", "search", "needle", stdout=json.dumps(response))
        for record in (lines, raw):
            self.assertEqual(record["hits"], 2)
            self.assertNotIn("no_hits", record["signals"])
            self.assertNotIn("incomplete_miss", record["signals"])
        self.assertEqual(lines["coverage"], raw["coverage"])

    def test_missing_sources_remain_distinct_from_optional_lane_failures(self):
        for args, page in [
            ((), "coverage: indexed 1/3; partial (2 unsearched: deadline)\n"),
            (("--json",), '{"hits":[],"absence":"not_proven","coverage":[]}'),
            ((), "coverage: indexed 1/1\ntruncated: true\n"),
        ]:
            with self.subTest(page=page):
                row = self.record(*args, "search", "missing", stdout=page)
                self.assertIn("incomplete_miss", row["signals"])
        for args, page in [
            ((), "coverage: indexed 1/3; semantic unavailable (busy)\n"),
            (("--json",), '{"hits":[],"coverage":{"semantic_status":"unavailable"}}'),
        ]:
            row = self.record(*args, "search", "missing", stdout=page)
            self.assertIn("no_hits", row["signals"])
            self.assertIn("semantic_degraded", row["signals"])
            self.assertNotIn("incomplete_miss", row["signals"])

    def test_ready_and_degraded_lane_states_match_per_member(self):
        lanes = {
            "a@topic": {"semantic": "ready", "rerank": "ready", "rerank_window": 8},
            "b": {"semantic": "partial", "semantic_reason": "loading",
                  "rerank": "unavailable", "rerank_reason": "worker busy"},
        }
        page = ("coverage: a@topic complete; b complete; semantic partial (loading); "
                "rerank unavailable (worker busy)\nlanes: " + json.dumps(lanes) + "\n")
        lines = self.record("search", "x", stdout=page)
        self.assertEqual(lines["coverage"]["a@topic"]["semantic_status"], "ready")
        self.assertEqual(lines["coverage"]["b"]["semantic_reason"], "loading")
        for key in ("coverage", "issues"):
            with self.subTest(key=key):
                coverage = [
                    {"member": "a", "state": "searched", "worktree": "topic",
                     key: {"semantic_status": "ready", "rerank_status": "ready", "rerank_window": 8}},
                    {"member": "b", "state": "searched",
                     key: {"semantic_status": "partial", "semantic_reason": "loading",
                           "rerank_status": "unavailable", "rerank_reason": "worker busy"}},
                ]
                raw = self.record("--json", "search", "x", stdout=json.dumps({"hits": [], "coverage": coverage}))
                self.assertEqual(raw["coverage"], lines["coverage"])

    def test_board_errors_only_retain_known_reasons(self):
        for error, reason in [
            ("error: unexpected argument '--private_body' found", "usage"),
            ("error: invalid_state: private_body", "invalid_state"),
            ("invalid_body: private_body: timed_out: example", "invalid_body"),
            ("database is locked: private_body", "database_locked"),
            ("private_body: invalid_actor: nested", None),
        ]:
            with self.subTest(error=error):
                row = self.record("board", "post", "P7", "note", "private_body", stderr=error, code=2)
                self.assertEqual(row.get("error_reason"), reason)
                self.assertNotIn("private_body", json.dumps(row))
        error = {"code": "invalid_actor", "message": "private_body"}
        row = self.record("--json", "feedback", "ls", stdout=json.dumps({"error": error}), code=2)
        self.assertEqual(row["error_reason"], "invalid_actor")
        self.assertNotIn("private_body", json.dumps(row))
        self.assertIsNone(board_error_reason({"code": "private_body"}, ""))
        self.assertFalse(private_error_prefix("private_body: note"))
        row = self.record("board", "show", "P7", stdout="body\ncoverage: semantic partial (private_body)\n")
        self.assertNotIn("private_body", json.dumps(row))
