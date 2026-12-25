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
from test_report_baseline import BaselineCase, front_proxy, full_run, section  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import cells_record  # noqa: E402
import compare  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402

CLIENT, ROUTECTL = "client_unchanged", "routectl_added"


def rejected(provenance: str, path: str = "/tools/3/name", leg: str = "request") -> str:
    return rejections(dict(rejection_row(provenance), path=path, leg=leg))


def beside_a_loss(provenance: str) -> str:
    def edit(data: dict) -> None:
        data["wire_check"]["unrepaired_rejections"] = [dict(rejection_row(provenance), path="/tools/3/name")]

    return rc.edited_health("request-leg-plant", edit)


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
    "client-loss": beside_a_loss(CLIENT), "routectl-loss": beside_a_loss(ROUTECTL),
}
FAILED = "-failed"
# model -> (health, driver exit): each cell with exit 0 and with exit 1.
CELLS: Dict[str, Tuple[str, int]] = {
    name + suffix: (health, code) for suffix, code in (("", 0), (FAILED, 1)) for name, health in HEALTH.items()}
CELL = "codex.openai-responses.base-url.cell.plain-turn-01"


class _Run:
    records: Dict[str, str]

    @classmethod
    def text(cls, name: str) -> str:
        """The cells.jsonl of a run holding that one cell."""
        if not hasattr(cls, "records"):
            with tempfile.TemporaryDirectory() as tmp:
                run_dir = os.path.join(tmp, "run")
                plans = [rc.plant("clean-control", model=name, health=health, driver_rc=code)
                         for name, (health, code) in CELLS.items()]
                rc.build_run(run_dir, plans)
                built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
            header, *lines = built.files[report.CELLS_JSONL].splitlines(keepends=True)
            cls.records = {name: header + line.replace(f".{name}.", ".cell.") for name, line in zip(CELLS, lines)}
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


LOSS = "routectl: undeclared change"
SESSION = "session did not complete"
# (baseline schema, baseline exit, exit now) -> the label of a new finding of
# any other kind, then the lost-coverage and the not-covered-now source.
CELL_LABELS: Dict[Tuple[int, int, int], Tuple[str, Optional[str], Optional[str]]] = {
    (1, 0, 0): ("baseline completion not known", None, None),
    (1, 0, 1): ("baseline completion not known", None, SESSION),
    **{(schema, 0, 0): ("regression", None, None) for schema in (2, 3)},
    **{(schema, 0, 1): ("regression", SESSION, None) for schema in (2, 3)},
    **{(schema, 1, 0): ("first coverage", None, None) for schema in (1, 2, 3)},
    **{(schema, 1, 1): ("not covered in the baseline or now", None, None) for schema in (1, 2, 3)},
}


def suffix(code: int) -> str:
    return FAILED if code else ""


class ItemLabelTests(unittest.TestCase):
    def test_a_changed_rejection_cause_is_a_regression_whatever_either_run_covered(self) -> None:
        changed = (source(ROUTECTL), "regression", [source(CLIENT)])
        for (schema, was, now), (label, _, _) in CELL_LABELS.items():
            with self.subTest(schema=schema, was=was, now=now):
                then = "client" + suffix(was)

                self.assertEqual(compared("routectl" + suffix(now), then, schema), ([changed], 0))
                self.assertEqual(compared("routectl-loss" + suffix(now), then, schema),
                                 ([changed, (LOSS, label, [])], 0))

    def test_a_new_loss_beside_a_standing_cause_keeps_the_cells_label(self) -> None:
        for (schema, was, now), (label, _, _) in CELL_LABELS.items():
            with self.subTest(schema=schema, was=was, now=now):
                then = "client" + suffix(was)

                self.assertEqual(compared("client" + suffix(now), then, schema), ([], 1))
                self.assertEqual(compared("client-loss" + suffix(now), then, schema), ([(LOSS, label, [])], 1))

    def test_a_changed_cause_leaves_the_coverage_and_its_label_alone(self) -> None:
        for (schema, was, now), (label, lost, uncovered) in CELL_LABELS.items():
            with self.subTest(schema=schema, was=was, now=now):
                broken = compare.compare_cells([record("routectl" + suffix(now))],
                                               [record("client" + suffix(was), schema)], frozenset()).newly_broken

                self.assertEqual([(b.lost_coverage, b.uncovered_now) for b in broken], [(lost, uncovered)])
                if lost or uncovered:
                    self.assertEqual(broken[0].change.value, label)

    def test_a_changed_learned_verdict_is_a_regression_whatever_either_run_covered(self) -> None:
        key = LearnedVerdictChangeTests.KEY
        for was in (0, 1):
            for now in (0, 1):
                with self.subTest(was=was, now=now):
                    then = "learned" + suffix(was)

                    self.assertEqual(compared("learned-value" + suffix(now), then),
                                     ([((key[0], "ceiling:8000", "broken"), "regression", [key])], 0))
                    self.assertEqual(compared("learned" + suffix(now), then), ([], 1))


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
        unsaid = "the baseline could not record this"
        rows = [("learned", 2, unsaid), ("learned", 1, unsaid),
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

    def test_the_changes_line_counts_the_labels_of_a_mixed_cell(self) -> None:
        refused: Dict[str, object] = {"health": HEALTH["client"], "driver_rc": 1}
        kept = self.kept(full_run(front_proxy(c3=refused, c4=refused)))
        now = front_proxy(c3={"health": HEALTH["routectl-loss"]}, c4={"health": HEALTH["routectl"], "driver_rc": 1})

        text = self.report_md(self.current(full_run(now)), kept)

        lines = section(text, "### Newly broken cells").splitlines()
        self.assertIn(f"- {mdtext.esc(now[3].cell_id)}: FINDING -> FINDING; 2 new (1 regression, 1 first coverage)",
                      lines)
        self.assertIn(f"- {mdtext.esc(now[4].cell_id)}: FINDING -> FINDING; 1 new; regression", lines)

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
