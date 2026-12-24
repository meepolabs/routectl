"""cells_record.py: the cells.jsonl writer and its strict loader.

Every record comes from a real classified run: report_cells.build_run
(ledger.RunLedger and the real cell_evidence.py writer) then report.build.
Refusal rows edit that writer output; none is hand-typed.
"""

from __future__ import annotations

import ast
import hashlib
import json
import os
import sys
import tempfile
import unittest
from typing import Callable, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import plant  # noqa: E402
from test_classify_facts import overflow_health, refusal_row, refusals, rejection_row  # noqa: E402

import cells_record  # noqa: E402
import classify  # noqa: E402
import refusal  # noqa: E402
import report  # noqa: E402
from cells_record import CellsRecordError, Header, SchemaUnknown  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"


def _with_rejection(provenance: str) -> str:
    def edit(data: dict) -> None:
        data["wire_check"]["unrepaired_rejections"] = [rejection_row(provenance)]

    return rc.edited_health("request-leg-plant", edit)


PLANS = (
    plant("request-leg-plant", model="loss", health=_with_rejection("client_unchanged"), driver_rc=1),
    plant("request-leg-plant", model="ring", health=overflow_health()),
    plant("clean-control", model="refusal", health=refusals(refusal_row("tool-pairing"))),
    plant("clean-control", model="clean"),
    plant("clean-control", model="notrun", state=CellState.NOT_RUN, reason="credential", detail="missing",
          health=None),
)


class _Run:
    """One classified run shared by every test here: build_run spawns the
    evidence writer per cell, so it is built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    results: Tuple[classify.CellResult, ...]
    header: Header

    @classmethod
    def get(cls) -> "type[_Run]":
        if not hasattr(cls, "results"):
            cls._tmp = tempfile.TemporaryDirectory()
            run_dir = os.path.join(cls._tmp.name, "run")
            rc.build_run(run_dir, PLANS)
            built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
            with open(os.path.join(run_dir, report.RUN_JSON), "rb") as handle:
                digest = hashlib.sha256(handle.read()).hexdigest()
            cls.results = built.results
            cls.header = Header(complete=built.complete, partial=True, run_json_sha256=digest)
        return cls


def tearDownModule() -> None:
    if hasattr(_Run, "_tmp"):
        _Run._tmp.cleanup()


def writer_text() -> str:
    run = _Run.get()
    return cells_record.text(run.header, cells_record.records(run.results))


def by_id(text: str) -> Dict[str, dict]:
    docs = [json.loads(line) for line in text.splitlines()[1:]]
    return {doc["id"]: doc for doc in docs}


def cell_id(model: str) -> str:
    return next(p.cell_id for p in PLANS if p.model == model)


def edit_line(text: str, model: str, edit: Callable[[dict], None]) -> str:
    """Re-serialize the record line of `model`'s cell with `edit` applied."""
    lines = text.splitlines(keepends=True)
    for i, line in enumerate(lines[1:], 1):
        doc = json.loads(line)
        if doc["id"] == cell_id(model):
            edit(doc)
            lines[i] = json.dumps(doc, ensure_ascii=False, sort_keys=True) + "\n"
    return "".join(lines)


class RoundTripTests(unittest.TestCase):
    def test_round_trip(self) -> None:
        run = _Run.get()
        recs = cells_record.records(run.results)

        text = cells_record.text(run.header, recs)
        loaded = cells_record.load(text)

        self.assertEqual(loaded, cells_record.Cells(run.header, recs))
        self.assertEqual(cells_record.text(loaded.header, loaded.records), text)
        self.assertEqual([r.id for r in loaded.records], [p.cell_id for p in PLANS])
        self.assertEqual([(r.outcome, r.reason, r.driver_rc, r.markers) for r in loaded.records],
                         [(c.outcome, c.reason, c.driver_rc, c.markers) for c in run.results])
        self.assertEqual([{(f.lane, f.leg, f.path_class, f.path) for f in r.findings} for r in loaded.records],
                         [{(f.lane, f.leg, f.path_class, f.path) for f in c.findings} for c in run.results])
        outcomes = {r.id: r.outcome for r in loaded.records}
        self.assertEqual(outcomes, {cell_id("loss"): Outcome.FINDING, cell_id("ring"): Outcome.FINDING,
                                    cell_id("refusal"): Outcome.FINDING, cell_id("clean"): Outcome.PASS,
                                    cell_id("notrun"): Outcome.NOT_RUN})

    def test_header_line_is_the_schema_and_the_run_facts(self) -> None:
        run = _Run.get()

        first = json.loads(writer_text().splitlines()[0])

        self.assertEqual(first, {"schema": cells_record.SCHEMA, "complete": run.header.complete,
                                 "partial": True, "run_json_sha256": run.header.run_json_sha256})

    def test_record_keeps_reason_driver_rc_and_markers(self) -> None:
        docs = by_id(writer_text())

        notrun, loss, refused = docs[cell_id("notrun")], docs[cell_id("loss")], docs[cell_id("refusal")]

        self.assertEqual((notrun["reason"], notrun["driver_rc"], notrun["findings"]), ("credential", None, []))
        self.assertEqual(loss["driver_rc"], 1)
        self.assertEqual(refused["markers"], ["local-refusal:tool-pairing"])

    def test_text_refuses_what_load_would(self) -> None:
        run = _Run.get()
        recs = cells_record.records(run.results)
        doubled = recs + recs[:1]

        with self.assertRaisesRegex(CellsRecordError, "duplicate id"):
            cells_record.text(run.header, doubled)


class FindingSourceTests(unittest.TestCase):
    def test_finding_source(self) -> None:
        docs = by_id(writer_text())

        loss_cell = {(f["path_class"], f["source"]) for f in docs[cell_id("loss")]["findings"]}
        ring = docs[cell_id("ring")]["findings"]

        self.assertEqual(loss_cell, {("changed", "routectl: undeclared change"),
                                     ("unrepaired", "upstream rejected (client_unchanged)")})
        overflow = [f for f in ring if f["leg"] == classify.LEG_UNKNOWN]
        self.assertEqual([(f["path"], f["source"]) for f in overflow], [(None, "routectl: undeclared change")])

    def test_a_source_cannot_disagree_with_its_class(self) -> None:
        def swap(doc: dict) -> None:
            for f in doc["findings"]:
                if f["path_class"] == "changed":
                    f["source"] = "upstream rejected (client_unchanged)"

        with self.assertRaisesRegex(CellsRecordError, "finding source"):
            cells_record.load(edit_line(writer_text(), "loss", swap))


def _set(key: str, value: object) -> Callable[[dict], None]:
    def edit(doc: dict) -> None:
        doc[key] = value

    return edit


def _rename_marker(doc: dict) -> None:
    doc["markers"] = ["local-refusal:tool_pairing"]


def _strict_rows(text: str) -> List[Tuple[str, str, type, str]]:
    lines = text.splitlines(keepends=True)
    loss_line = next(line for line in lines[1:] if json.loads(line)["id"] == cell_id("loss"))
    return [
        ("unknown-key", edit_line(text, "clean", _set("count", 1)), CellsRecordError, "unknown \\['count'\\]"),
        ("duplicate-id", text + loss_line, CellsRecordError, "duplicate id"),
        ("bad-id", edit_line(text, "clean", _set("id", "Clean/../x")), CellsRecordError, "id is not a valid token"),
        ("outcome-vocabulary", edit_line(text, "clean", _set("outcome", "SKIPPED")), CellsRecordError,
         "outcome is outside"),
        ("marker-vocabulary", edit_line(text, "refusal", _rename_marker), CellsRecordError, "marker is outside"),
        ("non-ascii", edit_line(text, "notrun", _set("reason", "cr\u00e9dential")), CellsRecordError, "not ASCII"),
        ("unknown-schema", text.replace(cells_record.SCHEMA, "routectl-wire-watch-cells/3", 1), SchemaUnknown,
         "routectl-wire-watch-cells/3"),
        ("missing-header", "".join(lines[1:]), CellsRecordError, "header missing"),
    ]


def _outcome_reason(outcome: str, reason: object) -> Callable[[dict], None]:
    def edit(doc: dict) -> None:
        doc["outcome"], doc["reason"] = outcome, reason

    return edit


# (name, outcome, reason) a producer writes: classify's literals, a
# refusal_rules.tsv row, a ledger reason, an evidence reason, a stop.
ACCEPTED_REASONS = (
    ("failed-driver", "FAILED", "driver"),
    ("failed-permission-rule", "FAILED", "permission"),
    ("not-run-token-budget", "NOT_RUN", "token-budget"),
    ("not-run-held", "NOT_RUN", "held"),
    ("not-run-model-access-rule", "NOT_RUN", "model-access"),
    ("cap-run-size", "CAP_REACHED", "run-size"),
    ("cap-deadline", "CAP_REACHED", "deadline"),
    ("incomplete-snapshot-shape", "INCOMPLETE", "snapshot-shape"),
    ("incomplete-findings-truncated", "INCOMPLETE", "findings-truncated"),
    ("incomplete-bound-stopped", "INCOMPLETE", "bound-stopped"),
    ("timeout-none", "TIMEOUT", None),
    ("interrupted-none", "INTERRUPTED", None),
)

REFUSED_REASONS = (
    ("unknown-reason", "NOT_RUN", "made-up"),
    ("pass-with-reason", "PASS", "credential"),
    ("finding-with-reason", "FINDING", "driver"),
    ("rule-reason-on-failed", "FAILED", "model-access"),
    ("cap-reason-on-timeout", "TIMEOUT", "size"),
    ("incomplete-reason-on-failed", "FAILED", "wire-check"),
    ("not-run-without-reason", "NOT_RUN", None),
    ("failed-without-reason", "FAILED", None),
    ("non-string-reason", "FAILED", 7),
)


def _classify_reason_pairs() -> set:
    """(outcome, reason) for every reason classify.py writes as a string
    literal: a `reason=` keyword (outcome from the call's `outcome=`
    keyword, else INCOMPLETE, the base result's), a CellResult third
    argument, or an (Outcome.X, "reason") tuple."""
    with open(classify.__file__, encoding="utf-8") as handle:
        tree = ast.parse(handle.read())

    def outcome_of(node: ast.AST) -> Optional[str]:
        return node.attr if isinstance(node, ast.Attribute) and getattr(node.value, "id", None) == "Outcome" else None

    pairs = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Call):
            kw = {k.arg: k.value for k in node.keywords}
            reason = kw.get("reason")
            if isinstance(reason, ast.Constant) and isinstance(reason.value, str):
                pairs.add((outcome_of(kw["outcome"]) if "outcome" in kw else "INCOMPLETE", reason.value))
            if getattr(node.func, "id", None) == "CellResult" and len(node.args) >= 3:
                arg = node.args[2]
                if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                    pairs.add((outcome_of(node.args[1]), arg.value))
        if isinstance(node, ast.Tuple) and len(node.elts) == 2 and outcome_of(node.elts[0]):
            arg = node.elts[1]
            if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                pairs.add((outcome_of(node.elts[0]), arg.value))
    return pairs


class ReasonVocabularyTests(unittest.TestCase):
    def test_producer_reasons_load(self) -> None:
        text = writer_text()
        for name, outcome, reason in ACCEPTED_REASONS:
            with self.subTest(name):
                edited = edit_line(text, "clean", _outcome_reason(outcome, reason))

                record = next(r for r in cells_record.load(edited).records if r.id == cell_id("clean"))

                self.assertEqual((record.outcome.value, record.reason), (outcome, reason))

    def test_reason_refused_off_its_outcome(self) -> None:
        text = writer_text()
        for name, outcome, reason in REFUSED_REASONS:
            with self.subTest(name):
                edited = edit_line(text, "clean", _outcome_reason(outcome, reason))
                self.assertNotEqual(edited, text)

                with self.assertRaisesRegex(CellsRecordError, "line \\d+: reason is not"):
                    cells_record.load(edited)

    def test_classify_reason_literals_are_the_replicas(self) -> None:
        stops = {(o.value, r) for o, r in classify.STOP_OUTCOMES.values() if r is not None}
        expected = ({("FAILED", r) for r in cells_record.CLASSIFY_FAILED_REASONS}
                    | {("INCOMPLETE", r) for r in cells_record.CLASSIFY_INCOMPLETE_REASONS} | stops)

        found = _classify_reason_pairs()

        self.assertIn(("FAILED", "ingress"), found, "the scan found no reason literal, so it proves nothing")
        self.assertEqual(found, expected)

    def test_every_refusal_rule_reason_is_accepted_on_its_outcome(self) -> None:
        rules = refusal.load_rules(cells_record.RULES_TSV)
        vocab = cells_record.reasons()

        self.assertTrue(rules)
        for rule in rules:
            with self.subTest(rule.line):
                self.assertIn(rule.reason, vocab[rule.outcome])


def _transplant(outcome: str, reason: Optional[str], findings_from: Optional[str] = None,
                markers_from: Optional[str] = None) -> Callable[[dict], None]:
    """Set the record's outcome and reason, and copy in the writer's
    findings or markers of another cell."""
    docs = by_id(writer_text())

    def edit(doc: dict) -> None:
        doc["outcome"], doc["reason"] = outcome, reason
        if findings_from is not None:
            doc["findings"] = docs[cell_id(findings_from)]["findings"]
        if markers_from is not None:
            doc["markers"] = docs[cell_id(markers_from)]["markers"]

    return edit


def _empty_causes(doc: dict) -> None:
    doc["findings"], doc["markers"] = [], []


# (name, cell edited, edit, message) for findings and markers off their outcome.
CAUSE_REFUSALS = (
    ("finding-on-pass", "clean", _transplant("PASS", None, findings_from="loss"),
     "PASS record carries findings or markers"),
    ("finding-on-failed", "clean", _transplant("FAILED", "driver", findings_from="loss"),
     "FAILED record carries findings or markers"),
    ("finding-on-not-run", "notrun", _transplant("NOT_RUN", "credential", findings_from="loss"),
     "NOT_RUN record carries findings or markers"),
    ("finding-on-timeout", "clean", _transplant("TIMEOUT", None, findings_from="loss"),
     "TIMEOUT record carries findings or markers"),
    ("marker-on-pass", "clean", _transplant("PASS", None, markers_from="refusal"),
     "PASS record carries findings or markers"),
    ("finding-with-both-emptied", "loss", _empty_causes, "FINDING record carries no finding and no marker"),
    ("findings-only-finding-emptied", "ring", _empty_causes, "FINDING record carries no finding and no marker"),
    ("marker-only-finding-emptied", "refusal", _empty_causes, "FINDING record carries no finding and no marker"),
)


class RetiredMarkerTests(unittest.TestCase):
    def test_a_kept_record_with_a_retired_marker_still_loads(self) -> None:
        text = edit_line(writer_text(), "loss", lambda doc: doc["markers"].append("check-loss"))
        self.assertIn('"markers": ["check-loss"]', text)

        loaded = cells_record.load(text)

        record = next(r for r in loaded.records if r.id == cell_id("loss"))
        self.assertEqual(record.markers, ("check-loss",))

    def test_the_writer_never_emits_a_retired_marker(self) -> None:
        markers = {m for doc in by_id(writer_text()).values() for m in doc["markers"]}

        self.assertEqual(markers & cells_record.RETIRED_MARKERS, set())
        self.assertNotIn("check-loss", vars(classify).values())


class FindingCauseTests(unittest.TestCase):
    def test_the_writer_keeps_causes_on_findings_only(self) -> None:
        docs = by_id(writer_text())

        causes = {doc["outcome"]: bool(doc["findings"] or doc["markers"]) for doc in docs.values()}
        shapes = {model: (bool(docs[cell_id(model)]["findings"]), bool(docs[cell_id(model)]["markers"]))
                  for model in ("loss", "ring", "refusal")}

        self.assertEqual(causes, {"FINDING": True, "PASS": False, "NOT_RUN": False})
        self.assertEqual(shapes, {"loss": (True, False), "ring": (True, False), "refusal": (False, True)})

    def test_causes_refused_off_their_outcome(self) -> None:
        text = writer_text()
        for name, model, edit, message in CAUSE_REFUSALS:
            with self.subTest(name):
                edited = edit_line(text, model, edit)
                self.assertNotEqual(edited, text)

                with self.assertRaisesRegex(CellsRecordError, "line \\d+: " + message):
                    cells_record.load(edited)

    def test_a_transplant_onto_finding_loads(self) -> None:
        text = writer_text()
        edited = edit_line(text, "clean", _transplant("FINDING", None, findings_from="loss"))

        record = next(r for r in cells_record.load(edited).records if r.id == cell_id("clean"))

        self.assertEqual((record.outcome, len(record.findings)), (Outcome.FINDING, 2))


def _drop(key: str) -> Callable[[dict], None]:
    def edit(doc: dict) -> None:
        del doc[key]

    return edit


def _edit_v1(text: str, model: str, edit: Callable[[dict], None]) -> str:
    """The earlier writer's text with one record line edited."""
    lines = text.splitlines(keepends=True)
    at = next(i for i, line in enumerate(lines) if f".{model}." in line)
    doc = json.loads(lines[at])
    edit(doc)
    return "".join(lines[:at] + [json.dumps(doc, sort_keys=True) + "\n"] + lines[at + 1:])


class EarlierSchemaTests(unittest.TestCase):
    """testdata/cells-schema1.jsonl is what the last rig that wrote
    SCHEMA_V1 published for these cells, byte for byte. Two of its FINDING
    cells differ only in that a wire check of finding-cut ended incomplete."""

    text: str

    @classmethod
    def setUpClass(cls) -> None:
        with open(os.path.join(rc.TESTDATA, "cells-schema1.jsonl"), encoding="ascii") as handle:
            cls.text = handle.read()

    def test_only_a_pass_says_that_no_check_ended_incomplete(self) -> None:
        loaded = cells_record.load(self.text)

        facts = {r.id.split(".")[-2]: (r.outcome.value, r.driver_rc, r.check_incomplete) for r in loaded.records}
        self.assertEqual(loaded.header.schema, cells_record.SCHEMA_V1)
        self.assertEqual(facts, {
            "finding": ("FINDING", 0, None), "finding-cut": ("FINDING", 0, None),
            "finding-failed": ("FINDING", 1, None), "pass": ("PASS", 0, False), "failed": ("FAILED", 1, None),
            "cut": ("INCOMPLETE", 0, None), "notrun": ("NOT_RUN", None, None),
        })

    def test_its_records_are_this_writers_without_the_one_key(self) -> None:
        earlier = [json.loads(line) for line in self.text.splitlines()]
        now = [json.loads(line) for line in writer_text().splitlines()]

        self.assertEqual({frozenset(d) for d in earlier[1:]}, {frozenset(d) - {"check_incomplete"} for d in now[1:]})
        self.assertEqual(set(earlier[0]), set(now[0]))
        self.assertEqual(now[0]["schema"], cells_record.SCHEMA)

    def test_the_earlier_schema_is_as_strict(self) -> None:
        rows = [
            ("later key", _set("check_incomplete", False), "unknown \\['check_incomplete'\\]"),
            ("unknown key", _set("count", 1), "unknown \\['count'\\]"),
            ("missing key", _drop("markers"), "missing \\['markers'\\]"),
            ("wrong type", _set("driver_rc", "0"), "driver_rc is not an integer"),
        ]
        for name, edit, message in rows:
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, message):
                cells_record.load(_edit_v1(self.text, "pass", edit))


class CheckIncompleteTests(unittest.TestCase):
    def test_the_fact_is_never_defaulted_and_fits_its_outcome(self) -> None:
        key = "check_incomplete"
        rows = [
            ("missing on pass", "clean", _drop(key), "missing \\['check_incomplete'\\]"),
            ("missing on finding", "loss", _drop(key), "missing \\['check_incomplete'\\]"),
            ("number", "loss", _set(key, 0), "not a boolean or null"),
            ("string", "loss", _set(key, "false"), "not a boolean or null"),
            ("true on pass", "clean", _set(key, True), "not false on a PASS"),
            ("null on pass", "clean", _set(key, None), "not false on a PASS"),
            ("null on finding", "loss", _set(key, None), "null on a FINDING"),
        ]
        for name, model, edit, message in rows:
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, message):
                cells_record.load(edit_line(writer_text(), model, edit))

    def test_true_on_a_finding_and_null_on_an_unrun_cell_load(self) -> None:
        text = edit_line(writer_text(), "loss", _set("check_incomplete", True))

        facts = {r.id: r.check_incomplete for r in cells_record.load(text).records}

        self.assertEqual((facts[cell_id("loss")], facts[cell_id("notrun")]), (True, None))


class StrictRefusalTests(unittest.TestCase):
    def test_strict_refusals(self) -> None:
        text = writer_text()
        self.assertEqual(len(cells_record.load(text).records), len(PLANS))
        for name, edited, error, message in _strict_rows(text):
            with self.subTest(name):
                self.assertNotEqual(edited, text)

                with self.assertRaisesRegex(error, message):
                    cells_record.load(edited)

    def test_line_shape_refusals(self) -> None:
        text = writer_text()
        lines = text.splitlines(keepends=True)
        rows = [
            ("no-final-newline", text[:-1], "does not end in a newline"),
            ("blank-line", lines[0] + "\n" + "".join(lines[1:]), "blank"),
            ("header-key-missing", text.replace('"partial": true, ', "", 1), "missing \\['partial'\\]"),
            ("header-sha-shape", text.replace('"run_json_sha256": "', '"run_json_sha256": "x', 1),
             "run_json_sha256"),
            ("repeated-key", text.replace('"complete": ', '"partial": false, "complete": ', 1), "duplicate key"),
            ("leg-unknown-with-path",
             edit_line(text, "ring", lambda d: [f.update(path="/x") for f in d["findings"]]),
             "carries a path|not a wire path"),
            ("repeated-marker", edit_line(text, "refusal", lambda d: d["markers"].append(d["markers"][0])),
             "markers repeats"),
        ]
        for name, edited, message in rows:
            with self.subTest(name):
                self.assertNotEqual(edited, text)

                with self.assertRaisesRegex(CellsRecordError, message):
                    cells_record.load(edited)


if __name__ == "__main__":
    unittest.main()
