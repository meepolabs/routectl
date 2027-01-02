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
from test_classify_facts import learned_health, overflow_health, refusal_row, refusals, rejection_row  # noqa: E402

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
    plant("clean-control", model="cut", request_errors={"network-error": 1}),
    plant("clean-control", model="learned", health=learned_health({"value": "shape:array"})),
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
        self.assertEqual([(r.outcome, r.reason, r.driver_rc, r.markers, r.learned) for r in loaded.records],
                         [(c.outcome, c.reason, c.driver_rc, c.markers, c.learned) for c in run.results])
        self.assertEqual([{(f.lane, f.leg, f.path_class, f.path) for f in r.findings} for r in loaded.records],
                         [{(f.lane, f.leg, f.path_class, f.path) for f in c.findings} for c in run.results])
        outcomes = {r.id: r.outcome for r in loaded.records}
        self.assertEqual(outcomes, {cell_id("loss"): Outcome.FINDING, cell_id("ring"): Outcome.FINDING,
                                    cell_id("refusal"): Outcome.FINDING, cell_id("clean"): Outcome.PASS,
                                    cell_id("cut"): Outcome.FINDING, cell_id("learned"): Outcome.FINDING,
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
        ("unknown-schema", text.replace(cells_record.SCHEMA, "routectl-wire-watch-cells/4", 1), SchemaUnknown,
         "routectl-wire-watch-cells/4"),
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


LEARNED = {"capability": "web_search", "value": None, "verdict": "broken"}


def _empty_causes(doc: dict) -> None:
    doc["findings"], doc["markers"], doc["learned"] = [], [], []


# (name, cell edited, edit, message) for findings and markers off their outcome.
CAUSE_REFUSALS = (
    ("finding-on-pass", "clean", _transplant("PASS", None, findings_from="loss"),
     "PASS record carries findings, markers or learned verdicts"),
    ("finding-on-failed", "clean", _transplant("FAILED", "driver", findings_from="loss"),
     "FAILED record carries findings, markers or learned verdicts"),
    ("finding-on-not-run", "notrun", _transplant("NOT_RUN", "credential", findings_from="loss"),
     "NOT_RUN record carries findings, markers or learned verdicts"),
    ("finding-on-timeout", "clean", _transplant("TIMEOUT", None, findings_from="loss"),
     "TIMEOUT record carries findings, markers or learned verdicts"),
    ("marker-on-pass", "clean", _transplant("PASS", None, markers_from="refusal"),
     "PASS record carries findings, markers or learned verdicts"),
    ("finding-with-both-emptied", "loss", _empty_causes,
     "FINDING record carries no finding, marker or learned verdict"),
    ("learned-only-finding-emptied", "learned", _empty_causes,
     "FINDING record carries no finding, marker or learned verdict"),
    ("learned-on-pass", "clean", lambda doc: doc["learned"].append(dict(LEARNED)),
     "PASS record carries findings, markers or learned verdicts"),
    ("findings-only-finding-emptied", "ring", _empty_causes,
     "FINDING record carries no finding, marker or learned verdict"),
    ("marker-only-finding-emptied", "refusal", _empty_causes,
     "FINDING record carries no finding, marker or learned verdict"),
)


def _with_marker(text: str, marker: str) -> str:
    """`text` with `marker` on its first FINDING record."""
    docs = [json.loads(line) for line in text.splitlines()]
    next(doc for doc in docs[1:] if doc["outcome"] == "FINDING")["markers"] = [marker]
    return "".join(json.dumps(doc, sort_keys=True) + "\n" for doc in docs)


class MarkerVocabularyTests(unittest.TestCase):
    def test_each_schema_accepts_exactly_its_own_markers(self) -> None:
        texts = {"1": _testdata("cells-schema1.jsonl"), "2": _testdata("cells-schema2.jsonl"), "3": writer_text()}
        rows = [("local-refusal:tool-pairing", "123"), ("check-loss", "12"), ("learned-negative", "12"),
                ("request-error:network-error", "3"), ("request-error:unclassified", "3"), ("request-error:cut", ""),
                ("check-incomplete", "3"), ("check-budget", "3"), ("no-request-answered", "3"),
                ("request-not-sent", "3")]
        for marker, accepted in rows:
            for schema, text in texts.items():
                with self.subTest(marker, schema=schema):
                    edited = _with_marker(text, marker)
                    self.assertTrue(json.loads(edited.splitlines()[0])["schema"].endswith("/" + schema))

                    if schema in accepted:
                        self.assertIn((marker,), [r.markers for r in cells_record.load(edited).records])
                    else:
                        with self.assertRaisesRegex(CellsRecordError, "marker is outside"):
                            cells_record.load(edited)

    def test_the_writer_never_emits_a_retired_marker(self) -> None:
        markers = {m for doc in by_id(writer_text()).values() for m in doc["markers"]}

        self.assertEqual(markers & cells_record.RETIRED_MARKERS, set())
        self.assertNotIn("check-loss", vars(classify).values())


class FindingCauseTests(unittest.TestCase):
    def test_the_writer_keeps_causes_on_findings_only(self) -> None:
        docs = by_id(writer_text())

        causes = {doc["outcome"]: bool(doc["findings"] or doc["markers"] or doc["learned"]) for doc in docs.values()}
        shapes = {model: (bool(docs[cell_id(model)]["findings"]), bool(docs[cell_id(model)]["markers"]))
                  for model in ("loss", "ring", "refusal", "cut", "learned")}

        self.assertEqual(causes, {"FINDING": True, "PASS": False, "NOT_RUN": False})
        self.assertEqual(shapes, {"loss": (True, False), "ring": (True, False), "refusal": (False, True),
                                  "cut": (False, True), "learned": (False, False)})
        self.assertEqual(docs[cell_id("learned")]["learned"], [dict(LEARNED, value="shape:array")])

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


def _testdata(name: str) -> str:
    with open(os.path.join(rc.TESTDATA, name), encoding="ascii") as handle:
        return handle.read()


def _facts(loaded: cells_record.Cells) -> Dict[str, Tuple[object, ...]]:
    """Per model of an earlier record: outcome, driver exit, markers, and
    what it could not say beside the request errors, the requests never sent
    and that no request was answered, which none could."""
    requests = cells_record.REQUEST_ERROR_MARKERS | {"no-request-answered", "request-not-sent"}
    for r in loaded.records:
        if not requests <= r.unrecorded:
            raise AssertionError(f"{r.id} does not say that {sorted(requests - r.unrecorded)} are missing")
    return {r.id.split(".")[-2]: (r.outcome.value, r.driver_rc, r.markers,
                                  set(r.unrecorded - requests)) for r in loaded.records}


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
        cls.text = _testdata("cells-schema1.jsonl")

    def test_it_loads_with_what_it_could_not_say(self) -> None:
        loaded = cells_record.load(self.text)

        self.assertEqual(loaded.header.schema, cells_record.SCHEMA_V1)
        self.assertEqual(_facts(loaded), {
            "finding": ("FINDING", 0, (), {"check-budget", "check-incomplete"}),
            "finding-cut": ("FINDING", 0, (), {"check-budget", "check-incomplete"}),
            "finding-failed": ("FINDING", 1, (), {"check-budget", "check-incomplete"}),
            "pass": ("PASS", 0, (), set()), "failed": ("FAILED", 1, (), set()),
            "cut": ("INCOMPLETE", 0, (), set()), "notrun": ("NOT_RUN", None, (), set()),
        })

    def test_the_earlier_schema_is_as_strict(self) -> None:
        rows = [
            ("second schema's key", _set("check_incomplete", False), "unknown \\['check_incomplete'\\]"),
            ("third schema's key", _set("learned", []), "unknown \\['learned'\\]"),
            ("unknown key", _set("count", 1), "unknown \\['count'\\]"),
            ("missing key", _drop("markers"), "missing \\['markers'\\]"),
            ("wrong type", _set("driver_rc", "0"), "driver_rc is not an integer"),
        ]
        for name, edit, message in rows:
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, message):
                cells_record.load(_edit_v1(self.text, "pass", edit))


class SecondSchemaTests(unittest.TestCase):
    """testdata/cells-schema2.jsonl is what the last rig that wrote that
    schema published for the cells of cells-schema1.jsonl, byte for byte."""

    def test_an_incomplete_check_beside_a_finding_loads_as_its_marker(self) -> None:
        loaded = cells_record.load(_testdata("cells-schema2.jsonl"))

        self.assertEqual(loaded.header.schema, "routectl-wire-watch-cells/2")
        self.assertEqual(_facts(loaded), {
            "finding": ("FINDING", 0, (), {"check-budget"}),
            "finding-cut": ("FINDING", 0, ("check-incomplete",), {"check-budget"}),
            "finding-failed": ("FINDING", 1, (), {"check-budget"}), "pass": ("PASS", 0, (), set()),
            "failed": ("FAILED", 1, (), set()), "cut": ("INCOMPLETE", 0, (), set()),
            "notrun": ("NOT_RUN", None, (), set()),
        })

    def test_a_learned_marker_says_that_the_verdict_is_missing(self) -> None:
        for name in ("cells-schema1.jsonl", "cells-schema2.jsonl"):
            with self.subTest(name):
                loaded = cells_record.load(_with_marker(_testdata(name), "learned-negative"))

                missing = [cells_record.UNRECORDED_LEARNED in r.unrecorded for r in loaded.records]
                self.assertEqual(missing, [True] + [False] * (len(missing) - 1))

    def test_its_key_is_never_defaulted_and_fits_its_outcome(self) -> None:
        text, key = _testdata("cells-schema2.jsonl"), "check_incomplete"
        rows = [
            ("missing", "pass", _drop(key), "missing \\['check_incomplete'\\]"),
            ("number", "finding", _set(key, 0), "not a boolean or null"),
            ("string", "finding", _set(key, "false"), "not a boolean or null"),
            ("true on pass", "pass", _set(key, True), "not false on a PASS"),
            ("null on pass", "pass", _set(key, None), "not false on a PASS"),
            ("null on finding", "finding", _set(key, None), "null on a FINDING"),
            ("third schema's key", "pass", _set("learned", []), "unknown \\['learned'\\]"),
        ]
        for name, model, edit, message in rows:
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, message):
                cells_record.load(_edit_v1(text, model, edit))

    def test_an_earlier_record_is_never_written(self) -> None:
        for name in ("cells-schema1.jsonl", "cells-schema2.jsonl"):
            loaded = cells_record.load(_testdata(name))
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, "read only"):
                cells_record.text(loaded.header, loaded.records)


class ThirdSchemaTests(unittest.TestCase):
    def test_the_written_layout(self) -> None:
        docs = [json.loads(line) for line in writer_text().splitlines()]

        self.assertEqual(docs[0]["schema"], "routectl-wire-watch-cells/3")
        self.assertEqual({frozenset(d) for d in docs[1:]}, {frozenset(
            {"id", "outcome", "reason", "driver_rc", "findings", "markers", "learned"})})
        self.assertEqual({r.unrecorded for r in cells_record.load(writer_text()).records}, {frozenset()})

    def test_learned_verdicts_are_strict(self) -> None:
        def learned(*rows: object) -> Callable[[dict], None]:
            return _set("learned", list(rows))

        rows = [
            ("key missing", _drop("learned"), "missing \\['learned'\\]"),
            ("earlier key", _set("check_incomplete", False), "unknown \\['check_incomplete'\\]"),
            ("not a list", _set("learned", {}), "learned is not a list"),
            ("provider entry", learned(dict(LEARNED, state_key="p#m")), "unknown \\['state_key'\\]"),
            ("no value", learned({"capability": "a", "verdict": "broken"}), "missing \\['value'\\]"),
            ("space", learned(dict(LEARNED, value="a b")), "printable ASCII"),
            ("null verdict", learned(dict(LEARNED, verdict=None)), "printable ASCII"),
            ("too long", learned(dict(LEARNED, capability="k" * (classify.LEARNED_MAX_CHARS + 1))), "too long"),
            ("verified", learned(dict(LEARNED, verdict="verified")), "is verified"),
            ("repeated", learned(LEARNED, LEARNED), "learned repeats"),
        ]
        for name, edit, message in rows:
            with self.subTest(name), self.assertRaisesRegex(CellsRecordError, message):
                cells_record.load(edit_line(writer_text(), "learned", edit))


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
