"""Findings the report shows apart: the tool-sort class and the lanes it
applies to.

The tool-sort rows are the distinct loss rows a pi cell on the
anthropic-api lane recorded (testdata/tool-sort.loss-findings.json): the
daemon's comparer paired renamed and sorted tools by index, beside real
response-leg losses. Runs go through report_cells.build_run (the real
evidence writer) and report.build, so each case crosses classify, the
cells record, the comparison and report.md.
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import unittest
from typing import Callable, Dict, List, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402

import matrix  # noqa: E402
import report  # noqa: E402
import set_apart  # noqa: E402
from compare import CellKeys  # noqa: E402
from lane_verdict import FindingCounts  # noqa: E402
from ledger import Outcome  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"
WIRE_LANE = "anthropic->anthropic-api"
CONFIG_DIR = os.path.join(rc.REPO, "scripts", "drivers", "config")


def recorded_rows() -> List[dict]:
    with open(os.path.join(rc.TESTDATA, "tool-sort.loss-findings.json"), encoding="utf-8") as handle:
        return json.load(handle)


def health_with(rows: Sequence[dict]) -> str:
    """request-leg-plant with `rows` as its loss findings and counters that
    match them exactly (no overflow)."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        template = wc["loss"][0]
        counts: Dict[Tuple[str, str], int] = {}
        for row in rows:
            counts[(row["lane"], row["path_class"])] = counts.get((row["lane"], row["path_class"]), 0) + 1
        wc["loss"] = [dict(template, lane=lane, path_class=cls, count=n) for (lane, cls), n in sorted(counts.items())]
        wc["loss_findings"] = [dict(row, ts_unix_secs=1) for row in rows]
        wc["checks"] = [dict(row, lane=WIRE_LANE) for row in wc["checks"]]

    return rc.edited_health("request-leg-plant", edit)


def tool_rows() -> List[dict]:
    return [r for r in recorded_rows() if r["leg"] == "request" and r["path"].startswith("/tools/")]


def cell(model: str, rows: Sequence[dict], driver: str = "pi-anthropic.sh", lane: str = "anthropic-api") -> CellPlan:
    return CellPlan(driver=driver, ingress="anthropic", lane=lane, model=model, health=health_with(rows))


def build(plans: Sequence[CellPlan]) -> Tuple[report.Built, Dict[str, CellKeys]]:
    tmp = tempfile.mkdtemp(prefix="set-apart-")
    try:
        run_dir = os.path.join(tmp, "run")
        rc.build_run(run_dir, plans)
        built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
    finally:
        shutil.rmtree(tmp)
    cmp = report.compare_run(None, None, built.results, report.set_apart_rule(rc.PATHS))
    return built, {k.cell: k for k in cmp.cells.cells}


class ToolSortTests(unittest.TestCase):
    built: report.Built
    cells: Dict[str, CellKeys]
    plans: Tuple[CellPlan, ...]

    @classmethod
    def setUpClass(cls) -> None:
        moved = [dict(tool_rows()[0], path_class="moved")]
        whole = [dict(tool_rows()[0], path="/tools/3"), dict(tool_rows()[0], path="/tools")]
        cls.plans = (
            cell("recorded", recorded_rows()),
            cell("tools-only", tool_rows()),
            cell("on-invoke", tool_rows(), lane="bedrock-invoke"),
            cell("claude-client", tool_rows(), driver="claude-code.sh"),
            cell("moved-class", moved),
            cell("whole-tool-or-array", whole),
        )
        cls.built, cls.cells = build(cls.plans)

    def keys(self, model: str) -> CellKeys:
        return self.cells[next(p.cell_id for p in self.plans if p.model == model)]

    def test_the_recorded_tool_rows_are_set_apart_and_the_response_rows_stay_new(self) -> None:
        keys = self.keys("recorded")

        apart = {(i.finding.leg, i.finding.path) for i in keys.apart if i.finding is not None}
        new = {(i.key.leg, i.key.path_class, i.key.path) for i in keys.new}
        self.assertEqual(apart, {(r["leg"], r["path"]) for r in tool_rows()})
        self.assertEqual({i.apart for i in keys.apart}, {set_apart.TOOL_SORT})
        self.assertEqual(new, {("response", "changed", "/content/N/name"), ("response", "missing", "/usage/inference_geo"),
                               ("response", "missing", "/usage/service_tier"), ("response", "missing", "/usage/speed")})

    def test_a_cell_with_only_tool_sort_rows_stays_a_finding_with_no_new_key(self) -> None:
        result = next(r for r in self.built.results if r.entry.spec.model == "tools-only")
        cmp = report.compare_run(None, None, self.built.results, report.set_apart_rule(rc.PATHS))

        self.assertEqual(result.outcome, Outcome.FINDING)
        self.assertEqual(self.keys("tools-only").new, ())
        self.assertEqual(cmp.counts(result), FindingCounts(apart_unheld=len(tool_rows())))
        recorded = next(r for r in self.built.results if r.entry.spec.model == "recorded")
        self.assertEqual(cmp.counts(recorded).new, len(recorded_rows()) - len(tool_rows()))

    def test_tool_rows_outside_the_class_stay_new(self) -> None:
        for model in ("on-invoke", "claude-client", "moved-class", "whole-tool-or-array"):
            with self.subTest(model):
                keys = self.keys(model)

                self.assertEqual(keys.apart, ())
                self.assertTrue(keys.new)

    def test_report_shows_the_class_apart_and_not_in_new_findings(self) -> None:
        text = self.built.files[report.REPORT_MD]
        new_findings = text[text.index("## New findings\n"):text.index("## Lane verdict\n")]
        apart = text[text.index("## Findings set apart\n"):text.index("## Model sources\n")]
        tools_only = report.mdtext.esc(self.keys("tools-only").cell)

        self.assertNotIn(tools_only, new_findings)
        self.assertIn(f"| {tools_only} |", apart)
        self.assertIn(f"| tool sort | {len(tool_rows())} request findings inside tools on ", apart)
        self.assertIn(report.mdtext.esc(self.keys("on-invoke").cell), new_findings)


def write_config(directory: str, edit: Callable[[str], str]) -> str:
    """The committed anthropic-api lane config with `edit` applied."""
    path = os.path.join(directory, "lane.toml")
    with open(os.path.join(CONFIG_DIR, "anthropic-api.toml"), encoding="utf-8") as src:
        body = src.read()
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(edit(body))
    return path


class ToolSortLaneTests(unittest.TestCase):
    def test_the_committed_tool_sort_lanes(self) -> None:
        self.assertEqual(matrix.tool_sort_lanes(rc.PATHS), frozenset({"anthropic-api", "anthropic-api.front-proxy"}))

    def test_sorts_tools_follows_the_lane_config(self) -> None:
        def appended(text: str) -> Callable[[str], str]:
            return lambda body: body + text

        def cloak_off(body: str) -> str:
            return body.replace('auth       = "bearer"', 'auth       = "bearer"\ncloak_mode = "never"')

        cases: List[Tuple[str, Callable[[str], str], bool]] = [
            ("committed", appended(""), True),
            ("normalize-tools-off", appended("\n[cache]\nnormalize_tools = false\n"), False),
            ("normalize-tools-on", appended("\n[cache]\nnormalize_tools = true\n"), True),
            ("cloak-never", cloak_off, False),
            ("env-credential", lambda body: body.replace('"oauth://anthropic"', '"env://ROUTECTL_DRIVER_X_API_KEY"'),
             False),
            ("other-host", lambda body: body.replace("https://api.anthropic.com", "https://proxy.example.com"), False),
            ("unreadable", appended("\nnot toml at all\n"), False),
        ]
        with tempfile.TemporaryDirectory() as directory:
            for name, edit, expected in cases:
                with self.subTest(name):
                    path = write_config(directory, edit)

                    self.assertEqual(matrix.sorts_tools(path), expected)


if __name__ == "__main__":
    unittest.main()
