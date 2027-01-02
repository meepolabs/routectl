"""report.py: the run identity header and the "Use per lane" table.

Run dirs come from report_cells (the real ledger writer); the paid table is
a paid_lanes.tsv in a temp root beside a byte copy of the committed
cells.tsv, read the way report.py reads it from --root.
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
from report_cells import CellPlan, plant  # noqa: E402
from test_report import GENERATED, RunCase  # noqa: E402

import lane_use  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from ledger import CellState, Tokens  # noqa: E402

PAID_LANE = "anthropic-api"
FREE_LANE = "openai-responses"
OTHER_FREE_LANE = "bedrock-converse"


def table_rows(text: str, heading: str) -> Dict[str, List[str]]:
    """{first column: cells} for the table under `## <heading>`."""
    lines = text.splitlines()
    start = lines.index(f"## {heading}")
    rows: Dict[str, List[str]] = {}
    seen_rule = False
    for line in lines[start + 1:]:
        if line.startswith("## "):
            break
        if not line.startswith("| "):
            continue
        cells = [c.strip() for c in line.strip("|").split(" | ")]
        if cells[0] == "---":
            seen_rule = True
            continue
        if seen_rule:
            rows[cells[0]] = cells[1:]
    return rows


def cell(lane: str, model: str, **kw: object) -> CellPlan:
    base = CellPlan(driver="claude-code-print.sh", ingress="anthropic", lane=lane, model=model,
                    health=rc.recorded("clean-control"))
    return replace(base, **kw)


def toks(i: int, o: int, r: int, c: int, n: int) -> Tokens:
    return Tokens(input_tokens=i, output_tokens=o, reasoning_tokens=r, cache_read_billed=c, requests=n)


class IdentityHeaderTests(RunCase):
    def header(self, built: report.Built) -> List[str]:
        text = built.files[report.REPORT_MD]
        return text[: text.index("Cells: ")].splitlines()

    def test_the_header_carries_commit_hash_and_seat_label(self) -> None:
        labelled = replace(rc.IDENTITY, seat_label="seat-b")
        cases = [("default seat", rc.IDENTITY, "default"), ("named seat", labelled, "seat-b")]
        for name, identity, label in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plant("clean-control")], identity=identity)

                header = self.header(built)
                self.assertTrue(built.complete)
                self.assertIn(f"Commit: {identity.commit}", header)
                self.assertIn(f"Binary sha256: {identity.binary_sha256}", header)
                self.assertIn(f"Seat label: {label}", header)

    def test_a_label_reaches_the_header_through_the_escaper(self) -> None:
        identity = replace(rc.IDENTITY, seat_label="seat.b")
        built = self.build([plant("clean-control")], identity=identity)

        self.assertIn(r"Seat label: seat\x2eb", self.header(built))

    def test_a_null_identity_publishes_incomplete_with_its_reason(self) -> None:
        built = self.build([plant("clean-control")], identity=None)

        self.assertFalse(built.complete)
        self.assertIn("- `run.json` refused: identity is null, so nothing records which binary ran",
                      self.header(built))
        self.assertFalse(any(line.startswith("Commit: ") for line in self.header(built)))

    def test_a_schema_1_run_json_publishes_incomplete_with_its_reason(self) -> None:
        shutil.copyfile(os.path.join(rc.TESTDATA, "run-schema1.json"), os.path.join(self.run_dir, "run.json"))

        built = report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

        self.assertFalse(built.complete)
        self.assertIn("- `run.json` refused: schema 1 records no identity (commit, binary sha256)",
                      self.header(built))


    def test_a_schema_2_run_json_renders_with_its_recorded_facts(self) -> None:
        shutil.copyfile(os.path.join(rc.TESTDATA, "run-schema2.json"), os.path.join(self.run_dir, "run.json"))

        built = report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

        text = built.files[report.REPORT_MD]
        self.assertNotIn("`run.json` refused", text)
        self.assertIn("Commit: 0123456789abcdef0123456789abcdef01234567", self.header(built))
        self.assertIn("Cell time limit: 600 s", self.header(built))
        self.assertEqual(len(built.results), 3)
        self.assertEqual(table_rows(text, "Use per lane")["openai-responses"][3], "2")


class PaidRoot:
    """A temp root: byte copies of cells.tsv, models.tsv,
    model_sources.tsv and paid_lanes.tsv, the real drivers dir, and
    `paid_rows` appended to the paid table. The committed paid rows stay,
    because the lane weld holds a lane without one to free models."""

    def __init__(self, base: str, paid_rows: str) -> None:
        self.root = tempfile.mkdtemp(prefix="root-", dir=base)
        wire_watch = os.path.join(self.root, "scripts", "wire_watch")
        os.makedirs(wire_watch)
        for name in ("cells.tsv", "models.tsv", "model_sources.tsv", "paid_lanes.tsv"):
            shutil.copyfile(os.path.join(rc.WIRE_WATCH, name), os.path.join(wire_watch, name))
        os.symlink(rc.PATHS.drivers_dir, os.path.join(self.root, "scripts", "drivers"))
        with open(os.path.join(wire_watch, "paid_lanes.tsv"), "a", encoding="utf-8") as handle:
            handle.write(paid_rows)
        self.paths = matrix.Paths.from_root(self.root)


class UseTableTests(RunCase):
    def build_at(self, paths: matrix.Paths, plans: Sequence[CellPlan],
                 budgets: Optional[Dict[str, int]] = None) -> report.Built:
        rc.build_run(self.run_dir, plans, token_budgets=budgets)
        return report.build(self.run_dir, paths, report.context(paths, None), GENERATED)

    def use_rows(self, built: report.Built) -> Dict[str, List[str]]:
        return table_rows(built.files[report.REPORT_MD], "Use per lane")

    def dense_plans(self) -> List[CellPlan]:
        return [
            cell(PAID_LANE, "a1", tokens=toks(10000, 2000, 300, 5000, 4)),
            cell(PAID_LANE, "a2", tokens=toks(7, 11, 0, 13, 2)),
            cell(PAID_LANE, "a3"),
            cell(PAID_LANE, "a4", state=CellState.NOT_RUN, reason="token-budget", detail="budget-reached"),
            cell(FREE_LANE, "f1", tokens=toks(100, 20, 5, 0, 1)),
            cell(FREE_LANE, "f2", state=CellState.NOT_RUN, reason="credential"),
            cell(FREE_LANE, "f3", state=CellState.NOT_RUN, reason="model-access"),
            cell(OTHER_FREE_LANE, "b1", tokens=toks(0, 0, 0, 0, 0)),
            cell(OTHER_FREE_LANE, "b2", tokens=toks(1, 2, 3, 4, 5)),
        ]

    # Lane: planned, with usage, without usage, requests, input, output, reasoning, cache read.
    DENSE_EXPECTED = {
        PAID_LANE: ["4", "2", "1", "6", "10007", "2011", "300", "5013"],
        FREE_LANE: ["3", "1", "0", "1", "100", "20", "5", "0"],
        OTHER_FREE_LANE: ["2", "2", "0", "5", "1", "2", "3", "4"],
    }

    def test_counts_and_sums_equal_lane_use_on_a_dense_fixture(self) -> None:
        built = self.build_at(rc.PATHS, self.dense_plans())

        rows = self.use_rows(built)
        led = ledger.load(os.path.join(self.run_dir, "run.json"))
        uses = lane_use.use_by_lane(led)
        self.assertEqual(sorted(rows), sorted(self.DENSE_EXPECTED))
        for lane, expected in self.DENSE_EXPECTED.items():
            with self.subTest(lane):
                use = uses[lane]
                from_lane_use = [str(v) for v in (use.planned, use.with_usage, use.without_usage, use.requests,
                                                  use.input_tokens, use.output_tokens, use.reasoning_tokens,
                                                  use.cache_read_billed)]
                self.assertEqual(rows[lane][:8], expected)
                self.assertEqual(from_lane_use, expected)

    def test_a_cell_stopped_before_it_exited_shows_as_ran_without_usage(self) -> None:
        plans = [
            cell(PAID_LANE, "a1", tokens=toks(7, 11, 0, 13, 2)),
            cell(PAID_LANE, "a2", state=CellState.TIMEOUT, rc=None),
            cell(PAID_LANE, "a3", state=CellState.NOT_RUN, reason="token-budget", detail="lane-use-unknown"),
        ]

        built = self.build_at(rc.PATHS, plans)

        text = built.files[report.REPORT_MD]
        self.assertIn("| Ran without usage |", text)
        self.assertEqual(self.use_rows(built)[PAID_LANE][:4], ["3", "1", "1", "2"])

    def test_an_unrecorded_request_count_reads_unknown_never_zero(self) -> None:
        led = ledger.load(os.path.join(rc.TESTDATA, "run-schema1.json"))
        text = "\n".join(report.use_table(lane_use.use_by_lane(led), led.token_budgets, {}))

        rows = table_rows(text, "Use per lane")
        self.assertTrue(rows)
        for lane, cells in rows.items():
            with self.subTest(lane):
                self.assertEqual(cells[3], "unknown")

    def paid(self, price_row: str) -> matrix.Paths:
        return PaidRoot(self._tmp.name, price_row).paths

    def test_only_the_paid_row_shows_budget_use_overshoot_and_dollars(self) -> None:
        paths = self.paid(f"{PAID_LANE}\trequired\t3\t15\t0.3\thttps://example.com/pricing\t2026-12-01\n")
        billed = 10007 + 2011 + 5013
        cases = [
            ("budget below use", 15000, ["15000", str(billed), str(billed - 15000), "`0.0617`"]),
            ("budget above use", 20000, ["20000", str(billed), "0", "`0.0617`"]),
        ]
        for name, budget, expected in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build_at(paths, self.dense_plans(), budgets={PAID_LANE: budget})

                rows = self.use_rows(built)
                self.assertEqual(rows[PAID_LANE][8:], expected)
                for lane in (FREE_LANE, OTHER_FREE_LANE):
                    self.assertEqual(rows[lane][8:], ["-", "-", "-", "-"], lane)
                self.assertTrue(built.complete, built.files[report.REPORT_MD])

    def test_a_dash_price_on_a_used_dimension_shows_dollars_unavailable(self) -> None:
        paths = self.paid(f"{PAID_LANE}\trequired\t3\t-\t0.3\thttps://example.com/pricing\t2026-12-01\n")

        built = self.build_at(paths, self.dense_plans(), budgets={PAID_LANE: 15000})

        self.assertEqual(self.use_rows(built)[PAID_LANE][11], "unavailable")

    def test_the_text_calls_the_budget_a_stop_launching_threshold(self) -> None:
        built = self.build_at(rc.PATHS, [plant("clean-control")])

        self.assertIn("A budget is a stop-launching threshold, not a ceiling", built.files[report.REPORT_MD])

    def test_a_refused_paid_table_publishes_incomplete(self) -> None:
        paths = self.paid("no-such-lane\trequired\t3\t15\t0.3\tsrc\t2026-12-01\n")

        built = self.build_at(paths, [plant("clean-control")])

        self.assertFalse(built.complete)
        self.assertIn("- `paid_lanes.tsv` refused: 1 problem(s)\n", built.files[report.REPORT_MD])


class TokenBudgetCellTests(RunCase):
    def test_a_not_run_cell_shows_its_reason_and_detail_and_keeps_the_run_complete(self) -> None:
        rows = (("token-budget", "budget-reached"), ("token-budget", "not-opted-in"), ("held", "account-on-hold"))
        for reason, detail in rows:
            with self.subTest(detail):
                self.fresh()
                stopped = plant("clean-control", model="z", state=CellState.NOT_RUN, reason=reason,
                                detail=detail, rc=None)

                built = self.build([plant("clean-control"), stopped])

                rows = table_rows(built.files[report.REPORT_MD], "Cells")
                self.assertTrue(built.complete, built.files[report.REPORT_MD])
                row = rows[mdtext.esc(stopped.cell_id)]
                self.assertEqual(row[0], f"NOT_RUN({reason})")
                self.assertEqual(row[3], detail)


if __name__ == "__main__":
    unittest.main()
