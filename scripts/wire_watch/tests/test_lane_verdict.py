"""The per-lane verdict in report.md, over the full planned matrix.

Run dirs come from report_cells (the real ledger writer and the real
per-cell evidence writer); cell ids are the committed matrix's own
(report_cells.planned walks matrix.expand), so every row the verdict
counts is a real denominator row. Assertions read report.md only.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Dict, List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan, planned  # noqa: E402
from test_report import GENERATED, RunCase  # noqa: E402
from test_report_use import PAID_HEADER, table_rows  # noqa: E402

import matrix  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from ledger import CellState  # noqa: E402

HEADING = "Lane verdict"
OLLAMA = "openai-compat.ollama"
ANTHROPIC = "anthropic-api"
FRONT_PROXY = "anthropic-api.front-proxy"
CLEAN = rc.recorded("clean-control")


def passing(driver: str, lane: str) -> List[CellPlan]:
    return planned(driver, lane, health=CLEAN)


def front_proxy_passing() -> List[CellPlan]:
    return passing("claude-code.sh", FRONT_PROXY) + passing("claude-code-print.sh", FRONT_PROXY)


class VerdictCase(RunCase):
    def text(self, built: report.Built) -> str:
        return built.files[report.REPORT_MD]

    def verdict_rows(self, built: report.Built) -> Dict[str, List[str]]:
        """{lane: [verdict, covered, outcomes, new findings]}; {} when the
        report has no verdict section."""
        if f"## {HEADING}" not in self.text(built).splitlines():
            return {}
        return table_rows(self.text(built), HEADING)

    def evidence(self, built: report.Built) -> str:
        """What the report says about lanes and harnesses today, for the
        failure message: the verdict section if any, else the old
        harness x ingress rows."""
        lines = self.text(built).splitlines()
        shown = [line for line in lines if line.startswith("| hermes-chat |") or line.startswith("| claude-code")]
        rows = self.verdict_rows(built)
        return "verdict rows: %r\nharness rows:\n%s" % (rows, "\n".join(shown))

    def row(self, built: report.Built, lane: str) -> Optional[List[str]]:
        return self.verdict_rows(built).get(mdtext.esc(lane))


class OneLaneDoesNotTestAnotherTests(VerdictCase):
    def test_one_lane_passing_does_not_test_another(self) -> None:
        plans = passing("hermes-chat.sh", OLLAMA) + planned(
            "hermes-chat.sh", ANTHROPIC, state=CellState.NOT_RUN, reason="credential", detail="missing")

        built = self.build(plans)

        anthropic, ollama = self.row(built, ANTHROPIC), self.row(built, OLLAMA)
        self.assertEqual(anthropic and anthropic[0], "not-tested", self.evidence(built))
        self.assertEqual(ollama and ollama[0], "partial", self.evidence(built))
        self.assertEqual(anthropic and anthropic[1], "0 of 72", self.evidence(built))
        self.assertEqual(ollama and ollama[1], "8 of 72", self.evidence(built))

    def test_run_health_is_not_a_verdict(self) -> None:
        plans = passing("hermes-chat.sh", OLLAMA) + planned(
            "hermes-chat.sh", ANTHROPIC, state=CellState.NOT_RUN, reason="credential", detail="missing")

        built = self.build(plans)

        self.assertTrue(built.complete)
        self.assertIn("Status: COMPLETE", self.text(built).splitlines())
        self.assertEqual(self.row(built, ANTHROPIC)[0], "not-tested")  # type: ignore[index]


class NonCoveringOutcomeTests(VerdictCase):
    # (row name, the one front-proxy cell's evidence or None for absent,
    #  the outcome label it is counted under)
    ROWS = [
        ("FAILED", dict(driver_rc=1), "FAILED 1"),
        ("NOT_RUN(token-budget)", dict(state=CellState.NOT_RUN, reason="token-budget", detail="budget-reached"),
         "NOT_RUN 1"),
        ("TIMEOUT", dict(state=CellState.TIMEOUT), "TIMEOUT 1"),
        ("CAP_REACHED", dict(state=CellState.CAP_REACHED, reason="deadline"), "CAP_REACHED 1"),
        ("INTERRUPTED", dict(state=CellState.INTERRUPTED), "INTERRUPTED 1"),
        ("INCOMPLETE", dict(health_status="http 500"), "INCOMPLETE 1"),
        ("absent", None, "absent 1"),
    ]

    def test_non_covering_outcomes(self) -> None:
        for name, change, label in self.ROWS:
            with self.subTest(name):
                self.fresh()
                plans = front_proxy_passing()
                plans = plans[1:] if change is None else [replace(plans[0], **change)] + plans[1:]

                row = self.row(self.build(plans), FRONT_PROXY)

                self.assertIsNotNone(row)
                self.assertEqual(row[:2], ["partial", "15 of 16"])  # type: ignore[index]
                self.assertIn(label, row[2])  # type: ignore[index]
                self.assertIn("PASS 15", row[2])  # type: ignore[index]


class CleanAndNewFindingsTests(VerdictCase):
    def test_clean_and_new_findings(self) -> None:
        plans = front_proxy_passing()
        finding = replace(plans[3], health=rc.recorded("request-leg-plant"))

        clean = self.row(self.build(plans), FRONT_PROXY)
        self.fresh()
        found = self.row(self.build([finding if p is plans[3] else p for p in plans]), FRONT_PROXY)

        self.assertEqual(clean, ["clean", "16 of 16", "PASS 16", "0"])
        self.assertEqual(found, ["new-findings", "16 of 16", "PASS 15, FINDING 1", "1"])


class OutsideTheMatrixTests(VerdictCase):
    def test_cell_outside_the_matrix_is_never_coverage(self) -> None:
        stray = CellPlan(driver="claude-code.sh", ingress="anthropic", lane=FRONT_PROXY,
                         connection_mode="front-proxy", model="m", health=CLEAN)

        built = self.build([stray])

        self.assertEqual(self.row(built, FRONT_PROXY)[:2], ["not-tested", "0 of 16"])  # type: ignore[index]
        self.assertIn("Cells outside the planned matrix (never coverage): 1", self.text(built))
        self.assertIn(mdtext.esc(stray.cell_id), self.text(built))


class BrokenRoot:
    """A temp root with byte copies of cells.tsv, models.tsv,
    model_sources.tsv and an empty paid_lanes.tsv, and a drivers dir
    linking every entry of the real one except `cases`, which is copied."""

    def __init__(self, base: str) -> None:
        self.root = tempfile.mkdtemp(prefix="root-", dir=base)
        wire_watch = os.path.join(self.root, "scripts", "wire_watch")
        drivers = os.path.join(self.root, "scripts", "drivers")
        os.makedirs(wire_watch)
        os.makedirs(drivers)
        for name in ("cells.tsv", "models.tsv", "model_sources.tsv"):
            shutil.copyfile(os.path.join(rc.WIRE_WATCH, name), os.path.join(wire_watch, name))
        with open(os.path.join(wire_watch, "paid_lanes.tsv"), "w", encoding="utf-8") as handle:
            handle.write(PAID_HEADER)
        for name in os.listdir(rc.PATHS.drivers_dir):
            if name != "cases":
                os.symlink(os.path.join(rc.PATHS.drivers_dir, name), os.path.join(drivers, name))
        shutil.copytree(rc.PATHS.cases_dir, os.path.join(drivers, "cases"))
        self.paths = matrix.Paths.from_root(self.root)


def _empty_cases(root: BrokenRoot) -> None:
    shutil.rmtree(root.paths.cases_dir)
    os.makedirs(root.paths.cases_dir)


def _bad_cells_tsv(root: BrokenRoot) -> None:
    with open(root.paths.cells_tsv, "a", encoding="utf-8") as handle:
        handle.write("hermes-chat.sh\topenai\tno-such-lane\tbase-url\tanthropic\t-\t-\n")


class DenominatorUnavailableTests(VerdictCase):
    # (row name, how the root is broken, the header reason it gives)
    BREAKS = [
        ("case expansion", _empty_cases, "- planned matrix unavailable: MatrixError"),
        ("cells.tsv refused", _bad_cells_tsv, "- `cells.tsv` refused: 1 bad row(s)"),
    ]

    def build_at(self, root: BrokenRoot, plans: Sequence[CellPlan]) -> report.Built:
        rc.build_run(self.run_dir, plans)
        return report.build(self.run_dir, root.paths, report.context(root.paths, None), GENERATED)

    def test_denominator_unavailable(self) -> None:
        for name, breaks, reason in self.BREAKS:
            with self.subTest(name):
                self.fresh()
                root = BrokenRoot(self._tmp.name)
                breaks(root)

                built = self.build_at(root, front_proxy_passing())

                lines = self.text(built).splitlines()
                section = lines[lines.index(f"## {HEADING}"):]
                self.assertFalse(built.complete)
                self.assertIn("Status: INCOMPLETE", lines)
                self.assertIn(reason, lines)
                self.assertIn("Unavailable: the planned matrix could not be expanded, so no lane has a verdict",
                              section)
                self.assertEqual(self.verdict_rows(built), {})

    def test_an_intact_copied_root_has_a_verdict(self) -> None:
        built = self.build_at(BrokenRoot(self._tmp.name), front_proxy_passing())

        self.assertTrue(built.complete)
        self.assertEqual(self.row(built, FRONT_PROXY)[0], "clean")  # type: ignore[index]

    def test_every_cells_tsv_lane_has_a_verdict_row(self) -> None:
        built = self.build(front_proxy_passing())

        lanes = {mdtext.esc(lane) for lane in matrix.cell_lanes(rc.PATHS.cells_tsv)}
        self.assertEqual(set(self.verdict_rows(built)), lanes)
        self.assertEqual(len(lanes), 7)


if __name__ == "__main__":
    unittest.main()
