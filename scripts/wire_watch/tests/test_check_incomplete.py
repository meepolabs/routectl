"""A wire check that ended incomplete removes coverage, whatever else the
cell reports.

Finished and incomplete checks are paired with no finding, a new one, a
standing one and a set-apart one, and read through classify, both consumers
of coverage (lane_verdict and compare) and the rendered report. Runs come
from report_cells: the real ledger writer and evidence writer. Baselines of
the earlier cells.jsonl schema are this writer's text with the one key and
the schema string taken back; test_cells_record holds that layout to a file
the earlier writer wrote.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Dict, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_completion import section_rows  # noqa: E402
from test_lane_verdict import FRONT_PROXY  # noqa: E402
from test_report import GENERATED, PERMISSION_403  # noqa: E402
from test_report_baseline import FINDING, FP, BaselineCase, front_proxy, full_run, ids_in, section  # noqa: E402
from test_report_rig_refused import SKIPPED  # noqa: E402
from test_report_use import table_rows  # noqa: E402
from test_set_apart import health_with, recorded_rows, tool_rows  # noqa: E402

import cells_record  # noqa: E402
import classify  # noqa: E402
import compare  # noqa: E402
import lane_verdict  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402
from classify import CellResult  # noqa: E402
from compare import BrokenCell, CellsDiff, Change  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

CLEAN = rc.recorded("clean-control")
RESPONSE_ROWS = [r for r in recorded_rows() if r["leg"] == "response"]
DETAIL = "a wire check ended incomplete, so the cell is not covered"


def with_check(health: str, outcome: str, count: int = 1) -> str:
    """`health` with its clean check counted five times and one more check
    row that ended `outcome`."""
    doc = json.loads(health)
    checks = doc["data"]["wire_check"]["checks"]
    for row in checks:
        if row["outcome"] == "clean":
            row["count"] = 5
    kept = [row for row in checks if row["outcome"] != outcome]
    doc["data"]["wire_check"]["checks"] = kept + [dict(checks[0], outcome=outcome, count=count)]
    return json.dumps(doc)


# finding kind -> health; `loss` and `other` differ in the finding's key.
KINDS: Dict[str, str] = {
    "none": CLEAN,
    "loss": health_with(RESPONSE_ROWS[:1]),
    "other": health_with(RESPONSE_ROWS[1:2]),
    "apart": health_with(tool_rows()),
}
REFUSED = (rc.error_line("anthropic", 403, PERMISSION_403),)


def plan(name: str, health: Optional[str], **kw: object) -> CellPlan:
    base = CellPlan(driver="pi-anthropic.sh", ingress="anthropic", lane="anthropic-api", model=name, health=health,
                    rig_rc=0)
    return replace(base, **kw)  # type: ignore[arg-type]


def _plans() -> List[CellPlan]:
    out = []
    for kind, health in KINDS.items():
        cut = with_check(health, "incomplete")
        out += [plan(f"{kind}-finished", health), plan(f"{kind}-cut", cut),
                plan(f"{kind}-failed", health, driver_rc=1), plan(f"{kind}-cut-failed", cut, driver_rc=1)]
    loss = KINDS["loss"]
    out += [
        plan("loss-shape-refused", loss, rig_rc=1),
        plan("loss-shape-skipped", loss, rig_rc=None, rig_skipped=SKIPPED),
        plan("loss-check-loss", with_check(loss, "loss")),
        plan("loss-check-budget", with_check(loss, "budget")),
        plan("loss-zero-count", with_check(loss, "incomplete", count=0)),
        plan("none-check-loss", with_check(CLEAN, "loss")),
        plan("none-check-budget", with_check(CLEAN, "budget")),
        plan("none-refused", with_check(CLEAN, "incomplete"), errors=REFUSED),
        plan("none-unreadable", CLEAN, health_status="http 500"),
        plan("none-stopped", with_check(CLEAN, "incomplete"), state=CellState.TIMEOUT, stopped_evidence=True,
             driver_rc=None),
        plan("none-unrun", CLEAN, state=CellState.NOT_RUN, reason="credential", detail="missing"),
    ]
    return out


class _Run:
    """One run holding every cell these tests read. Built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    results: Dict[str, CellResult]
    text: str

    @classmethod
    def get(cls) -> "type[_Run]":
        if not hasattr(cls, "results"):
            cls._tmp = tempfile.TemporaryDirectory()
            run_dir = os.path.join(cls._tmp.name, "run")
            rc.build_run(run_dir, _plans())
            built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
            cls.text = built.files[report.CELLS_JSONL]
            cls.results = {r.entry.spec.model: r for r in built.results}
        return cls


def tearDownModule() -> None:
    if hasattr(_Run, "_tmp"):
        _Run._tmp.cleanup()


def as_v1(text: str) -> str:
    docs = [json.loads(line) for line in text.splitlines()]
    docs[0]["schema"] = cells_record.SCHEMA_V1
    for doc in docs[1:]:
        del doc["check_incomplete"]
    return report.jsonl_lines(docs)


def record(name: str, v1: bool = False) -> Record:
    """The cell's record as the loader reads it, every cell under one id so
    any two can be compared."""
    text = _Run.get().text
    loaded = cells_record.load(as_v1(text) if v1 else text).records
    cell = _Run.get().results[name].entry.spec.id
    one = next(r for r in loaded if r.id == cell)
    return replace(one, id=plan("cell", None).cell_id)


def compared(now: str, then: Record) -> CellsDiff:
    return compare.compare_cells([record(now)], [then], frozenset(), report.set_apart_rule(rc.PATHS))


def covered(name: str) -> int:
    one = _Run.get().results[name]
    return lane_verdict.verdicts([one.entry.spec], [one], lane_verdict.no_baseline).lanes[0].covered


class ClassifyTests(unittest.TestCase):
    def test_the_fact_is_kept_beside_an_unchanged_outcome(self) -> None:
        rows: List[Tuple[str, Outcome, Optional[bool]]] = [
            ("none-finished", Outcome.PASS, False), ("none-cut", Outcome.INCOMPLETE, True),
            ("loss-finished", Outcome.FINDING, False), ("loss-cut", Outcome.FINDING, True),
            ("apart-finished", Outcome.FINDING, False), ("apart-cut", Outcome.FINDING, True),
            ("loss-cut-failed", Outcome.FINDING, True), ("loss-check-loss", Outcome.FINDING, False),
            ("loss-check-budget", Outcome.FINDING, False), ("loss-zero-count", Outcome.FINDING, False),
            ("none-refused", Outcome.FAILED, True), ("none-unreadable", Outcome.INCOMPLETE, None),
            ("none-stopped", Outcome.TIMEOUT, None), ("none-unrun", Outcome.NOT_RUN, None),
        ]
        for name, outcome, fact in rows:
            with self.subTest(name):
                got = _Run.get().results[name]

                self.assertEqual((got.outcome, got.check_incomplete), (outcome, fact))
                self.assertIs(record(name).check_incomplete, fact)

    def test_an_incomplete_check_removes_no_finding(self) -> None:
        for kind in ("loss", "other", "apart"):
            with self.subTest(kind):
                finished, cut = record(f"{kind}-finished"), record(f"{kind}-cut")

                self.assertTrue(finished.findings)
                self.assertEqual(cut.findings, finished.findings)


class CoverageTests(unittest.TestCase):
    def test_a_cell_covers_only_when_it_is_known_that_no_check_ended_incomplete(self) -> None:
        # (outcome, driver exit, check_incomplete, covers, coverage unknown)
        rows = [
            (Outcome.FINDING, 0, False, True, False), (Outcome.FINDING, 0, True, False, False),
            (Outcome.FINDING, 0, None, False, True), (Outcome.PASS, 0, None, False, True),
            (Outcome.FINDING, 1, None, False, False), (Outcome.FINDING, None, None, False, False),
            (Outcome.INCOMPLETE, 0, None, False, False),
        ]
        for outcome, driver_rc, fact, covers, unknown in rows:
            with self.subTest(outcome.value, driver_rc=driver_rc, check_incomplete=fact):
                self.assertIs(classify.covers(outcome, driver_rc, fact), covers)
                self.assertIs(classify.coverage_unknown(outcome, driver_rc, fact), unknown)

    def test_the_lane_verdict_covers_no_cell_with_an_incomplete_check(self) -> None:
        for kind in KINDS:
            with self.subTest(kind):
                self.assertEqual((covered(f"{kind}-finished"), covered(f"{kind}-cut")), (1, 0))

    def test_other_checks_and_the_shape_check_remove_no_coverage_from_a_finding(self) -> None:
        self.assertEqual(_Run.get().results["loss-shape-refused"].rig_rc, 1)
        self.assertEqual(_Run.get().results["loss-shape-skipped"].rig_skipped, SKIPPED)
        for name in ("loss-shape-refused", "loss-shape-skipped", "loss-check-loss", "loss-check-budget",
                     "loss-zero-count"):
            with self.subTest(name):
                self.assertEqual(covered(name), 1)
                self.assertEqual(compared(name, record("loss-finished")).newly_broken, ())

    def test_a_budget_check_with_no_finding_is_incomplete_and_not_covered(self) -> None:
        got = _Run.get().results["none-check-budget"]

        self.assertEqual((got.outcome, got.reason, got.check_incomplete), (Outcome.INCOMPLETE, "wire-check", False))
        self.assertEqual(covered("none-check-budget"), 0)

    def test_an_incomplete_check_is_lost_coverage_with_its_own_source(self) -> None:
        # (now, then, new items); the baseline covered the cell in every row.
        rows = [("none", "none-finished", 0), ("loss", "none-finished", 1), ("loss", "loss-finished", 0),
                ("apart", "apart-finished", 0)]
        for kind, then, new in rows:
            with self.subTest(kind, then=then):
                cut = compared(f"{kind}-cut", record(then)).newly_broken
                finished = compared(f"{kind}-finished", record(then)).newly_broken

                self.assertEqual([(b.lost_coverage, len(b.new), b.change) for b in cut],
                                 [("a wire check did not finish", new, Change.REGRESSION)])
                self.assertEqual([(b.lost_coverage, len(b.new)) for b in finished], [(None, new)] if new else [])

    def test_the_check_source_needs_an_incomplete_check_and_a_good_exit(self) -> None:
        rows = [("loss-cut-failed", compare.SOURCE_SESSION), ("none-cut-failed", compare.SOURCE_HARNESS),
                ("none-check-loss", compare.SOURCE_RIG), ("none-refused", compare.SOURCE_UNKNOWN)]
        for name, source in rows:
            with self.subTest(name):
                broken = compared(name, record("none-finished")).newly_broken

                self.assertEqual([b.lost_coverage for b in broken], [source])


COVERED, NOT_COVERED, NOT_KNOWN = "covered", "not covered", "not known"
# (name, baseline cell without its finding kind, earlier schema, its coverage)
BASELINES: Tuple[Tuple[str, str, bool, str], ...] = (
    ("v1 finding, exit 0", "finished", True, NOT_KNOWN),
    ("v1 finding, exit 0, check incomplete", "cut", True, NOT_KNOWN),
    ("v1 finding, exit 1", "failed", True, NOT_COVERED),
    ("v2 finding, finished", "finished", False, COVERED),
    ("v2 finding, incomplete", "cut", False, NOT_COVERED),
)
# (cell now, the source when it is not covered)
NOWS: Tuple[Tuple[str, Optional[str]], ...] = (
    ("finished", None), ("cut", compare.SOURCE_CHECK), ("failed", compare.SOURCE_SESSION),
)


def expected(coverage: str, source: Optional[str], new: int) -> List[Tuple[object, ...]]:
    """(new items, lost coverage, not covered now, label) of the one broken
    cell, or nothing when the cell is not listed."""
    if coverage == COVERED:
        return [(new, source, None, Change.REGRESSION)] if new or source else []
    if coverage == NOT_KNOWN:
        return [(new, None, source, Change.UNKNOWN)] if new or source else []
    return [(new, None, None, Change.NOT_COVERED if source else Change.FIRST_COVERAGE)] if new else []


def shape(broken: Sequence[BrokenCell]) -> List[Tuple[object, ...]]:
    return [(len(b.new), b.lost_coverage, b.uncovered_now, b.change) for b in broken]


class BaselineCoverageTests(unittest.TestCase):
    def test_a_finding_baseline_against_each_end_now(self) -> None:
        for name, then, v1, coverage in BASELINES:
            for end, source in NOWS:
                for kind, new in (("loss", 0), ("other", 1)):
                    with self.subTest(name, now=end, new=new):
                        d = compared(f"loss-{end}", record(f"{kind}-{then}", v1))

                        self.assertEqual(shape(d.newly_broken), expected(coverage, source, new))
                        self.assertEqual(len(d.cells[0].standing), 1 - new)

    def test_a_pass_baseline_is_covered_under_both_schemas(self) -> None:
        for v1 in (True, False):
            for end, source in NOWS:
                with self.subTest(v1=v1, now=end):
                    d = compared(f"loss-{end}", record("none-finished", v1))

                    self.assertEqual(shape(d.newly_broken), expected(COVERED, source, 1))

    def test_not_run_counts_known_coverage_and_counts_unknown_apart(self) -> None:
        rows = [("none-finished", True, (1, 0)), ("loss-finished", True, (0, 1)), ("loss-failed", True, (0, 0)),
                ("loss-finished", False, (1, 0)), ("loss-cut", False, (0, 0))]
        for then, v1, counts in rows:
            with self.subTest(then, v1=v1):
                d = compared("none-unrun", record(then, v1))

                self.assertEqual((d.not_run_now, d.not_run_unknown), counts)
                self.assertEqual(d.newly_broken, ())

    def test_an_unknown_baseline_finding_now_pass_is_newly_fixed(self) -> None:
        d = compared("none-finished", record("loss-finished", True))

        self.assertEqual([f.was for f in d.newly_fixed], [Outcome.FINDING])


CUT = with_check(FINDING, "incomplete")
STANDING = {f"c{i}": {"health": FINDING} for i in (3, 4, 5, 6)}


def pi_cell(health: str) -> CellPlan:
    """The first planned pi cell on the lane whose egress sorts tools."""
    return replace(rc.planned("pi-anthropic.sh", "anthropic-api")[0], health=health)


class RenderedTests(BaselineCase):
    def detail(self, text: str, one: CellPlan) -> str:
        return table_rows(text, "Cells")[mdtext.esc(one.cell_id)][-1]

    def downgrade(self, kept: str) -> None:
        path = os.path.join(kept, report.CELLS_JSONL)
        with open(path, encoding="ascii") as handle:
            text = handle.read()
        with open(path, "w", encoding="ascii") as handle:
            handle.write(as_v1(text))

    def test_the_report_with_finished_and_with_incomplete_checks(self) -> None:
        apart = pi_cell(KINDS["apart"])
        kept = self.kept(full_run(front_proxy(**STANDING) + [apart]))
        now = front_proxy(**{**STANDING, "c4": {"health": CUT}, "c5": {"health": CUT, "driver_rc": 1},
                             "c7": {"health": CUT}})
        apart_cut = pi_cell(with_check(KINDS["apart"], "incomplete"))

        finished = self.report_md(self.current(full_run(front_proxy(**STANDING) + [apart])), kept)
        text = self.report_md(self.current(full_run(now + [apart_cut])), kept)

        self.assertEqual(table_rows(finished, "Lane verdict")[FP], ["clean", "18 of 18", "PASS 14, FINDING 4", "0"])
        self.assertNotIn(DETAIL, finished)
        self.assertEqual(table_rows(text, "Lane verdict")[FP], ["partial", "15 of 18", "PASS 13, FINDING 5", "1"])
        self.assertEqual(self.harness_verdict(text, FRONT_PROXY), "partial")
        self.assertEqual((finished.count("Status: COMPLETE"), text.count("Status: COMPLETE")), (1, 1))
        self.assertIn("a COMPLETE run can hold a FINDING cell whose wire check ended incomplete", text)
        self.assertEqual([DETAIL in self.detail(text, p) for p in (now[3], now[4], now[5], now[7], apart_cut)],
                         [False, True, True, True, True])
        self.assertIn("driver exit 1, so the session did not complete", self.detail(text, now[5]))
        self.assertEqual(ids_in(section(text, "## Standing findings"), now), [3, 4, 5, 6])
        self.assertIn(mdtext.esc(apart_cut.cell_id), section(text, "## Findings set apart"))
        broken = section(text, "### Newly broken cells")
        self.assertEqual(ids_in(broken, now), [4, 5, 7])
        lost = "lost coverage, source a wire check did not finish; regression"
        self.assertIn(f"{mdtext.esc(now[4].cell_id)}: FINDING -> FINDING; {lost}", broken)
        self.assertIn(f"{mdtext.esc(now[7].cell_id)}: PASS -> FINDING; 1 new; {lost}", broken)
        self.assertIn(f"{mdtext.esc(apart_cut.cell_id)}: FINDING -> FINDING; {lost}", broken)
        self.assertNotIn(report.BASELINE_V1_LINE, text)
        self.assertNotIn("left out", section(text, "### Gone cells"))

    def test_an_earlier_baseline_is_named_and_never_makes_a_regression(self) -> None:
        kept = self.kept(full_run(front_proxy(**STANDING)))
        self.downgrade(kept)
        now = front_proxy(
            c3={"health": FINDING}, c4={"health": CUT},
            c5={"health": rc.edited_health("request-leg-plant", rc.response_leg_finding)},
            c6={"state": CellState.NOT_RUN, "reason": "credential", "detail": "missing"},
        )

        text = self.report_md(self.current(full_run(now)), kept)

        self.assertIn(report.BASELINE_V1_LINE, text[:text.index("## Changes")].splitlines())
        broken = section(text, "### Newly broken cells")
        self.assertEqual([line for line in broken.splitlines() if line.startswith("- ")], [
            f"- {mdtext.esc(now[4].cell_id)}: FINDING -> FINDING; not covered now, source a wire check did not "
            "finish; baseline completion not known",
            f"- {mdtext.esc(now[5].cell_id)}: FINDING -> FINDING; 1 new; baseline completion not known",
        ])
        self.assertEqual({(row[0], row[7], row[-1]) for row in section_rows(text, "## New findings")}, {
            (mdtext.esc(now[4].cell_id), compare.SOURCE_CHECK, Change.UNKNOWN.value),
            (mdtext.esc(now[5].cell_id), "routectl: undeclared change", Change.UNKNOWN.value),
        })
        self.assertIn("Covered in the baseline, now NOT_RUN: 0 (left out: 1 now NOT_RUN whose baseline completion "
                      "is not known)", text.splitlines())


if __name__ == "__main__":
    unittest.main()
