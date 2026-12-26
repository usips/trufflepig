"""Exercise reports against mixed command and hook audit streams."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

from scratch_dir import scratch_dir

AUDIT = Path(__file__).resolve().parents[1] / "bin/trufflepig-audit"


class AuditMetricsTests(unittest.TestCase):
    def report(self, records, *args, table=False, expected=0):
        with scratch_dir("audit-metrics-") as directory:
            with (Path(directory) / "claude.jsonl").open("w") as log:
                for record in records:
                    print(json.dumps({"harness": "claude", "session": "worker", **record}), file=log)
            command = [sys.executable, str(AUDIT), directory, *args]
            if not table:
                command.append("--json")
            result = subprocess.run(command, capture_output=True, text=True)
        self.assertEqual(result.returncode, expected, result.stderr or result.stdout)
        return result.stdout if table else json.loads(result.stdout)

    def test_hook_failures_cannot_trigger_command_flags_even_in_a_hook_only_session(self):
        pending = {"verb": "hook:pending", "signals": ["error", "usage_error", "slow"],
                   "exit_code": 124, "elapsed_ms": 9000, "error_reason": "timed_out"}
        records = [{"verb": "search", "hits": 2, "elapsed_ms": 12}] * 3 + [pending] * 5
        records += [dict(pending, session="idle")] * 4
        records += [{"verb": "hook:steer", "status": "block", "exit_code": 2, "signals": ["steer_block"]}]
        rows = {row["session"]: row for row in self.report(records)["sessions"]}
        worker = rows["worker"]
        self.assertEqual((worker["calls"], worker["errors"], worker["hooks"], worker["hook_errors"]), (3, 0, 6, 5))
        self.assertEqual(worker["by_hook"]["hook:pending"]["error_reasons"], {"timed_out": 5})
        self.assertEqual((worker["p95_s"], worker["follow_through"], worker["steer"]), (0.012, "0/3", 1))
        idle = rows["idle"]
        self.assertEqual((idle["calls"], idle["errors"], idle["hook_errors"]), (0, 0, 4))
        self.assertIsNone(idle["p95_s"])
        self.assertIn("3 calls, 10 hooks", self.report(records, table=True))

    def test_empty_searches_use_successful_search_denominator_and_keep_coverage(self):
        complete = {"state": "searched", "partial": False, "semantic_status": "unavailable"}
        incomplete = {"state": "searched", "partial": True}
        empty = {"verb": "search", "signals": ["no_hits"], "hits": 0}
        records = [
            dict(empty, coverage={"root": complete}),
            dict(empty, coverage={"home": complete, "peer": incomplete}),
            dict(empty, coverage={"root": {"semantic_status": "ready"}}),
            {"verb": "search", "hits": 1, "coverage": {"root": incomplete}},
            {"verb": "search", "hits": 1},
            dict(empty, exit_code=2, signals=["error", "no_hits"]),
            dict(empty, verb="refs"), dict(empty, verb="map"),
            dict(empty, verb="show", exit_code=2, signals=["error", "no_hits"]),
        ]
        row = self.report(records, expected=3)["sessions"][0]
        self.assertEqual((row["searches"], row["successful_searches"], row["no_hits"]), (6, 5, 3))
        self.assertEqual((row["complete_misses"], row["incomplete_misses"], row["unknown_misses"]), (1, 1, 1))
        self.assertEqual(row["by_verb"]["search"]["incomplete"], 2)
        self.assertEqual(row["by_verb"]["refs"]["no_hits"], 1)
        self.assertEqual(row["by_verb"]["show"]["errors"], 1)
        self.assertEqual(row["reasons"], ["empty searches"])

    def test_no_hit_signals_from_other_verbs_cannot_flag_searches(self):
        records = [{"verb": "search", "hits": 1}] * 3
        records += [{"verb": "map", "signals": ["no_hits"]}, {"verb": "refs", "signals": ["no_hits"]}]
        records += [{"verb": "show", "signals": ["error", "no_hits"]}]
        row = self.report(records)["sessions"][0]
        self.assertEqual(row["no_hits"], 0)
        self.assertEqual(row["follow_through"], "0/3")

    def test_success_with_unknown_hits_does_not_dilute_the_empty_search_rate(self):
        records = [{"verb": "search", "hits": hits} for hits in (0, 0, 2)]
        records += [{"verb": "search", "exit_code": 0, "hits": None, "args": ["--help"]},
                    {"verb": "search", "exit_code": 0}, {"verb": "search", "exit_code": 2}]
        report = self.report(records, expected=3)
        row = report["sessions"][0]
        self.assertEqual((row["successful_searches"], row["with_hits"], row["no_hits"], row["unknown_hits"]),
                         (5, 1, 2, 2))
        self.assertEqual(row["by_verb"]["search"]["unknown_hits"], 2)
        self.assertEqual(sum(group["unknown_hits"] for group in report["searches"]), 2)
        self.assertEqual(row["reasons"], ["empty searches"])

    def test_shared_actor_keeps_native_sessions_and_unobserved_claims_distinct(self):
        first = "feed0000-0000-4000-8000-000000000001"
        second = "feed0000-0000-4000-8000-000000000002"
        search = {"verb": "search", "hits": 1, "harness": "antigravity", "origin_harness": "antigravity"}
        observed = dict(search, identity_source="observed")
        records = [dict(observed, origin_session=first), dict(observed, origin_session=second, verb="show"),
                   dict(search, identity_source="wrapper_hint"), dict(search, identity_source="client_claim"),
                   search]
        report = self.report(records, "--session", "worker")
        rows = report["sessions"]
        self.assertEqual(len(rows), 5)
        self.assertEqual({r["session"] for r in rows}, {"worker"})
        native = {r["origin_session"]: r for r in rows if r["identity_source"] == "observed"}
        self.assertEqual(set(native), {first, second})
        self.assertEqual(native[first]["follow_through"], "0/1")
        self.assertEqual(self.report(records, "--origin-session", first)["sessions"], [native[first]])
        for row in rows:
            if row["identity_source"] != "observed":
                self.assertIsNone(row["origin_harness"])
                self.assertIsNone(row["origin_session"])
        self.assertEqual({group["identity_source"] for group in report["searches"]},
                         {"observed", "unknown", "client_claim", "wrapper_hint"})

    def test_claimed_and_hinted_discovery_do_not_inflate_observed_adoption(self):
        records = [{"verb": "search", "identity_source": source}
                   for source in ("observed", "client_claim", "wrapper_hint", None)]
        records.append({"verb": "hook:steer", "identity_source": "observed", "classes": ["regex"]})
        totals = {r["identity_source"]: r for r in self.report(records, "--adoption")["adoption"]
                  if r["scope"] == "total"}
        self.assertEqual(totals["observed"]["adoption"], 0.5)
        for source in ("client_claim", "wrapper_hint", "unknown"):
            self.assertEqual(totals[source]["trufflepig"], 1)
            self.assertIsNone(totals[source]["adoption"])

    def test_project_query_groups_keep_independent_stage_samples_and_safe_labels(self):
        search = {"verb": "search", "cwd": "/private/repo", "args": ["re:private file:src/"], "hits": 1}
        records = [dict(search, elapsed_ms=ms, total_ms=ms + 10) for ms in range(1, 22)]
        records[0].update(notice_ms=0)
        records[1].update(notice_ms=9)
        records.extend([
            dict(search, options={"--root": "other"}, elapsed_ms=41),
            dict(search, args=["file:src/ sym:private"], elapsed_ms=91),
            dict(search, args=["file:private", "-file:tests"], elapsed_ms=13),
            dict(search, args=["private file:src/"], elapsed_ms=44),
            {"verb": "board", "args": ["post", "private"], "signals": ["error"],
             "error_reason": "usage", "error": "private", "stderr": "private"},
            {"verb": "board", "signals": ["error"], "error_reason": "private"},
            {"verb": "private", "exit_code": 2},
        ])
        report = self.report(records)
        self.assertNotIn("private", json.dumps(report))
        reasons = report["sessions"][0]["by_verb"]["board"]["error_reasons"]
        self.assertEqual(reasons, {"usage": 1, "unknown": 1})
        groups = report["searches"]
        self.assertEqual({g["query_type"] for g in groups}, {"regex", "sym", "filters", "plain"})
        regex = [g for g in groups if g["query_type"] == "regex"]
        self.assertEqual(len({g["project"] for g in regex}), 2)
        timing = next(g["timing"] for g in regex if g["calls"] == 21)
        self.assertEqual(timing["elapsed_ms"], {"samples": 21, "p50": 11, "p95": 20})
        self.assertEqual(timing["total_ms"]["p95"], 30)
        self.assertEqual(timing["notice_ms"], {"samples": 2, "p50": 0, "p95": 9})

    def test_adoption_without_ordinary_discovery_is_unknown(self):
        records = [{"verb": "search"}, {"verb": "show"}, {"verb": "hook:pending"}]
        total = self.report(records, "--adoption")["adoption"][-1]
        self.assertIsNone(total["adoption"])
        records += [{"verb": "hook:steer", "status": "allow", "classes": ["read"]},
                    {"verb": "hook:steer", "status": "block", "classes": ["regex"]}]
        total = self.report(records, "--adoption")["adoption"][-1]
        self.assertEqual((total["coverage"], total["adoption"]), ("unobserved", None))
        self.assertIn("unknown", self.report(records, "--adoption", table=True))

    def test_adoption_counts_suppressed_discovery_but_keeps_reads_separate(self):
        records = [{"verb": verb} for verb in ("search", "map", "refs", "show", "more", "ctx")]
        records += [{"verb": "hook:steer", "status": "suppressed", "classes": ["regex"],
                     "signals": ["steer_suppressed"]},
                    {"verb": "hook:steer", "status": "allow", "classes": ["read"]}]
        total = self.report(records, "--adoption")["adoption"][-1]
        self.assertEqual((total["coverage"], total["adoption"]), ("partial", 0.75))
        self.assertEqual((total["suppressed"], total["reads"], total["trufflepig_reads"]), (1, 1, 3))


if __name__ == "__main__":
    unittest.main()
