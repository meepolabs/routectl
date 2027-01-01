"""The per-lane verdict in report.md, over the full planned matrix.

Run dirs come from report_cells (the real ledger writer and the real
per-cell evidence writer); cell ids are the committed matrix's own
(report_cells.planned walks matrix.expand), so every row the verdict
counts is a real denominator row. Assertions read report.md, except the
predicate and family-map units, which call lane_verdict directly.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Dict, List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import inputs_fixture  # noqa: E402
import report_cells as rc  # noqa: E402
from report_cells import CellPlan, planned  # noqa: E402
from test_report import GENERATED, RunCase  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import lane_verdict  # noqa: E402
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
        """{lane: [verdict, covered, outcomes, new, standing, set apart and
        not in the baseline]}; {} when the report has no verdict section."""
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
        self.assertEqual(anthropic and anthropic[1], "0 of 81", self.evidence(built))
        self.assertEqual(ollama and ollama[1], "9 of 27", self.evidence(built))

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
        ("NOT_RUN(token-budget, not-opted-in)",
         dict(state=CellState.NOT_RUN, reason="token-budget", detail="not-opted-in"), "NOT_RUN 1"),
        ("NOT_RUN(held)", dict(state=CellState.NOT_RUN, reason="held", detail="account-on-hold"), "NOT_RUN 1"),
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
                self.assertEqual(row[:2], ["partial", "17 of 18"])  # type: ignore[index]
                self.assertIn(label, row[2])  # type: ignore[index]
                self.assertIn("PASS 17", row[2])  # type: ignore[index]


class CleanAndNewFindingsTests(VerdictCase):
    def test_clean_and_new_findings(self) -> None:
        plans = front_proxy_passing()
        finding = replace(plans[3], health=rc.recorded("request-leg-plant"))

        clean = self.row(self.build(plans), FRONT_PROXY)
        self.fresh()
        found = self.row(self.build([finding if p is plans[3] else p for p in plans]), FRONT_PROXY)

        self.assertEqual(clean, ["clean", "18 of 18", "PASS 18", "0", "0", "0"])
        self.assertEqual(found, ["new-findings", "18 of 18", "PASS 17, FINDING 1", "1", "0", "0"])


class OutsideTheMatrixTests(VerdictCase):
    def test_cell_outside_the_matrix_is_never_coverage(self) -> None:
        stray = CellPlan(driver="claude-code.sh", ingress="anthropic", lane=FRONT_PROXY,
                         connection_mode="front-proxy", model="m", health=CLEAN)

        built = self.build([stray])

        self.assertEqual(self.row(built, FRONT_PROXY)[:2], ["not-tested", "0 of 18"])  # type: ignore[index]
        self.assertIn("Cells outside the planned matrix (never coverage): 1", self.text(built))
        self.assertIn(mdtext.esc(stray.cell_id), self.text(built))


class BrokenRoot:
    """A temp root with byte copies of cells.tsv, models.tsv,
    model_sources.tsv and paid_lanes.tsv, and a drivers dir linking every
    entry of the real one except `cases`, which is copied."""

    def __init__(self, base: str) -> None:
        self.root = tempfile.mkdtemp(prefix="root-", dir=base)
        wire_watch = os.path.join(self.root, "scripts", "wire_watch")
        drivers = os.path.join(self.root, "scripts", "drivers")
        os.makedirs(wire_watch)
        os.makedirs(drivers)
        for name in ("cells.tsv", "models.tsv", "model_sources.tsv", "paid_lanes.tsv"):
            shutil.copyfile(os.path.join(rc.WIRE_WATCH, name), os.path.join(wire_watch, name))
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
        self.assertEqual(len(lanes), 14)


HARNESS_HEADING = "Tested harness x lane"
# Differs from the fixture's Claude pin, so the presented-client column is
# shown to read compiled_clients, not the harness pin.
PRESENTED_CLAUDE = "1.9.0"


def harness_inputs() -> "rc.ledger.RunInputs":
    """The committed inputs (digests match disk) with the fixture's harness
    pins and compiled clients."""
    return replace(matrix.run_inputs(rc.PATHS), harness=inputs_fixture.HARNESS,
                   compiled_clients=replace(inputs_fixture.COMPILED, claude=PRESENTED_CLAUDE))


def harness_table(text: str) -> Dict[tuple, List[str]]:
    """{(harness, lane): row cells} for the `## Tested harness x lane` table."""
    lines = text.splitlines()
    rows: Dict[tuple, List[str]] = {}
    seen_rule = False
    for line in lines[lines.index(f"## {HARNESS_HEADING}") + 1:]:
        if line.startswith("## "):
            break
        if not line.startswith("| "):
            continue
        cells = [c.strip() for c in line.strip("|").split(" | ")]
        if cells[0] == "---":
            seen_rule = True
        elif seen_rule:
            rows[(cells[0], cells[3])] = cells
    return rows


class HarnessLaneTableTests(VerdictCase):
    def table(self, plans: Sequence[CellPlan]) -> Dict[tuple, List[str]]:
        built = self.build(plans, inputs=harness_inputs())
        self.assertTrue(built.complete, self.text(built))
        return harness_table(self.text(built))

    def test_harness_table_versions_as_code_spans(self) -> None:
        h = inputs_fixture.HARNESS
        commit, date = f"`{rc.IDENTITY.commit}`", "`2026-10-12`"
        fp, ol, an = mdtext.esc(FRONT_PROXY), mdtext.esc(OLLAMA), mdtext.esc(ANTHROPIC)
        expected = {
            ("claude", FRONT_PROXY): ["claude", "`2.0.0`", f"`{PRESENTED_CLAUDE}`", fp, "clean",
                                      "18 of 18", "0", "0", "0", commit, date],
            ("codex", OLLAMA): ["codex", "`0.100.0`", "`0.100.0`", ol, "not-tested", "0 of 9", "0", "0", "0",
                                commit, date],
            ("hermes", OLLAMA): ["hermes", f"`{h.hermes}` (commit `{h.hermes_commit}`)", "-", ol,
                                 "clean", "9 of 9", "0", "0", "0", commit, date],
            ("pi", ANTHROPIC): ["pi", "`0.50.0`", "-", an, "not-tested", "0 of 27", "0", "0", "0", commit, date],
        }

        rows = self.table(front_proxy_passing() + passing("hermes-chat.sh", OLLAMA))

        for key, row in expected.items():
            with self.subTest(key):
                self.assertEqual(rows.get((key[0], mdtext.esc(key[1]))), row)

    def test_family_groups_drivers(self) -> None:
        hermes = ("hermes", mdtext.esc(ANTHROPIC))
        # (row name, plans, hermes verdict and coverage on the lane)
        cases = [
            ("only hermes-chat passed", passing("hermes-chat.sh", ANTHROPIC), ["partial", "9 of 27"]),
            ("every hermes driver passed",
             [p for d in ("hermes-chat.sh", "hermes-anthropic.sh", "hermes-responses.sh")
              for p in passing(d, ANTHROPIC)],
             ["clean", "27 of 27"]),
        ]
        for name, plans, verdict in cases:
            with self.subTest(name):
                self.fresh()

                rows = self.table(plans)

                self.assertEqual([r[4:6] for k, r in rows.items() if k == hermes], [verdict])
                self.assertEqual(len([k for k in rows if k[0] == "hermes"]), 13)

    def test_every_committed_driver_has_a_family(self) -> None:
        drivers = {row.driver for row in matrix.load_rows(rc.PATHS)}

        families = {lane_verdict.family(d) for d in drivers}

        self.assertEqual(families, {"claude", "codex", "hermes", "pi"})

    def test_family_map(self) -> None:
        mapped = [("claude-code.sh", "claude"), ("claude-code-print.sh", "claude"), ("codex.sh", "codex"),
                  ("hermes-chat.sh", "hermes"), ("pi-anthropic.sh", "pi")]
        unmapped = ["external-agent-cli.sh", "codex-cli.sh", "hermes-.sh", "pi.sh", "claude.sh", "codex"]
        for driver, family in mapped:
            with self.subTest(driver):
                self.assertEqual(lane_verdict.family(driver), family)
        for driver in unmapped:
            with self.subTest(driver):
                with self.assertRaises(lane_verdict.UnmappedDriver):
                    lane_verdict.family(driver)


EXTERNAL = "external-agent-cli.sh"


def _external_row(root: BrokenRoot) -> None:
    with open(root.paths.cells_tsv, "a", encoding="utf-8") as handle:
        handle.write(f"{EXTERNAL}\tanthropic\tanthropic-api\tbase-url\tanthropic\t-\t-\n")


class UnmappedDriverTests(VerdictCase):
    def report_main(self, root: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-I", os.path.join(rc.WIRE_WATCH, "report.py"),
                               "--report-dir", self.run_dir, "--root", root],
                              capture_output=True, text=True, check=False, timeout=120)

    def test_unmapped_driver_refused(self) -> None:
        stray = CellPlan(driver=EXTERNAL, ingress="anthropic", lane=FRONT_PROXY,
                         connection_mode="front-proxy", model="m", health=CLEAN)
        # (row name, plans, how the root is changed)
        cases = [
            ("run.json entry", front_proxy_passing() + [stray], None),
            ("cells.tsv row", front_proxy_passing(), _external_row),
        ]
        for name, plans, change in cases:
            with self.subTest(name):
                self.fresh()
                root = BrokenRoot(self._tmp.name)
                if change is not None:
                    change(root)
                rc.build_run(self.run_dir, plans)
                before = sorted(os.listdir(self.run_dir))

                done = self.report_main(root.root)

                self.assertEqual(done.returncode, report.EXIT_USAGE, done.stderr)
                self.assertEqual(sorted(os.listdir(self.run_dir)), before)
                self.assertIn(f"event=unmapped-driver drivers={EXTERNAL}", done.stderr)
                self.assertEqual(done.stdout, "")

    def test_a_refused_matrix_table_is_not_quoted_in_the_log(self) -> None:
        planted = "unlisted-column-name"
        cells = ("cells.tsv", report.EXIT_USAGE)
        for name, encoding, (table, code) in (("header", "utf-8", cells), ("not utf-8", "utf-16", cells),
                                              ("models header", "utf-8", ("models.tsv", report.EXIT_INCOMPLETE))):
            with self.subTest(name):
                self.fresh()
                root = BrokenRoot(self._tmp.name)
                path = os.path.join(root.root, "scripts", "wire_watch", table)
                with open(path, "w", encoding=encoding) as handle:
                    handle.write(planted + "\n")
                rc.build_run(self.run_dir, front_proxy_passing())

                done = self.report_main(root.root)

                self.assertEqual(done.returncode, code, done.stderr)
                self.assertNotIn(planted, done.stdout + done.stderr)
                self.assertNotIn("Traceback", done.stderr)

    def test_mapped_drivers_publish(self) -> None:
        rc.build_run(self.run_dir, front_proxy_passing())

        done = self.report_main(BrokenRoot(self._tmp.name).root)

        self.assertEqual(done.returncode, report.EXIT_COMPLETE, done.stderr)
        self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith(report.REPORT_PREFIX)],
                         [os.path.basename(done.stdout.strip())])


if __name__ == "__main__":
    unittest.main()
