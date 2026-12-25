"""A finding whose cause changed is new, and names the cause it had.

The cause is who made a rejected path (the finding's source) or what was
learned about a capability (its verdict and value). Cells come from
report_cells, and as_schema for a baseline an earlier writer left.
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from typing import Dict, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from test_classify_facts import learned_health, rejection_row, rejections  # noqa: E402
from test_completion import section_rows  # noqa: E402
from test_report import GENERATED  # noqa: E402
from test_report_baseline import BaselineCase, front_proxy, full_run  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import cells_record  # noqa: E402
import compare  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402

CLIENT, ROUTECTL = "client_unchanged", "routectl_added"


def rejected(provenance: str, path: str = "/tools/3/name", leg: str = "request") -> str:
    return rejections(dict(rejection_row(provenance), path=path, leg=leg))


BUDGET = {"capability_key": "field:thinking.budget_tokens", "value": "ceiling:32000"}
HEALTH: Dict[str, str] = {
    "clean": rc.recorded("clean-control"),
    "client": rejected(CLIENT), "client-other-index": rejected(CLIENT, "/tools/9/name"),
    "routectl": rejected(ROUTECTL), "routectl-other-index": rejected(ROUTECTL, "/tools/9/name"),
    "routectl-other-path": rejected(ROUTECTL, "/tools/3/type"),
    "routectl-other-leg": rejected(ROUTECTL, leg="response"),
    "both": rejections(dict(rejection_row(CLIENT), path="/tools/3/name"),
                       dict(rejection_row(ROUTECTL), path="/tools/4/name")),
    "learned": learned_health(BUDGET),
    "learned-elsewhere": learned_health(dict(BUDGET, state_key="other#upstream")),
    "learned-value": learned_health(dict(BUDGET, value="ceiling:8000")),
    "learned-no-value": learned_health(dict(BUDGET, value=None)),
    "learned-verdict": learned_health(dict(BUDGET, verdict="suspect")),
    "learned-capability": learned_health(dict(BUDGET, capability_key="web_search")),
}
CELL = "codex.openai-responses.base-url.cell.plain-turn-01"


class _Run:
    records: Dict[str, str]

    @classmethod
    def text(cls, name: str) -> str:
        """The cells.jsonl of a run holding that one cell."""
        if not hasattr(cls, "records"):
            with tempfile.TemporaryDirectory() as tmp:
                run_dir = os.path.join(tmp, "run")
                plans = [rc.plant("clean-control", model=name, health=health) for name, health in HEALTH.items()]
                rc.build_run(run_dir, plans)
                built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
            header, *lines = built.files[report.CELLS_JSONL].splitlines(keepends=True)
            cls.records = {name: header + line.replace(f".{name}.", ".cell.") for name, line in zip(HEALTH, lines)}
        return cls.records[name]


def record(name: str, version: int = 3) -> Record:
    return cells_record.load(rc.as_schema(_Run.text(name), version)).records[0]


def cause(item: compare.Item) -> object:
    v = item.key.learned
    return item.source if v is None else (v.capability, v.value, v.verdict)


New = List[Tuple[object, Optional[str], List[object]]]


def compared(now: str, then: str, version: int = 3) -> Tuple[New, int]:
    """(cause, label, the baseline's causes there) per new item, and how many stand."""
    cells = compare.compare_cells([record(now)], [record(then, version)], frozenset())
    new = [i for b in cells.newly_broken for i in b.new]
    return ([(cause(i), i.change.value if i.change else None, [cause(old) for old in i.earlier]) for i in new],
            sum(len(k.standing) for k in cells.cells))


def source(provenance: str) -> str:
    return f"upstream rejected ({provenance})"


class RejectionCauseTests(unittest.TestCase):
    def test_a_changed_cause_at_one_place_is_a_regression_that_names_the_earlier_one(self) -> None:
        rows: Sequence[Tuple[str, str, New, int]] = [
            ("client", "client", [], 1), ("client-other-index", "client", [], 1),
            ("routectl", "client", [(source(ROUTECTL), "regression", [source(CLIENT)])], 0),
            ("routectl-other-index", "client", [(source(ROUTECTL), "regression", [source(CLIENT)])], 0),
            ("client", "routectl", [(source(CLIENT), "regression", [source(ROUTECTL)])], 0),
            ("both", "client", [(source(ROUTECTL), "regression", [source(CLIENT)])], 1),
            ("routectl-other-path", "client", [(source(ROUTECTL), "regression", [])], 0),
            ("routectl-other-leg", "client", [(source(ROUTECTL), "regression", [])], 0),
            ("routectl", "clean", [(source(ROUTECTL), "regression", [])], 0),
            ("client", "both", [], 1),
        ]
        for version in (2, 3):
            for now, then, new, standing in rows:
                with self.subTest(now, then=then, schema=version):
                    self.assertEqual(compared(now, then, version), (new, standing))

    def test_a_baseline_whose_completion_is_not_known_still_names_the_earlier_cause(self) -> None:
        self.assertEqual(compared("routectl", "client", 1),
                         ([(source(ROUTECTL), "baseline completion not known", [source(CLIENT)])], 0))


class LearnedVerdictChangeTests(unittest.TestCase):
    KEY = ("field:thinking.budget_tokens", "ceiling:32000", "broken")

    def test_a_different_capability_value_or_verdict_is_new(self) -> None:
        name = self.KEY[0]
        rows: Sequence[Tuple[str, str, New, int]] = [
            ("learned", "learned", [], 1), ("learned-elsewhere", "learned", [], 1),
            ("learned-value", "learned", [((name, "ceiling:8000", "broken"), "regression", [self.KEY])], 0),
            ("learned-no-value", "learned", [((name, None, "broken"), "regression", [self.KEY])], 0),
            ("learned-verdict", "learned", [((name, "ceiling:32000", "suspect"), "regression", [self.KEY])], 0),
            ("learned-capability", "learned", [(("web_search", "ceiling:32000", "broken"), "regression", [])], 0),
            ("learned", "clean", [(self.KEY, "regression", [])], 0),
            ("clean", "learned", [], 0),
        ]
        for now, then, new, standing in rows:
            with self.subTest(now, then=then):
                self.assertEqual(compared(now, then), (new, standing))

    def test_an_earlier_baseline_that_learned_something_could_not_say_what(self) -> None:
        rows = [("learned", 2, "the baseline could not record this"), ("learned", 1, "baseline completion not known"),
                ("clean", 2, "regression"), ("clean", 1, "regression")]
        for then, version, label in rows:
            with self.subTest(then, schema=version):
                self.assertEqual(compared("learned", then, version), ([(self.KEY, label, [])], 0))


class RenderedTests(BaselineCase):
    def test_the_rows_name_both_causes_and_the_text_reaches_the_scrub_check(self) -> None:
        then = front_proxy(c3={"health": HEALTH["client"]}, c4={"health": HEALTH["learned"]})
        now = front_proxy(c3={"health": HEALTH["routectl"]}, c4={"health": HEALTH["learned-value"]})
        kept = self.kept(full_run(then))

        built = report.build(self.current(full_run(now)), rc.PATHS, report.context(rc.PATHS, None), GENERATED, kept)

        text = built.files[report.REPORT_MD]
        rows = {row[0]: row for row in section_rows(text, "## New findings")}
        rejection, learned = rows[mdtext.esc(now[3].cell_id)], rows[mdtext.esc(now[4].cell_id)]
        self.assertEqual((rejection[7], rejection[-1]),
                         (f"{source(ROUTECTL)}; in the baseline: {source(CLIENT)}", "regression"))
        capability, value, earlier = (
            mdtext.esc(t) for t in (BUDGET["capability_key"], "ceiling:8000", BUDGET["value"]))
        self.assertEqual(learned[6:8], [f"learned {capability}: broken (value {value})",
                                        f"unknown; in the baseline: broken (value {earlier})"])
        self.assertNotIn("ceiling:8000", text)
        for raw in (BUDGET["capability_key"], "ceiling:8000", BUDGET["value"], "broken"):
            self.assertIn(raw, built.raw_texts)
        self.assertEqual(table_rows(text, "Cells")[mdtext.esc(now[4].cell_id)][0], "FINDING")

    def test_a_key_shaped_learned_text_stops_the_report(self) -> None:
        key = "sk-" + "ant-api03-" + "Q" * 40
        cells: Dict[str, Dict[str, object]] = {
            "counted": {"health": learned_health({"value": key})},
            "refused": {"health": learned_health({"value": key}), "trace_ingress": "openai"},
        }
        for name, health in cells.items():
            with self.subTest(name):
                self.fresh()
                run_dir = self.current(front_proxy(c3=health))

                built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

                with self.assertRaises(report.Unpublishable):
                    report.publish(self.store, "20261012T190000Z", {}, built.raw_texts)


if __name__ == "__main__":
    unittest.main()
