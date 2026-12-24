"""report.py: the per-lane count of PASS or FINDING cells whose capture rig refused
the fixture, and of those whose rig did not run because the case's pattern
cannot appear there ("Wire shape not verified").

Run dirs come from report_cells: each cell's client_result.json is written
by the real evidence writer, with `--rig-rc` as capture_driver.sh passes it
(omitted for a cell whose rig never ran, which the writer records as null).
"""

from __future__ import annotations

import os
import sys
import unittest
from dataclasses import replace
from typing import Dict, List, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan, plant  # noqa: E402
from test_report import RunCase  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import cells_record  # noqa: E402
import decide_md  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from ledger import Outcome  # noqa: E402

HEADING = decide_md.RIG_REFUSED_HEADING
OLLAMA = "openai-compat.ollama"
LANE = mdtext.esc(OLLAMA)
OTHER_LANE = mdtext.esc("openai-responses")
SKIPPED = "pattern-not-applicable:baseline/openai-responses/codex"


def clean(model: str, **kw: object) -> CellPlan:
    """A cell on the Ollama lane whose recorded clean snapshot classifies PASS."""
    return replace(plant("clean-control", model=model, lane=OLLAMA), **kw)


class RigRefusedCountTests(RunCase):
    def rows(self, plans: Sequence[CellPlan]) -> Dict[str, List[str]]:
        return table_rows(self.build(plans).files[report.REPORT_MD], HEADING)

    def test_each_cell_kind_counts_by_outcome_with_a_nonzero_rig_exit(self) -> None:
        cases = [
            ("pass with rig exit 1 is counted", clean("a", rig_rc=1), Outcome.PASS, ["1", "1", "0"]),
            ("finding with rig exit 1 is counted", plant("request-leg-plant", lane=OLLAMA, rig_rc=1),
             Outcome.FINDING, ["1", "1", "0"]),
            ("finding whose driver failed is still counted by outcome",
             plant("request-leg-plant", lane=OLLAMA, rig_rc=1, driver_rc=1), Outcome.FINDING, ["1", "1", "0"]),
            ("pass with rig exit 0 is not", clean("a", rig_rc=0), Outcome.PASS, ["1", "0", "0"]),
            ("failed with rig exit 1 is not", clean("a", rig_rc=1, driver_rc=1), Outcome.FAILED, ["0", "0", "0"]),
            ("pass with a null rig exit is not", clean("a", rig_rc=None), Outcome.PASS, ["1", "0", "0"]),
            ("pass with the rig skipped counts as not applicable, not refused",
             clean("a", rig_rc=None, rig_skipped=SKIPPED), Outcome.PASS, ["1", "0", "1"]),
            ("failed with the rig skipped is not counted",
             clean("a", rig_rc=None, rig_skipped=SKIPPED, driver_rc=1), Outcome.FAILED, ["0", "0", "0"]),
        ]
        for name, plan, outcome, expected in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plan])

                self.assertEqual(built.results[0].outcome, outcome)
                self.assertEqual(table_rows(built.files[report.REPORT_MD], HEADING)[LANE], expected)

    def test_counts_sum_per_lane_and_never_cross_lanes(self) -> None:
        plans = [
            clean("a", rig_rc=1),
            clean("b", rig_rc=1),
            clean("c", rig_rc=0),
            clean("d", rig_rc=None),
            clean("e", rig_rc=1, driver_rc=1),
            plant("request-leg-plant", rig_rc=0),
        ]

        rows = self.rows(plans)

        self.assertEqual(rows, {LANE: ["4", "2", "0"], OTHER_LANE: ["1", "0", "0"]})

    def test_a_skipped_cell_is_counted_apart_from_a_refused_one(self) -> None:
        plans = [
            clean("a", rig_rc=1),
            clean("b", rig_rc=None, rig_skipped=SKIPPED),
            clean("c", rig_rc=None, rig_skipped=SKIPPED),
            clean("d", rig_rc=0),
        ]

        built = self.build(plans)

        self.assertEqual(table_rows(built.files[report.REPORT_MD], HEADING), {LANE: ["4", "1", "2"]})
        self.assertEqual([r.rig_skipped for r in built.results], ["", SKIPPED, SKIPPED, ""])

    def test_the_section_follows_the_lane_verdict_and_claims_neither_failure_nor_coverage(self) -> None:
        text = self.build([clean("a", rig_rc=1)]).files[report.REPORT_MD]

        self.assertLess(text.index("## Lane verdict\n"), text.index(f"## {HEADING}\n"))
        self.assertLess(text.index(f"## {HEADING}\n"), text.index("## Tested harness x lane\n"))
        self.assertIn("a refused or skipped shape check is not a failed session", text)
        self.assertIn("these counts are by outcome and say nothing about coverage", text)


class RigRefusedIsShownOnlyTests(RunCase):
    def plans(self, rig_rc: object) -> List[CellPlan]:
        return [
            clean("a", rig_rc=rig_rc),
            clean("b", rig_rc=rig_rc, driver_rc=1),
            plant("request-leg-plant", lane=OLLAMA, rig_rc=rig_rc),
        ]

    def test_outcomes_and_cells_jsonl_bytes_do_not_depend_on_the_rig_exit(self) -> None:
        refused = self.build(self.plans(1))
        self.fresh()
        accepted = self.build(self.plans(0))

        self.assertEqual([r.rig_rc for r in refused.results], [1, 1, 1])
        self.assertEqual([r.rig_rc for r in accepted.results], [0, 0, 0])
        self.assertEqual([(r.outcome, r.reason) for r in refused.results],
                         [(r.outcome, r.reason) for r in accepted.results])
        self.assertEqual(refused.files[report.CELLS_JSONL], accepted.files[report.CELLS_JSONL])

    def test_cells_jsonl_is_the_same_bytes_without_the_carried_rig_exit(self) -> None:
        built = self.build(self.plans(1))
        stored = cells_record.load(built.files[report.CELLS_JSONL])

        without = [replace(r, rig_rc=None) for r in built.results]

        self.assertEqual(cells_record.text(stored.header, cells_record.records(without)),
                         built.files[report.CELLS_JSONL])
        self.assertEqual(cells_record.SCHEMA, "routectl-wire-watch-cells/2")


if __name__ == "__main__":
    unittest.main()
