"""run.py paid-lane admission: --paid-lanes, --token-budget, one paid cell
in flight per lane, and the budget stop.

Every run goes through test_run.Rig: a stub run_capture, a PATH-stub docker
and a planted paid-lanes table in a throwaway directory. The paid lane is
openai-compat.ollama, whose key is a fake planted in the scratch key dir.
"""

import json
import os
import re
import sys
import tempfile
import unittest
from typing import Dict, List

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
sys.path.insert(0, HERE)
sys.path.insert(0, WIRE_WATCH)

import budget  # noqa: E402
import run  # noqa: E402
from ledger import CellState, NotRunReason  # noqa: E402
from test_run import (  # noqa: E402
    IDENTITY_ARGS, KEYED_PAIRING, PLANTED_KEY, SEAT_PAIRING, Rig, RunTestCase, ids_matching,
)

PAID_LANE = "openai-compat.ollama"
FREE_LANE = "anthropic-api"
PAID_HEADER = "lane\tadmission\tinput_usd_per_mtok\toutput_usd_per_mtok\tcache_read_usd_per_mtok\tsource\tas_of\n"
# The stub's usage snapshot: input 17 + output 5 + cache read 0 billed.
CELL_USAGE = {"reasoning_tokens": 0, "cache_read_billed": 0}
CELL_BILLED = 22


def peak_overlap(starts: Dict[str, dict], ends: Dict[str, dict], cells: List[str]) -> int:
    events = sorted(
        [(starts[c]["start"], 1) for c in cells] + [(ends[c]["end"], -1) for c in cells],
        key=lambda e: (e[0], e[1]),
    )
    live = peak = 0
    for _, delta in events:
        live += delta
        peak = max(peak, live)
    return peak


class BudgetRunCase(RunTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.plant()

    def fresh(self) -> None:
        """A new rig for the next row of a table test, in its own directory."""
        self.rig.kill_leftovers()
        self.rig = Rig(tempfile.mkdtemp(dir=self._tmp.name))
        self.plant()

    def plant(self, admission: str = "required") -> None:
        self.rig.key("ollama-api-key", PLANTED_KEY)
        self.table = os.path.join(self.rig.root, "paid_lanes.tsv")
        with open(self.table, "w", encoding="utf-8") as handle:
            handle.write(
                PAID_HEADER + f"{PAID_LANE}\t{admission}\t1\t2\t0.5\thttps://example.com/pricing\t2026-12-01\n"
            )
        self.paid = ids_matching(KEYED_PAIRING)

    def run_budgeted(self, cells: List[str], *flags: str):
        return self.rig.run(cells, "--paid-lanes", self.table, *flags)

    def not_run_details(self, cells: List[str]) -> List[tuple]:
        states = self.states()
        return [(states[c].state, states[c].reason, states[c].detail) for c in cells]


class InFlightTests(BudgetRunCase):
    def test_a_paid_lane_runs_one_cell_at_a_time_while_free_cells_overlap(self) -> None:
        paid = self.paid[:3]
        free = ids_matching(SEAT_PAIRING)[:4]
        self.rig.behave({}, default={"sleep": 0.4, "full_evidence": CELL_USAGE})

        done = self.run_budgeted(paid + free, "--concurrency", "4", "--token-budget", f"{PAID_LANE}=1000000")

        self.assertEqual(done.returncode, 0, done.stderr)
        starts, ends = self.rig.records("start"), self.rig.records("end")
        self.assertEqual(sorted(starts), sorted(paid + free))
        self.assertEqual(peak_overlap(starts, ends, paid), 1)
        self.assertGreaterEqual(peak_overlap(starts, ends, free), 2)


class BudgetStopTests(BudgetRunCase):
    def test_a_budget_below_one_cell_lets_only_the_first_paid_cell_run(self) -> None:
        self.rig.behave({}, default={"full_evidence": CELL_USAGE})

        done = self.run_budgeted(self.paid, "--concurrency", "4", "--token-budget", f"{PAID_LANE}={CELL_BILLED - 1}")

        self.assertIn(done.returncode, (0, 1), done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), [self.paid[0]])
        first = self.states()[self.paid[0]]
        self.assertIs(first.state, CellState.EXITED)
        self.assertIsNotNone(first.tokens)
        expected = (CellState.NOT_RUN, NotRunReason.TOKEN_BUDGET.value, budget.BUDGET_REACHED)
        self.assertEqual(self.not_run_details(self.paid[1:]), [expected] * (len(self.paid) - 1))

    def test_use_under_the_budget_keeps_launching(self) -> None:
        self.rig.behave({}, default={"full_evidence": CELL_USAGE})

        done = self.run_budgeted(
            self.paid[:3], "--concurrency", "4", "--token-budget", f"{PAID_LANE}={2 * CELL_BILLED}"
        )

        self.assertIn(done.returncode, (0, 1), done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), sorted(self.paid[:2]))
        self.assertEqual(
            self.not_run_details(self.paid[2:3]),
            [(CellState.NOT_RUN, NotRunReason.TOKEN_BUDGET.value, budget.BUDGET_REACHED)],
        )

    def test_a_paid_cell_without_usage_stops_its_lane(self) -> None:
        self.rig.behave({}, default={})

        done = self.run_budgeted(self.paid[:4], "--concurrency", "4", "--token-budget", f"{PAID_LANE}=1000000")

        self.assertIn(done.returncode, (0, 1), done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), [self.paid[0]])
        first = self.states()[self.paid[0]]
        self.assertIs(first.state, CellState.EXITED)
        self.assertIsNone(first.tokens)
        expected = (CellState.NOT_RUN, NotRunReason.TOKEN_BUDGET.value, budget.LANE_USE_UNKNOWN)
        self.assertEqual(self.not_run_details(self.paid[1:4]), [expected] * 3)

    def test_a_paid_cell_stopped_before_it_exits_stops_its_lane(self) -> None:
        # Each first cell writes a full usage snapshot, so only its end state
        # can be what stops the lane. Free slots keep the held cells asking
        # for admission on every pass, which the size cap must not depend on.
        rows = [
            ("timeout", {"sleep": 300}, ("--cell-timeout", "1"), (CellState.TIMEOUT, None)),
            ("size cap", {"bytes": 200_000, "sleep": 300}, ("--cell-cap-bytes", "100000", "--cell-timeout", "15"),
             (CellState.CAP_REACHED, "size")),
            ("interrupted from outside", {"rc": 130}, (), (CellState.INTERRUPTED, None)),
        ]
        for name, behavior, flags, (state, reason) in rows:
            with self.subTest(name):
                self.fresh()
                self.rig.behave({}, default={"full_evidence": CELL_USAGE, **behavior})

                done = self.run_budgeted(
                    self.paid[:3], "--concurrency", "4", "--token-budget", f"{PAID_LANE}=1000000", *flags
                )

                self.assertIn(done.returncode, (0, 1), done.stderr)
                self.assertEqual(sorted(self.rig.records("start")), [self.paid[0]])
                first = self.states()[self.paid[0]]
                self.assertEqual((first.state, first.reason), (state, reason))
                expected = (CellState.NOT_RUN, NotRunReason.TOKEN_BUDGET.value, budget.LANE_USE_UNKNOWN)
                self.assertEqual(self.not_run_details(self.paid[1:3]), [expected] * 2)

    def test_a_free_lane_cell_that_times_out_stops_nothing(self) -> None:
        free = ids_matching(SEAT_PAIRING)[:2]
        self.rig.behave({}, default={"sleep": 300})

        done = self.run_budgeted(free, "--concurrency", "1", "--cell-timeout", "1")

        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), sorted(free))
        self.assertEqual([self.states()[c].state for c in free], [CellState.TIMEOUT] * 2)


class RefusalTests(BudgetRunCase):
    def assert_refused(self, done) -> None:
        self.assertEqual(done.returncode, run.EXIT_USAGE, done.stderr)
        self.assertFalse(os.path.exists(os.path.join(self.rig.report, "run.json")))
        self.assertEqual(self.rig.records("start"), {})

    def test_a_planned_required_lane_without_a_budget_is_refused(self) -> None:
        done = self.run_budgeted(self.paid[:1])

        self.assert_refused(done)
        self.assertIn("is required and planned without a --token-budget", done.stderr)

    def test_a_paid_lane_left_out_by_only_needs_no_budget(self) -> None:
        free = ids_matching(SEAT_PAIRING)[:1]

        done = self.run_budgeted(free)

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), free)

    def test_bad_budget_flags_are_refused(self) -> None:
        rows = [
            ("lane not paid", ["--token-budget", f"{PAID_LANE}=100", "--token-budget", f"{FREE_LANE}=100"]),
            ("no equals sign", ["--token-budget", PAID_LANE]),
            ("not a number", ["--token-budget", f"{PAID_LANE}=lots"]),
            ("zero", ["--token-budget", f"{PAID_LANE}=0"]),
            ("negative", ["--token-budget", f"{PAID_LANE}=-5"]),
            ("empty lane", ["--token-budget", "=100"]),
            ("duplicate lane", ["--token-budget", f"{PAID_LANE}=100", "--token-budget", f"{PAID_LANE}=200"]),
        ]
        for name, flags in rows:
            with self.subTest(name):
                self.assert_refused(self.run_budgeted(self.paid[:1], *flags))

    def test_an_unreadable_paid_lanes_table_is_refused(self) -> None:
        free = ids_matching(SEAT_PAIRING)[:1]
        self.assert_refused(self.rig.run(free, "--paid-lanes", os.path.join(self.rig.root, "absent.tsv")))


class OptInTests(BudgetRunCase):
    def setUp(self) -> None:
        super().setUp()
        self.plant(admission="opt-in")

    def test_an_opt_in_lane_without_a_budget_is_recorded_not_opted_in_and_never_launched(self) -> None:
        free = ids_matching(SEAT_PAIRING)[:2]
        self.rig.behave({}, default={"full_evidence": CELL_USAGE})

        done = self.run_budgeted(self.paid + free, "--concurrency", "4")

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(sorted(self.rig.records("start")), sorted(free))
        expected = (CellState.NOT_RUN, NotRunReason.TOKEN_BUDGET.value, budget.NOT_OPTED_IN)
        self.assertEqual(self.not_run_details(self.paid), [expected] * len(self.paid))
        with open(os.path.join(self.rig.report, "run.json"), encoding="utf-8") as handle:
            self.assertEqual(json.load(handle)["token_budgets"], {})

    def test_an_opt_in_lane_with_a_budget_launches_one_cell_at_a_time(self) -> None:
        paid = self.paid[:3]
        free = ids_matching(SEAT_PAIRING)[:4]
        self.rig.behave({}, default={"sleep": 0.4, "full_evidence": CELL_USAGE})

        done = self.run_budgeted(paid + free, "--concurrency", "4", "--token-budget", f"{PAID_LANE}=1000000")

        self.assertEqual(done.returncode, 0, done.stderr)
        starts, ends = self.rig.records("start"), self.rig.records("end")
        self.assertEqual(sorted(starts), sorted(paid + free))
        self.assertEqual(peak_overlap(starts, ends, paid), 1)
        self.assertGreaterEqual(peak_overlap(starts, ends, free), 2)


class RecordTests(BudgetRunCase):
    def test_run_json_records_the_budgets_given(self) -> None:
        free = ids_matching(SEAT_PAIRING)[:1]
        done = self.run_budgeted(self.paid[:1] + free, "--token-budget", f"{PAID_LANE}=12345")

        self.assertIn(done.returncode, (0, 1), done.stderr)
        with open(os.path.join(self.rig.report, "run.json"), encoding="utf-8") as handle:
            self.assertEqual(json.load(handle)["token_budgets"], {PAID_LANE: 12345})

    def test_the_default_table_is_the_committed_one(self) -> None:
        opts = run.parse_args(["--report-dir", "x", *IDENTITY_ARGS], {})
        self.assertEqual(opts.paid_lanes, os.path.join(WIRE_WATCH, "paid_lanes.tsv"))
        self.assertEqual(dict(opts.token_budgets), {})


# An attribute read of a token field: what a second sum would need.
TOKEN_FIELD_READ = re.compile(r"\.(input_tokens|output_tokens|reasoning_tokens|cache_read_billed)\b")


class OneSumTests(unittest.TestCase):
    def source(self, name: str) -> str:
        with open(os.path.join(WIRE_WATCH, name), encoding="utf-8") as handle:
            return handle.read()

    def test_run_budget_and_estimate_read_no_token_field(self) -> None:
        for name in ("run.py", "budget.py", "estimate.py"):
            with self.subTest(name):
                self.assertEqual(TOKEN_FIELD_READ.findall(self.source(name)), [])

    def test_the_scan_finds_the_sum_in_lane_use(self) -> None:
        self.assertTrue(TOKEN_FIELD_READ.findall(self.source("lane_use.py")))


if __name__ == "__main__":
    unittest.main()
