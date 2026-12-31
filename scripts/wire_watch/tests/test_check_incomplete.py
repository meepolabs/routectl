"""A wire check that started and did not finish is a finding by itself and
removes coverage, whatever else the cell reports.

Finished, incomplete and budget checks are paired with no finding, a new one,
a standing one and a set-apart one, and with each driver exit, and read
through classify, both consumers of coverage (lane_verdict and compare) and
the rendered report. Runs come from report_cells: the real ledger writer and
evidence writer, and as_schema for a baseline an earlier writer left.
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
from test_set_apart import health_with, loss_row  # noqa: E402

import cells_record  # noqa: E402
import classify  # noqa: E402
import compare  # noqa: E402
import lane_verdict  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
import set_apart  # noqa: E402
from cells_record import Record  # noqa: E402
from classify import CellResult  # noqa: E402
from compare import BrokenCell, CellsDiff, Change  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

CLEAN = rc.recorded("clean-control")
LOSS_ROW = loss_row("response", "changed", "/content/1/name")
OTHER_ROW = loss_row("response", "missing", "/usage/inference_geo")
INCOMPLETE_SOURCE = "a wire check had no whole reply to compare"
BUDGET_SOURCE = "a wire check stopped at its size limit"
DETAIL = INCOMPLETE_SOURCE + ", so the cell is not covered"
# end of a check -> (its marker, its source)
UNFINISHED = {"incomplete": ("check-incomplete", INCOMPLETE_SOURCE), "budget": ("check-budget", BUDGET_SOURCE)}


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


# finding kind -> health; `loss` and `other` differ in the finding's key, and
# `apart` is `loss` with an overflow of its class beside it.
KINDS: Dict[str, str] = {
    "none": CLEAN,
    "loss": health_with([LOSS_ROW]),
    "other": health_with([OTHER_ROW]),
    "apart": health_with([LOSS_ROW], dropped=3),
}
REFUSED = (rc.error_line("anthropic", 403, PERMISSION_403),)


def plan(name: str, health: Optional[str], **kw: object) -> CellPlan:
    base = CellPlan(driver="pi-anthropic.sh", ingress="anthropic", lane="anthropic-api", model=name, health=health,
                    rig_rc=0)
    return replace(base, **kw)  # type: ignore[arg-type]


def _plans() -> List[CellPlan]:
    out = []
    for kind, health in KINDS.items():
        out += [plan(f"{kind}-finished", health), plan(f"{kind}-failed", health, driver_rc=1)]
        for end in UNFINISHED:
            cut = with_check(health, end)
            out += [plan(f"{kind}-{end}", cut), plan(f"{kind}-{end}-failed", cut, driver_rc=1)]
    loss, only = KINDS["loss"], [dict(json.loads(CLEAN)["data"]["wire_check"]["checks"][0], count=1)]
    out += [
        plan("loss-shape-refused", loss, rig_rc=1),
        plan("loss-shape-skipped", loss, rig_rc=None, rig_skipped=SKIPPED),
        plan("loss-check-loss", with_check(loss, "loss")), plan("none-check-loss", with_check(CLEAN, "loss")),
        plan("none-check-unknown", with_check(CLEAN, "skipped")),
        plan("none-counts", with_check(CLEAN, "incomplete"), disconnected=2, cancelled=1, not_sent=1),
        plan("none-refused", with_check(CLEAN, "incomplete"), errors=REFUSED),
        plan("none-stopped", with_check(CLEAN, "incomplete"), state=CellState.TIMEOUT, stopped_evidence=True,
             driver_rc=None),
        plan("none-unrun", CLEAN, state=CellState.NOT_RUN, reason="credential", detail="missing"),
    ]
    for end in UNFINISHED:
        def edit(data: dict, end: str = end) -> None:
            data["wire_check"]["checks"] = [dict(only[0], outcome=end)]

        out += [plan(f"only-{end}", rc.edited_health("clean-control", edit)),
                plan(f"loss-zero-{end}", with_check(loss, end, count=0)),
                plan(f"none-zero-{end}", with_check(CLEAN, end, count=0))]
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


def record(name: str, version: int = 3) -> Record:
    """The cell's record as the loader reads it from that schema, every cell
    under one id so any two can be compared."""
    header, *lines = _Run.get().text.splitlines(keepends=True)
    cell = _Run.get().results[name].entry.spec.id
    mine = next(line for line in lines if json.loads(line)["id"] == cell)
    loaded = cells_record.load(rc.as_schema(header + mine, version)).records[0]
    return replace(loaded, id=plan("cell", None).cell_id)


def compared(now: str, then: Record) -> CellsDiff:
    return compare.compare_cells([record(now)], [then], frozenset(), set_apart.classifier)


def covered(name: str) -> int:
    one = _Run.get().results[name]
    return lane_verdict.verdicts([one.entry.spec], [one], lane_verdict.no_baseline).lanes[0].covered


class ClassifyTests(unittest.TestCase):
    def test_an_unfinished_check_is_a_finding_by_itself_whatever_the_exit(self) -> None:
        for end, (marker, _) in UNFINISHED.items():
            for name in (f"none-{end}", f"none-{end}-failed", f"only-{end}"):
                with self.subTest(name):
                    got = _Run.get().results[name]

                    self.assertEqual((got.outcome, got.reason, got.findings, got.markers),
                                     (Outcome.FINDING, None, (), (marker,)))

    def test_an_unfinished_check_removes_no_finding(self) -> None:
        for kind in ("loss", "other", "apart"):
            finished = record(f"{kind}-finished")
            self.assertTrue(finished.findings)
            self.assertEqual(finished.markers, ())
            for end, (marker, _) in UNFINISHED.items():
                for name in (f"{kind}-{end}", f"{kind}-{end}-failed"):
                    with self.subTest(name):
                        self.assertEqual((record(name).findings, record(name).markers), (finished.findings, (marker,)))

    def test_every_other_check_row_keeps_its_outcome(self) -> None:
        rows: List[Tuple[str, Outcome, Optional[str]]] = [
            ("none-finished", Outcome.PASS, None), ("none-failed", Outcome.FAILED, "driver"),
            ("none-zero-incomplete", Outcome.PASS, None), ("none-zero-budget", Outcome.PASS, None),
            ("loss-zero-incomplete", Outcome.FINDING, None), ("loss-zero-budget", Outcome.FINDING, None),
            ("loss-check-loss", Outcome.FINDING, None), ("none-check-loss", Outcome.INCOMPLETE, "wire-check"),
            ("none-check-unknown", Outcome.INCOMPLETE, "wire-check"), ("none-refused", Outcome.FAILED, "permission"),
            ("none-stopped", Outcome.TIMEOUT, None), ("none-unrun", Outcome.NOT_RUN, "credential"),
        ]
        for name, outcome, reason in rows:
            with self.subTest(name):
                got = _Run.get().results[name]

                self.assertEqual((got.outcome, got.reason, got.markers), (outcome, reason, ()))


class CoverageTests(unittest.TestCase):
    def test_the_outcome_the_exit_and_the_uncovering_markers_decide(self) -> None:
        rows: List[Tuple[Outcome, Optional[int], Tuple[str, ...], bool]] = [
            (Outcome.PASS, 0, (), True), (Outcome.FINDING, 0, (), True), (Outcome.FINDING, 1, (), False),
            (Outcome.FINDING, None, (), False), (Outcome.INCOMPLETE, 0, (), False),
            (Outcome.FINDING, 0, ("check-incomplete",), False), (Outcome.FINDING, 0, ("check-budget",), False),
            (Outcome.FINDING, 0, ("request-error:network-error",), False),
            (Outcome.FINDING, 0, ("request-error:rate-limited", "verdicts-learned"), True),
        ]
        for outcome, driver_rc, markers, covers in rows:
            with self.subTest(outcome.value, driver_rc=driver_rc, markers=markers):
                self.assertIs(classify.covers(outcome, driver_rc, markers), covers)

    def test_the_lane_verdict_covers_no_cell_with_an_unfinished_check(self) -> None:
        for kind in KINDS:
            with self.subTest(kind):
                self.assertEqual([covered(f"{kind}-{end}") for end in ("finished", *UNFINISHED)], [1, 0, 0])

    def test_other_checks_and_the_shape_check_remove_no_coverage_from_a_finding(self) -> None:
        self.assertEqual(_Run.get().results["loss-shape-refused"].rig_rc, 1)
        self.assertEqual(_Run.get().results["loss-shape-skipped"].rig_skipped, SKIPPED)
        for name in ("loss-shape-refused", "loss-shape-skipped", "loss-check-loss", "loss-zero-incomplete",
                     "loss-zero-budget"):
            with self.subTest(name):
                self.assertEqual(covered(name), 1)
                self.assertEqual(compared(name, record("loss-finished")).newly_broken, ())

    def test_an_unfinished_check_is_lost_coverage_with_its_own_source(self) -> None:
        # (now, then, new items beside the check); the baseline covered the cell in every row.
        rows = [("none", "none-finished", 0), ("loss", "none-finished", 1), ("loss", "loss-finished", 0),
                ("apart", "apart-finished", 0)]
        for kind, then, new in rows:
            for end, (_, source) in UNFINISHED.items():
                with self.subTest(kind, then=then, end=end):
                    cut = compared(f"{kind}-{end}", record(then)).newly_broken
                    finished = compared(f"{kind}-finished", record(then)).newly_broken

                    self.assertEqual([(b.lost_coverage, len(b.new), b.change) for b in cut],
                                     [(source, new + 1, Change.REGRESSION)])
                    self.assertEqual([(b.lost_coverage, len(b.new)) for b in finished], [(None, new)] if new else [])

    def test_the_check_source_needs_a_good_exit_and_a_finding(self) -> None:
        rows = [("loss-incomplete-failed", compare.SOURCE_SESSION), ("none-budget-failed", compare.SOURCE_SESSION),
                ("none-check-loss", compare.SOURCE_RIG), ("none-refused", compare.SOURCE_UNKNOWN)]
        for name, source in rows:
            with self.subTest(name):
                broken = compared(name, record("none-finished")).newly_broken

                self.assertEqual([b.lost_coverage for b in broken], [source])


REG, UNKNOWN, NR = Change.REGRESSION, Change.UNKNOWN, Change.NOT_RECORDED
NC, FC = Change.NOT_COVERED, Change.FIRST_COVERAGE
SESSION = compare.SOURCE_SESSION
Shape = Tuple[Tuple[Tuple[str, Change], ...], Optional[str], Optional[str], Change]
INC, BUD = "check-incomplete", "check-budget"
# (baseline cell, schema, cell now, (new marker or "loss" with its label, lost
# coverage, not covered now, the cell's label), or None when not listed).
# The baseline's own finding is the one the cell now holds, unless it is `other`.
EARLIER: Tuple[Tuple[str, int, str, Optional[Shape]], ...] = (
    # A PASS of any schema had every check clean.
    *((("none-finished", v, "none-incomplete", (((INC, REG),), INCOMPLETE_SOURCE, None, REG))) for v in (1, 2, 3)),
    *((("none-finished", v, "none-budget", (((BUD, REG),), BUDGET_SOURCE, None, REG))) for v in (1, 2, 3)),
    *((("none-finished", v, "loss-finished", ((("loss", REG),), None, None, REG))) for v in (1, 2, 3)),
    # A schema 1 finding with exit 0: completion not known, except for
    # an item it could not record.
    ("loss-finished", 1, "loss-finished", None),
    ("loss-finished", 1, "loss-incomplete", (((INC, NR),), None, INCOMPLETE_SOURCE, UNKNOWN)),
    ("loss-incomplete", 1, "loss-incomplete", (((INC, NR),), None, INCOMPLETE_SOURCE, UNKNOWN)),
    ("loss-finished", 1, "loss-budget", (((BUD, NR),), None, BUDGET_SOURCE, UNKNOWN)),
    ("other-finished", 1, "loss-finished", ((("loss", UNKNOWN),), None, None, UNKNOWN)),
    ("other-finished", 1, "loss-budget", ((("loss", UNKNOWN), (BUD, NR)), None, BUDGET_SOURCE, UNKNOWN)),
    ("loss-finished", 1, "loss-failed", ((), None, SESSION, UNKNOWN)),
    # A schema 1 finding with exit 1 did not cover, and still could not say.
    ("loss-failed", 1, "loss-incomplete", (((INC, NR),), None, None, NR)),
    ("loss-failed", 1, "loss-budget", (((BUD, NR),), None, None, NR)),
    ("other-failed", 1, "loss-finished", ((("loss", FC),), None, None, FC)),
    ("other-failed", 1, "loss-budget", ((("loss", NC), (BUD, NR)), None, None, NC)),
    # A schema 2 finding says whether a check ended incomplete, not budget.
    ("loss-finished", 2, "loss-incomplete", (((INC, REG),), INCOMPLETE_SOURCE, None, REG)),
    ("loss-incomplete", 2, "loss-incomplete", None),
    ("loss-finished", 2, "loss-budget", (((BUD, NR),), None, BUDGET_SOURCE, NR)),
    ("other-finished", 2, "loss-budget", ((("loss", REG), (BUD, NR)), None, BUDGET_SOURCE, NR)),
    ("loss-finished", 2, "loss-budget-failed", (((BUD, NR),), SESSION, None, REG)),
    ("loss-finished", 2, "loss-failed", ((), SESSION, None, REG)),
    ("other-incomplete", 2, "loss-finished", ((("loss", FC),), None, None, FC)),
    # Schema 3 says both.
    ("loss-finished", 3, "loss-budget", (((BUD, REG),), BUDGET_SOURCE, None, REG)),
    ("loss-finished", 3, "loss-incomplete", (((INC, REG),), INCOMPLETE_SOURCE, None, REG)),
    ("loss-budget", 3, "loss-budget", None),
    ("loss-budget", 3, "loss-finished", None),
    ("other-budget", 3, "loss-budget", ((("loss", NC),), None, None, NC)),
)


def shape(broken: Sequence[BrokenCell]) -> Optional[Shape]:
    if not broken:
        return None
    b = broken[0]
    return (tuple((i.marker or "loss", i.change) for i in b.new),  # type: ignore[misc]
            b.lost_coverage, b.uncovered_now, b.change)


class EarlierBaselineTests(unittest.TestCase):
    def test_a_baseline_of_each_schema_against_an_unfinished_check_and_a_loss(self) -> None:
        for then, version, now, expected in EARLIER:
            with self.subTest(then=then, schema=version, now=now):
                self.assertEqual(shape(compared(now, record(then, version)).newly_broken), expected)

    def test_not_run_counts_known_coverage_and_counts_unknown_apart(self) -> None:
        rows = [("none-finished", 1, (1, 0)), ("loss-finished", 1, (0, 1)), ("loss-failed", 1, (0, 0)),
                ("loss-finished", 2, (1, 0)), ("loss-incomplete", 2, (0, 0)), ("loss-finished", 3, (1, 0)),
                ("loss-budget", 3, (0, 0))]
        for then, version, counts in rows:
            with self.subTest(then, schema=version):
                d = compared("none-unrun", record(then, version))

                self.assertEqual((len(d.not_run_now), d.not_run_unknown), counts)
                self.assertEqual(d.newly_broken, ())

    def test_an_unknown_baseline_finding_now_pass_is_newly_fixed(self) -> None:
        d = compared("none-finished", record("loss-finished", 1))

        self.assertEqual([f.was for f in d.newly_fixed], [Outcome.FINDING])


CUT = with_check(FINDING, "incomplete")
STANDING = {f"c{i}": {"health": FINDING} for i in (3, 4, 5, 6)}


def pi_cell(health: str) -> CellPlan:
    """The first planned pi cell on the anthropic-api lane."""
    return replace(rc.planned("pi-anthropic.sh", "anthropic-api")[0], health=health)


class RenderedTests(BaselineCase):
    def detail(self, text: str, one: CellPlan) -> str:
        return table_rows(text, "Cells")[mdtext.esc(one.cell_id)][-1]

    def downgrade(self, kept: str) -> None:
        path = os.path.join(kept, report.CELLS_JSONL)
        with open(path, encoding="ascii") as handle:
            text = handle.read()
        with open(path, "w", encoding="ascii") as handle:
            handle.write(rc.as_schema(text, 1))

    def test_the_detail_counts_the_clients_that_left(self) -> None:
        shown = table_rows(self.report_md(self.current([p for p in _plans() if p.model in (
            "none-counts", "none-budget", "none-finished")]), None), "Cells")

        details = {name: shown[mdtext.esc(plan(name, None).cell_id)][-1].replace("\\", "")
                   for name in ("none-counts", "none-budget", "none-finished")}
        self.assertEqual(details, {
            "none-counts": "requests: 1 answered (ok), 2 ended when the client disconnected, 1 cancelled, "
                           "1 not sent to a provider; " + DETAIL,
            "none-budget": "requests: 1 answered (ok), 0 ended when the client disconnected, 0 cancelled; "
                           + BUDGET_SOURCE + ", so the cell is not covered",
            "none-finished": "-",
        })

    def test_the_report_with_finished_and_with_incomplete_checks(self) -> None:
        apart = pi_cell(KINDS["apart"])
        kept = self.kept(full_run(front_proxy(**STANDING) + [apart]))
        now = front_proxy(**{**STANDING, "c4": {"health": CUT}, "c5": {"health": CUT, "driver_rc": 1},
                             "c7": {"health": CUT}})
        apart_cut = pi_cell(with_check(KINDS["apart"], "incomplete"))

        finished = self.report_md(self.current(full_run(front_proxy(**STANDING) + [apart])), kept)
        text = self.report_md(self.current(full_run(now + [apart_cut])), kept)

        self.assertEqual(table_rows(finished, "Lane verdict")[FP], ["no-new-findings", "18 of 18", "PASS 14, FINDING 4",
                                                                 "0", "4", "0"])
        self.assertNotIn(DETAIL, finished)
        self.assertEqual(table_rows(text, "Lane verdict")[FP], ["partial", "15 of 18", "PASS 13, FINDING 5",
                                                             "4", "4", "0"])
        self.assertEqual(self.harness_verdict(text, FRONT_PROXY), "partial")
        self.assertEqual((finished.count("Status: COMPLETE"), text.count("Status: COMPLETE")), (1, 1))
        self.assertIn("a COMPLETE run can hold a FINDING cell whose reply was cut off", text)
        self.assertEqual([DETAIL in self.detail(text, p) for p in (now[3], now[4], now[5], now[7], apart_cut)],
                         [False, True, True, True, True])
        self.assertIn("driver exit 1, so the session did not complete", self.detail(text, now[5]))
        self.assertEqual(ids_in(section(text, "## Standing findings"), now), [3, 4, 5, 6])
        self.assertIn(mdtext.esc(apart_cut.cell_id), section(text, "## Findings set apart"))
        broken = section(text, "### Newly broken cells")
        self.assertEqual(ids_in(broken, now), [4, 5, 7])
        lost = f"lost coverage, source {INCOMPLETE_SOURCE}; regression"
        self.assertIn(f"{mdtext.esc(now[4].cell_id)}: FINDING -> FINDING; 1 new; {lost}", broken)
        self.assertIn(f"{mdtext.esc(now[7].cell_id)}: PASS -> FINDING; 2 new; {lost}", broken)
        self.assertIn(f"{mdtext.esc(apart_cut.cell_id)}: FINDING -> FINDING; 1 new; {lost}", broken)
        self.assertNotIn(report.BASELINE_V1_LINE, text)
        self.assertNotIn(report.BASELINE_EARLIER_LINE, text)
        self.assertNotIn("left out", section(text, "### Gone cells"))

    def test_an_earlier_baseline_is_named_and_its_silence_is_no_regression(self) -> None:
        kept = self.kept(full_run(front_proxy(**STANDING)))
        self.downgrade(kept)
        now = front_proxy(
            c3={"health": FINDING}, c4={"health": CUT},
            c5={"health": rc.edited_health("request-leg-plant", rc.response_leg_finding)},
            c6={"state": CellState.NOT_RUN, "reason": "credential", "detail": "missing"},
        )

        text = self.report_md(self.current(full_run(now)), kept)

        header = text[:text.index("## Changes")].splitlines()
        self.assertIn(report.BASELINE_V1_LINE, header)
        self.assertIn(report.BASELINE_EARLIER_LINE, header)
        broken = section(text, "### Newly broken cells")
        self.assertEqual([line for line in broken.splitlines() if line.startswith("- ")], [
            f"- {mdtext.esc(now[4].cell_id)}: FINDING -> FINDING; 1 new (1 the baseline could not record "
            f"this); not covered now, source {INCOMPLETE_SOURCE} (baseline completion not known)",
            f"- {mdtext.esc(now[5].cell_id)}: FINDING -> FINDING; 1 new; baseline completion not known",
        ])
        self.assertEqual({(row[0], row[6][:6], row[7], row[-1]) for row in section_rows(text, "## New findings")}, {
            (mdtext.esc(now[4].cell_id), "-", compare.SOURCE_CHECK, Change.UNKNOWN.value),
            (mdtext.esc(now[4].cell_id), "marker", compare.SOURCE_CHECK, Change.NOT_RECORDED.value),
            (mdtext.esc(now[5].cell_id), "respon", "routectl: undeclared change", Change.UNKNOWN.value),
        })
        self.assertIn("Covered in the baseline, now NOT_RUN: 0 (left out: 1 now NOT_RUN whose baseline completion "
                      "is not known)", text.splitlines())


if __name__ == "__main__":
    unittest.main()
