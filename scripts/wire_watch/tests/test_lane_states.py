"""The states and finding counts of the two verdict tables.

Each case compares a full planned run with a kept baseline, both built
through report_cells, and reads the lane row and the harness x lane row of
report.md. The front-proxy lane has one harness family, so one changed
cell decides both rows.
"""

from __future__ import annotations

import os
import sys
import unittest
from dataclasses import replace
from typing import Dict, List, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import planned  # noqa: E402
from test_classify_facts import learned_health  # noqa: E402
from test_lane_verdict import ANTHROPIC, CLEAN, FRONT_PROXY, harness_table  # noqa: E402
from test_report import ring_health  # noqa: E402
from test_report_baseline import BaselineCase, front_proxy, full_run, section  # noqa: E402
from test_report_use import table_rows  # noqa: E402
from test_set_apart import health_with, loss_row  # noqa: E402

import mdtext  # noqa: E402

Change = Dict[str, object]

NOTHING: Change = {}
LOSS: Change = {"health": rc.recorded("request-leg-plant")}
# Two findings under one comparison key; the second also counts three losses
# the finding ring dropped, which the report sets apart.
TWO: Change = {"health": ring_health([("missing", 2)], [("missing", 2)])}
TWO_AND_APART: Change = {"health": ring_health([("missing", 5)], [("missing", 2)])}
MARKER: Change = {"unlocalized": 1}
LEARNED: Change = {"health": learned_health({})}
FAILED: Change = {"driver_rc": 1}

COUNT_HEADINGS = ["New (findings)", "Standing (findings)", "Set apart, not in the baseline (findings)"]


def headings(text: str, heading: str) -> List[str]:
    line = next(line for line in section(text, heading).splitlines() if line.startswith("| "))
    return line[2:-2].split(" | ")


class StateCase(BaselineCase):
    def lane_row(self, text: str, lane: str) -> List[str]:
        """[state, covered, new, standing, set apart not in the baseline]"""
        state, covered, _outcomes, *counts = table_rows(text, "Lane verdict")[mdtext.esc(lane)]
        return [state, covered, *counts]

    def harness_row(self, text: str, family: str, lane: str) -> List[str]:
        return harness_table(text)[(family, mdtext.esc(lane))][4:9]


class StateTests(StateCase):
    # (row name, the baseline cell, the cell now, state with every row covered,
    #  [new, standing, set apart not in the baseline])
    ROWS = [
        ("no finding", NOTHING, NOTHING, "clean", ["0", "0", "0"]),
        ("fixed since the baseline", LOSS, NOTHING, "clean", ["0", "0", "0"]),
        ("one standing", LOSS, LOSS, "no-new-findings", ["0", "1", "0"]),
        ("one new", NOTHING, LOSS, "new-findings", ["1", "0", "0"]),
        ("two new in one cell", NOTHING, TWO, "new-findings", ["2", "0", "0"]),
        ("standing beside a set-apart one never seen", TWO, TWO_AND_APART, "no-new-findings", ["0", "2", "1"]),
        ("standing beside a set-apart one held before", TWO_AND_APART, TWO_AND_APART, "no-new-findings",
         ["0", "2", "0"]),
        ("standing marker", MARKER, MARKER, "no-new-findings", ["0", "1", "0"]),
        ("new marker", NOTHING, MARKER, "new-findings", ["1", "0", "0"]),
        ("standing learned verdict", LEARNED, LEARNED, "no-new-findings", ["0", "1", "0"]),
        ("new learned verdict", NOTHING, LEARNED, "new-findings", ["1", "0", "0"]),
    ]

    def test_state_and_counts_on_both_tables(self) -> None:
        for name, then, now, state, counts in self.ROWS:
            self.fresh()
            kept = self.kept(full_run(front_proxy(c4=then)))
            for covered, first, shown in ((18, NOTHING, state), (17, FAILED, "partial")):
                with self.subTest(name, covered=covered):
                    text = self.report_md(self.current(full_run(front_proxy(c0=first, c4=now))), kept)

                    expected = [shown, f"{covered} of 18", *counts]
                    self.assertEqual(self.lane_row(text, FRONT_PROXY), expected)
                    self.assertEqual(self.harness_row(text, "claude", FRONT_PROXY), expected)


class SetApartCountTests(StateCase):
    def pi_run(self, health: str) -> List[rc.CellPlan]:
        plans = planned("pi-anthropic.sh", ANTHROPIC, health=CLEAN)
        others = [p for driver in ("pi-chat.sh", "pi-responses.sh") for p in planned(driver, ANTHROPIC, health=CLEAN)]
        return full_run([replace(plans[0], health=health)] + plans[1:] + others)

    def test_a_set_apart_finding_counts_in_its_own_column_only(self) -> None:
        apart = health_with([loss_row("request", "missing", "/metadata/user_id")], dropped=3)
        now = self.current(self.pi_run(apart))
        # (row name, the baseline cell or None for no baseline, state with every row covered,
        #  [new, standing, set apart not in the baseline])
        rows: List[tuple[str, Optional[str], str, List[str]]] = [
            ("held", apart, "no-new-findings", ["0", "1", "0"]),
            ("never seen", CLEAN, "new-findings", ["1", "0", "1"]),
            ("no baseline", None, "new-findings", ["1", "0", "1"])]
        for name, then, state, counts in rows:
            with self.subTest(name):
                self.fresh()
                text = self.report_md(now, None if then is None else self.kept(self.pi_run(then)))

                self.assertEqual(self.harness_row(text, "pi", ANTHROPIC), [state, "27 of 27", *counts])
                self.assertEqual(self.lane_row(text, ANTHROPIC), ["partial", "27 of 81", *counts])


class LegendTests(StateCase):
    def test_each_table_names_its_unit_and_says_no_state_means_accepted(self) -> None:
        text = self.report_md(self.current(full_run(front_proxy())), None)

        for heading in ("## Lane verdict", "## Tested harness x lane"):
            with self.subTest(heading):
                self.assertEqual([h for h in headings(text, heading) if "finding" in h.lower()], COUNT_HEADINGS)
                self.assertIn("No state means that a finding was accepted", section(text, heading))


if __name__ == "__main__":
    unittest.main()
