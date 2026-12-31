"""A request finding inside one tool is new like any other finding.

The case runs through report_cells.build_run (the real evidence writer) and
report.build, so it crosses classify, the cells record, the comparison and
report.md. Which overflow findings are set apart is tested in test_report.
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from collections import Counter
from dataclasses import replace
from typing import Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import mdtext  # noqa: E402
import report  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"
WIRE_LANE = "anthropic->anthropic-api"
SORTING_LANE = "anthropic-api"


def loss_row(leg: str, path_class: str, path: str) -> dict:
    return {"lane": WIRE_LANE, "leg": leg, "path_class": path_class, "path": path}


def health_with(rows: Sequence[dict], dropped: int = 0) -> str:
    """request-leg-plant with `rows` as its loss findings and counters that
    match them, plus `dropped` more losses of the first row's class that the
    finding ring no longer holds."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        template = wc["loss"][0]
        counts = Counter((row["lane"], row["path_class"]) for row in rows)
        counts[(rows[0]["lane"], rows[0]["path_class"])] += dropped
        wc["loss"] = [dict(template, lane=lane, path_class=cls, count=n) for (lane, cls), n in sorted(counts.items())]
        wc["loss_findings"] = [dict(row, ts_unix_secs=1) for row in rows]
        wc["checks"] = [dict(row, lane=WIRE_LANE) for row in wc["checks"]]

    return rc.edited_health("request-leg-plant", edit)


class ToolFindingTests(unittest.TestCase):
    def test_a_finding_inside_a_tool_is_new_on_a_lane_that_sorts_another_clients_tools(self) -> None:
        paths = {"changed": "/tools/0/description", "missing": "/tools/3/cache_control", "added": "/tools/4/strict"}
        health = health_with([loss_row("request", cls, path) for cls, path in paths.items()])
        cell = replace(rc.planned("pi-anthropic.sh", SORTING_LANE)[0], health=health)

        with tempfile.TemporaryDirectory() as run_dir:
            rc.build_run(run_dir, [cell])
            text = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED).files[report.REPORT_MD]

        new, standing, apart = table_rows(text, "Lane verdict")[mdtext.esc(SORTING_LANE)][-3:]
        self.assertEqual((new, standing, apart), ("3", "0", "0"))
        new_findings = text[text.index("## New findings\n"):text.index("## Lane verdict\n")]
        for cls, path in paths.items():
            self.assertIn(f"| {mdtext.esc(WIRE_LANE)} / request / {cls} / {mdtext.esc(path)} |", new_findings)
        self.assertEqual(table_rows(text, "Findings set apart"), {})


if __name__ == "__main__":
    unittest.main()
