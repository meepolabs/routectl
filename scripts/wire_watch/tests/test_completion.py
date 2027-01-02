"""Session completion, coverage and kept findings, checked apart.

The same finding is put on, and left off, a session that completed, failed,
left no exit, was stopped, was refused, arrived in the wrong format or never
ran. Evidence and coverage are asserted separately through both consumers of
coverage (lane_verdict and compare) and through the rendered report. Runs
come from report_cells: the real ledger writer and evidence writer.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_lane_verdict import front_proxy_passing  # noqa: E402
from test_report import GENERATED, PERMISSION_403  # noqa: E402
from test_report_baseline import FINDING, FP, BaselineCase, front_proxy, full_run, ids_in, section  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import cells_record  # noqa: E402
import compare  # noqa: E402
import decide_md  # noqa: E402
import lane_verdict  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402
from classify import CellResult  # noqa: E402
from compare import Change  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

CLEAN = rc.recorded("clean-control")
RESPONSE_LEG = rc.edited_health("request-leg-plant", rc.response_leg_finding)
UNCOUNTED = "## " + decide_md.UNCOUNTED_HEADING
LOSS_WHAT = "responses->openai-responses / request / changed / /input"
REFUSED_403 = (rc.error_line("anthropic", 403, PERMISSION_403),)

STOPPED = {"stopped_evidence": True, "driver_rc": None}
# name -> (what makes the session end that way, its outcome with and without
# the finding, whether it completed)
SESSIONS: Dict[str, Tuple[Dict[str, object], Outcome, Outcome, bool]] = {
    "completed": ({}, Outcome.FINDING, Outcome.PASS, True),
    "failed": ({"driver_rc": 1}, Outcome.FINDING, Outcome.FAILED, False),
    "no exit recorded": ({"driver_rc": None}, Outcome.FINDING, Outcome.FAILED, False),
    "timed out": ({"state": CellState.TIMEOUT, **STOPPED}, Outcome.TIMEOUT, Outcome.TIMEOUT, False),
    "timed out, daemon left": ({"rc": 9, "detail": "timeout"}, Outcome.TIMEOUT, Outcome.TIMEOUT, False),
    "interrupted": ({"state": CellState.INTERRUPTED, **STOPPED}, Outcome.INTERRUPTED, Outcome.INTERRUPTED, False),
    "size cap": ({"state": CellState.CAP_REACHED, "reason": "size", **STOPPED},
                 Outcome.CAP_REACHED, Outcome.CAP_REACHED, False),
    "refused": ({"errors": REFUSED_403}, Outcome.FAILED, Outcome.FAILED, False),
    "wrong format": ({"trace_ingress": "openai"}, Outcome.FAILED, Outcome.FAILED, False),
    "unrun": ({"state": CellState.NOT_RUN, "reason": "credential", "detail": "missing"},
              Outcome.NOT_RUN, Outcome.NOT_RUN, False),
}
COUNTED = ("completed", "failed", "no exit recorded")
KEPT_APART = ("timed out", "timed out, daemon left", "interrupted", "size cap", "refused", "wrong format")


class _Runs:
    """Two runs over the same cells, one session kind each: `finding` puts
    the finding on every one, `clean` on none. Built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    plans: Dict[str, CellPlan]
    built: Dict[str, report.Built]

    @classmethod
    def get(cls) -> "type[_Runs]":
        if not hasattr(cls, "built"):
            cls._tmp = tempfile.TemporaryDirectory()
            cells = dict(zip(SESSIONS, front_proxy_passing()))
            cls.plans = {name: replace(p, **SESSIONS[name][0]) for name, p in cells.items()}  # type: ignore[arg-type]
            cls.built = {side: cls._build(side, health) for side, health in (("finding", FINDING), ("clean", CLEAN))}
        return cls

    @classmethod
    def _build(cls, side: str, health: str) -> report.Built:
        run_dir = os.path.join(cls._tmp.name, side)
        rc.build_run(run_dir, [replace(p, health=health) for p in cls.plans.values()])
        return report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)


def tearDownModule() -> None:
    if hasattr(_Runs, "_tmp"):
        _Runs._tmp.cleanup()


def result(side: str, name: str) -> CellResult:
    runs = _Runs.get()
    return next(r for r in runs.built[side].results if r.entry.spec.id == runs.plans[name].cell_id)


def record(side: str, name: str) -> Record:
    """The cell's record as cells.jsonl holds it."""
    runs = _Runs.get()
    loaded = cells_record.load(runs.built[side].files[report.CELLS_JSONL]).records
    return next(r for r in loaded if r.id == runs.plans[name].cell_id)


def at(name: str, source: Record) -> Record:
    """`source` as the record of the cell `name` names."""
    return replace(source, id=_Runs.get().plans[name].cell_id)


class EvidenceTests(unittest.TestCase):
    def test_outcomes_do_not_depend_on_what_is_kept(self) -> None:
        for name, (_, found, clean, _) in SESSIONS.items():
            with self.subTest(name):
                self.assertEqual((result("finding", name).outcome, result("clean", name).outcome), (found, clean))

    def test_a_failed_session_keeps_its_finding(self) -> None:
        for name in COUNTED:
            with self.subTest(name):
                self.assertEqual([f.path for f in result("finding", name).findings], ["/input"])
                self.assertEqual([f.path for f in record("finding", name).findings], ["/input"])
                self.assertIsNone(result("finding", name).uncounted)
                self.assertEqual(record("clean", name).findings, ())

    def test_a_stopped_or_refused_session_keeps_its_finding_apart(self) -> None:
        for name in KEPT_APART:
            with self.subTest(name):
                kept, none = result("finding", name).uncounted, result("clean", name).uncounted
                assert kept is not None and none is not None

                self.assertEqual([f.path for f in kept.findings], ["/input"])
                self.assertEqual((kept.unreadable, none.unreadable), (None, None))
                self.assertEqual((none.findings, none.markers), ((), ()))
                self.assertEqual(result("finding", name).findings, ())
                self.assertEqual(record("finding", name), record("clean", name))

    def test_an_unrun_cell_keeps_nothing(self) -> None:
        self.assertIsNone(result("finding", "unrun").uncounted)


class CoverageTests(unittest.TestCase):
    def test_the_lane_verdict_covers_completed_sessions_only(self) -> None:
        for name, (_, _, _, completed) in SESSIONS.items():
            for side in ("finding", "clean"):
                with self.subTest(name, side=side):
                    one = result(side, name)
                    verdict = lane_verdict.verdicts([one.entry.spec], [one], lane_verdict.no_baseline).lanes[0]

                    self.assertEqual((verdict.covered, verdict.planned), (int(completed), 1))
                    self.assertEqual(verdict.outcomes, ((one.outcome.value, 1),))

    def test_a_missing_cell_is_planned_and_not_covered(self) -> None:
        spec = result("finding", "completed").entry.spec

        verdict = lane_verdict.verdicts([spec], [], lane_verdict.no_baseline).lanes[0]

        self.assertEqual((verdict.covered, verdict.planned, verdict.outcomes), (0, 1, ((lane_verdict.ABSENT, 1),)))

    def test_a_covered_cell_that_does_not_complete_now_is_lost_coverage(self) -> None:
        for name, (_, _, _, completed) in SESSIONS.items():
            for side in ("finding", "clean"):
                with self.subTest(name, side=side):
                    then, now = at(name, record(side, "completed")), record(side, name)

                    d = compare.compare_cells([now], [then], frozenset())

                    lost = [b for b in d.newly_broken if b.lost_coverage is not None]
                    self.assertEqual(len(lost), int(not completed and name != "unrun"))
                    self.assertEqual(len(d.not_run_now), int(name == "unrun"))
                    self.assertEqual([b.new for b in d.newly_broken], [()] * len(d.newly_broken))
                    if name in ("failed", "no exit recorded", "wrong format"):
                        source = (compare.SOURCE_SESSION if now.outcome is Outcome.FINDING
                                  else compare.SOURCE_HARNESS)
                        self.assertEqual([b.lost_coverage for b in lost], [source])

    def test_a_cell_not_covered_before_is_not_lost_coverage(self) -> None:
        for name in ("failed", "no exit recorded"):
            for now_name in ("failed", "timed out", "unrun"):
                with self.subTest(name, now=now_name):
                    then, now = at(now_name, record("finding", name)), record("finding", now_name)

                    d = compare.compare_cells([now], [then], frozenset())

                    self.assertEqual((d.newly_broken, d.not_run_now), ((), ()))


class ChangeLabelTests(unittest.TestCase):
    def test_the_label_comes_from_the_baseline(self) -> None:
        done, failed = record("finding", "completed"), at("completed", record("finding", "failed"))
        clean = record("clean", "completed")
        rows: List[Tuple[str, Record, Optional[List[Record]], Change]] = [
            ("baseline passed", done, [clean], Change.REGRESSION),
            ("baseline passed, session fails now", failed, [clean], Change.REGRESSION),
            ("baseline driver failed", done, [at("completed", record("clean", "failed"))], Change.FIRST_COVERAGE),
            ("baseline unrun", done, [at("completed", record("clean", "unrun"))], Change.FIRST_COVERAGE),
            ("baseline refused with exit 0", done, [at("completed", record("finding", "refused"))],
             Change.FIRST_COVERAGE),
            ("cell not in the baseline", done, [], Change.FIRST_COVERAGE),
            ("neither completed", failed, [at("completed", record("clean", "failed"))], Change.NOT_COVERED),
            ("no baseline", done, None, Change.NO_BASELINE),
        ]
        for name, now, then, change in rows:
            with self.subTest(name):
                broken = compare.compare_cells([now], then, frozenset()).newly_broken

                self.assertEqual([(b.change, len(b.new)) for b in broken], [(change, 1)])

    def test_a_changed_model_has_no_baseline(self) -> None:
        now, then = record("finding", "completed"), record("clean", "completed")

        broken = compare.compare_cells([now], [then], frozenset({compare.cell_model(now.id)})).newly_broken

        self.assertEqual([b.change for b in broken], [Change.NO_BASELINE])


def section_rows(text: str, heading: str) -> List[List[str]]:
    rows = [line for line in section(text, heading).splitlines() if line.startswith("| ")]
    return [row[2:-2].split(" | ") for row in rows[2:]]


class RenderedTests(BaselineCase):
    def test_a_failed_session_with_a_standing_finding_leaves_the_row_uncovered(self) -> None:
        kept = self.kept(full_run(front_proxy(c4={"health": FINDING})))
        now = front_proxy(c4={"health": FINDING, "driver_rc": 1})

        text = self.report_md(self.current(full_run(now)), kept)

        self.assertEqual(table_rows(text, "Lane verdict")[FP], ["partial", "17 of 18", "PASS 17, FINDING 1",
                                                             "0", "1", "0"])
        self.assertEqual(self.harness_verdict(text, "anthropic-api.front-proxy"), "partial")
        self.assertEqual(ids_in(section(text, "## Standing findings"), now), [4])
        self.assertEqual(ids_in(section(text, "### Newly broken cells"), now), [4])
        self.assertIn("FINDING -> FINDING; lost coverage, source session did not complete; regression",
                      section(text, "### Newly broken cells"))
        self.assertIn("driver exit 1, so the session did not complete and the cell is not covered",
                      table_rows(text, "Cells")[mdtext.esc(now[4].cell_id)][-1])

    def test_a_cell_with_lost_coverage_and_a_new_finding_shows_both(self) -> None:
        now = front_proxy(c4={"health": FINDING, "driver_rc": 1})

        text = self.report_md(self.current(full_run(now)), self.kept(full_run(front_proxy(c4={"health": CLEAN}))))

        cell = mdtext.esc(now[4].cell_id)
        self.assertIn(f"- {cell}: PASS -> FINDING; 1 new; lost coverage, source session did not complete; regression",
                      section(text, "### Newly broken cells").splitlines())
        self.assertEqual([(row[0], row[6], row[7], row[-1]) for row in section_rows(text, "## New findings")], [
            (cell, "-", "session did not complete", "regression"),
            (cell, LOSS_WHAT, "routectl: undeclared change", "regression"),
        ])

    def test_new_finding_rows_carry_their_label(self) -> None:
        then = front_proxy(c1={"health": CLEAN, "driver_rc": 1}, c2={"health": FINDING, "driver_rc": 1})
        now = front_proxy(c0={"health": FINDING}, c1={"health": FINDING}, c2={"health": RESPONSE_LEG, "driver_rc": 1})
        run_dir = self.current(full_run(now))

        compared = section_rows(self.report_md(run_dir, self.kept(full_run(then))), "## New findings")
        alone = section_rows(self.report_md(run_dir, None), "## New findings")

        self.assertEqual({row[0]: row[-1] for row in compared},
                         {mdtext.esc(now[0].cell_id): "regression", mdtext.esc(now[1].cell_id): "first coverage",
                          mdtext.esc(now[2].cell_id): "not covered in the baseline or now"})
        self.assertEqual([row[-1] for row in alone], ["no baseline to compare with"] * 3)

    def test_an_earlier_reports_records_load_and_derive_coverage(self) -> None:
        plans = front_proxy(c4={"health": FINDING}, c5={"health": FINDING, "driver_rc": 1})
        kept = self.kept(full_run(plans))
        path = os.path.join(kept, report.CELLS_JSONL)
        with open(path, encoding="ascii") as handle:
            docs = [json.loads(line) for line in rc.as_schema(handle.read(), 2).splitlines()]
        for doc in docs[1:]:
            if doc["outcome"] == "FINDING":
                doc["markers"] = ["check-loss"]
        with open(path, "w", encoding="ascii") as handle:
            handle.write(report.jsonl_lines(docs))
        now = front_proxy(c4={"health": FINDING, "driver_rc": 1}, c5={"health": FINDING, "driver_rc": 1})

        text = self.report_md(self.current(full_run(now)), kept)

        self.assertEqual(ids_in(section(text, "### Newly broken cells"), now), [4])
        self.assertEqual(ids_in(section(text, "## Standing findings"), now), [4, 5])


class UncountedSectionTests(unittest.TestCase):
    def text(self, side: str) -> str:
        return _Runs.get().built[side].files[report.REPORT_MD]

    def test_one_row_per_kept_finding_with_the_cells_outcome(self) -> None:
        plans = _Runs.get().plans

        rows = section_rows(self.text("finding"), UNCOUNTED)

        self.assertEqual({row[0]: (row[5].split("(")[0], row[6]) for row in rows},
                         {mdtext.esc(plans[n].cell_id): (SESSIONS[n][1].value, LOSS_WHAT) for n in KEPT_APART})
        self.assertEqual(len(rows), len(KEPT_APART))
        self.assertEqual(section_rows(self.text("clean"), UNCOUNTED), [])
        self.assertIn(decide_md.NONE_LISTED, section(self.text("clean"), UNCOUNTED).splitlines())

    def test_kept_findings_never_enter_the_counts(self) -> None:
        new = {row[0] for row in section_rows(self.text("finding"), "## New findings")}

        self.assertEqual(new, {mdtext.esc(_Runs.get().plans[n].cell_id) for n in COUNTED})
        self.assertEqual(table_rows(self.text("finding"), "Lane verdict")[FP][1::2],
                         ["1 of 18", str(len(COUNTED)), "0"])

    def test_the_run_status_does_not_depend_on_kept_findings(self) -> None:
        def status(side: str) -> str:
            text = self.text(side)
            return text[text.index("Status: "):text.index("Cells: ")]

        self.assertIn("Status: INCOMPLETE", status("finding"))
        self.assertEqual(status("finding"), status("clean"))


class UnreadableAndRawTextTests(BaselineCase):
    def build(self, plans: List[CellPlan]) -> report.Built:
        run_dir = self.current(plans)
        return report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

    def test_a_started_cell_with_unreadable_evidence_says_so(self) -> None:
        stopped = {"state": CellState.TIMEOUT}
        plans = front_proxy(
            c0={**stopped, "health": None}, c1={**stopped, **STOPPED, "health_status": "http 500"},
            c2={"state": CellState.CAP_REACHED, "reason": "deadline"},
            c3={"state": CellState.INTERRUPTED, "detail": "unstarted"},
            c4={"health_status": "http 500"},
        )[:5]

        rows = section_rows(self.build(plans).files[report.REPORT_MD], UNCOUNTED)

        self.assertEqual([(row[0], row[6]) for row in rows], [
            (mdtext.esc(plans[0].cell_id), "evidence cannot be read: no-evidence"),
            (mdtext.esc(plans[1].cell_id), "evidence cannot be read: artifact-missing"),
        ])

    def test_kept_text_is_escaped_and_reaches_the_scrub_check(self) -> None:
        path = "/tools/0/input_schema/$defs/*/$ref"

        def edit(data: dict) -> None:
            data["wire_check"]["loss_findings"][0]["path"] = path

        health = rc.edited_health("request-leg-plant", edit)
        plan = front_proxy(c0={"state": CellState.TIMEOUT, "health": health, **STOPPED})[0]

        built = self.build([plan])

        shown = section(built.files[report.REPORT_MD], UNCOUNTED)
        self.assertIn(mdtext.esc(path), shown)
        self.assertNotIn(path, shown)
        self.assertIn(path, built.raw_texts)
        self.assertIn("responses->openai-responses", built.raw_texts)

    def test_a_marker_is_kept_like_a_finding(self) -> None:
        plan = front_proxy(c0={"errors": REFUSED_403, "unlocalized": 2})[0]

        rows = section_rows(self.build([plan]).files[report.REPORT_MD], UNCOUNTED)

        self.assertEqual([(row[5], row[6]) for row in rows], [("FAILED(permission)", "marker parser-unlocalized")])


if __name__ == "__main__":
    unittest.main()
