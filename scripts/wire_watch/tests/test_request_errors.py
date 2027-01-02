"""Requests that ended in an error at the client or were never sent to a
provider, and sessions in which no request was answered: the markers, the outcome, coverage, the comparison with
a baseline of each record schema, and the report.

Every cell comes from report_cells: the real ledger writer and evidence
writer, with usage.json counting the error requests, and as_schema for a
baseline an earlier writer left.
"""

from __future__ import annotations

import json
import os
import re
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Callable, Dict, List, Optional, Sequence, Tuple
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_classify_facts import refusal_row  # noqa: E402
from test_completion import section_rows  # noqa: E402
from test_report import GENERATED, PERMISSION_403  # noqa: E402
from test_report_baseline import FP, BaselineCase, front_proxy, full_run, ids_in, section  # noqa: E402
from test_report_use import table_rows  # noqa: E402

import cells_record  # noqa: E402
import classify  # noqa: E402
import compare  # noqa: E402
import lane_verdict  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402
from classify import CellResult  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

CORE_SRC = os.path.join(rc.REPO, "crates", "routectl-core", "src")
AGGREGATE_RS = os.path.join(rc.REPO, "crates", "routectl-usage", "src", "query", "aggregate.rs")
CUT = {"network-error": 1}
CUT_MARKER = "request-error:network-error"
LIMIT_MARKER = "request-error:rate-limited"
CUT_SOURCE = "the reply was cut off or never arrived"
CUT_DETAIL = CUT_SOURCE + ", so the cell is not covered"
NOT_SENT = "request-not-sent"
NOT_SENT_SOURCE = "a request was not sent to a provider"
CHECK_MARKER = "check-incomplete"
UNANSWERED = "no-request-answered"
UNANSWERED_SOURCE = "no request of the session was answered"
UNANSWERED_DETAIL = UNANSWERED_SOURCE + ", so the cell is not covered"
REFUSED = {"bad-request": 2}
NOT_RECORDED = "the baseline could not record this"
UNCOUNTED = "## Findings kept from stopped or refused sessions"

Checks = Sequence[Tuple[str, int]]
FINISHED: Checks = (("clean", 2),)
WITH_INCOMPLETE: Checks = (("clean", 1), ("incomplete", 1))


def health(lane: str, checks: Checks = FINISHED, loss: Optional[str] = None, refused: bool = False) -> str:
    """The recorded control with these check rows on `lane`, and one counted
    loss at the path `loss`."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        wc["checks"] = [dict(wc["checks"][0], lane=lane, outcome=o, count=n) for o, n in checks]
        if loss is not None:
            planted = rc.recorded_doc("request-leg-plant")["data"]["wire_check"]
            wc["loss"] = [dict(planted["loss"][0], lane=lane)]
            wc["loss_findings"] = [dict(planted["loss_findings"][0], lane=lane, path=loss)]
        if refused:
            wc["local_refusals"] = [refusal_row("tool-pairing", lane=lane)]

    return rc.edited_health("clean-control", edit)


def same(model: str, checks: Checks = FINISHED, loss: Optional[str] = None, refused: bool = False,
         **kw: object) -> CellPlan:
    """A cell whose client and upstream speak one dialect."""
    plan = CellPlan(driver="pi-anthropic.sh", ingress="anthropic", lane="anthropic-api", model=model, rig_rc=0,
                    health=health("anthropic->anthropic-api", checks, loss, refused))
    return replace(plan, **kw)  # type: ignore[arg-type]


def translated(model: str, checks: Checks = FINISHED, loss: Optional[str] = None, **kw: object) -> CellPlan:
    """A cell whose reply routectl translates between two dialects."""
    plan = CellPlan(driver="codex.sh", ingress="openai-responses", lane="openai-compat.ollama", model=model, rig_rc=0,
                    health=health("responses->openai-compat", checks, loss))
    return replace(plan, **kw)  # type: ignore[arg-type]


REFUSED_403 = (rc.error_line("anthropic", 403, PERMISSION_403),)
PLANS = (
    same("same-ok"), translated("xlat-ok"),
    same("same-cut", WITH_INCOMPLETE, request_errors=CUT), translated("xlat-cut", request_errors=CUT),
    translated("xlat-cut-failed", request_errors=CUT, driver_rc=1),
    translated("limited", request_errors={"rate-limited": 2}),
    translated("limited-failed", request_errors={"rate-limited": 2}, driver_rc=1),
    translated("mixed", request_errors={"unclassified": 1, "network-error": 2}, ok=4),
    translated("loss", loss="/input"), translated("loss-cut", loss="/input", request_errors=CUT),
    translated("loss-limited", loss="/input", request_errors={"rate-limited": 1}),
    translated("loss-failed", loss="/input", driver_rc=1), translated("failed", driver_rc=1),
    same("refusal-cut", refused=True, request_errors=CUT),
    translated("other-cut", loss="/tools", request_errors=CUT),
    same("only-loss-check", (("loss", 1),), request_errors=CUT),
    same("only-budget-check", (("budget", 1),), request_errors=CUT),
    same("no-check", (), request_errors=CUT), same("no-check-failed", (), request_errors=CUT, driver_rc=1),
    same("zero-check", (("clean", 0),), request_errors=CUT),
    same("unknown-check", (("skipped", 1),), request_errors=CUT),
    same("refused", request_errors={"auth": 1}, errors=REFUSED_403),
    same("wrong-format", request_errors=CUT, trace_ingress="openai"),
    same("stopped", request_errors=CUT, state=CellState.TIMEOUT, stopped_evidence=True, driver_rc=None),
    translated("none-400", request_errors=REFUSED, ok=0),
    translated("none-400-failed", request_errors=REFUSED, ok=0, driver_rc=1),
    translated("none-overloaded", request_errors={"overloaded": 1}, ok=0),
    translated("none-cut", request_errors=CUT, ok=0),
    translated("none-left", disconnected=1, ok=0), translated("left-later", disconnected=1),
    same("none-unfinished", WITH_INCOMPLETE, disconnected=1, ok=0),
    same("none-budget", (("clean", 1), ("budget", 1)), disconnected=1, ok=0),
    translated("none-loss", loss="/input", disconnected=1, ok=0),
    translated("none-loss-no-check", (), loss="/input", disconnected=1, ok=0),
    same("none-no-check", (), request_errors={"server-error": 2}, ok=0),
    same("none-no-check-failed", (), request_errors={"server-error": 2}, ok=0, driver_rc=1),
    translated("held", not_sent=1), translated("held-failed", not_sent=1, driver_rc=1),
    same("held-refusal", refused=True, not_sent=1),
    translated("held-cut", not_sent=2, request_errors=CUT), translated("none-held", not_sent=2, ok=0),
    same("held-no-check", (), not_sent=1), same("held-no-check-failed", (), not_sent=1, driver_rc=1),
    same("held-stopped", not_sent=1, state=CellState.TIMEOUT, stopped_evidence=True, driver_rc=None),
    same("none-stopped", disconnected=1, ok=0, state=CellState.TIMEOUT, stopped_evidence=True, driver_rc=None),
)


def build(run_dir: str, plans: Sequence[CellPlan]) -> report.Built:
    rc.build_run(run_dir, plans)
    return report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)


class _Run:
    """One run holding every cell these tests read. Built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    built: report.Built
    results: Dict[str, CellResult]

    @classmethod
    def get(cls) -> "type[_Run]":
        if not hasattr(cls, "results"):
            cls._tmp = tempfile.TemporaryDirectory()
            cls.built = build(os.path.join(cls._tmp.name, "run"), PLANS)
            cls.results = {r.entry.spec.model: r for r in cls.built.results}
        return cls


def tearDownModule() -> None:
    if hasattr(_Run, "_tmp"):
        _Run._tmp.cleanup()


def result(name: str) -> CellResult:
    return _Run.get().results[name]


def covered(name: str) -> int:
    one = result(name)
    return lane_verdict.verdicts([one.entry.spec], [one], lane_verdict.no_baseline).lanes[0].covered


def shown_detail(name: str) -> str:
    """The cell's Detail column, unescaped."""
    rows = table_rows(_Run.get().built.files[report.REPORT_MD], "Cells")
    return rows[mdtext.esc(result(name).entry.spec.id)][-1].replace("\\", "")


@unittest.skipUnless(os.path.isdir(CORE_SRC), "crates/ absent: no source to weld against")
class ClassWeldTests(unittest.TestCase):
    def test_the_classes_are_the_daemons_tokens_and_its_null_label(self) -> None:
        with open(os.path.join(CORE_SRC, "failure_class.rs"), encoding="utf-8") as handle:
            body = re.search(r"fn class_token\(.*?\n    \}", handle.read(), re.DOTALL)
        assert body is not None, "fn class_token not found"
        arms = re.findall(r"Self::\w+[^=]*=> (.*?),\n", body.group(0))
        tokens = [m.group(1) for m in (re.fullmatch(r'Some\("([a-z-]+)"\)', arm) for arm in arms) if m]
        self.assertEqual([arm for arm in arms if not arm.startswith("Some(")], ["None"])
        self.assertEqual(len(tokens), body.group(0).count("Self::") - 1)
        with open(AGGREGATE_RS, encoding="utf-8") as handle:
            null_labels = set(re.findall(r"COALESCE\(resolved_class, '([a-z]+)'\)", handle.read()))
        self.assertEqual(len(null_labels), 1)

        self.assertEqual(list(classify.REQUEST_ERROR_CLASSES), tokens + sorted(null_labels))


class OutcomeTests(unittest.TestCase):
    def assert_outcomes(self, rows: Sequence[Tuple[str, Outcome, Optional[str], Tuple[str, ...]]]) -> None:
        for name, outcome, reason, markers in rows:
            with self.subTest(name):
                got = result(name)

                self.assertEqual((got.outcome, got.reason, got.markers), (outcome, reason, markers))

    def test_an_error_at_the_client_is_a_finding_whatever_the_route_and_the_exit(self) -> None:
        self.assert_outcomes([
            ("same-cut", Outcome.FINDING, None, (CHECK_MARKER, CUT_MARKER)),
            ("xlat-cut", Outcome.FINDING, None, (CUT_MARKER,)),
            ("xlat-cut-failed", Outcome.FINDING, None, (CUT_MARKER,)),
            ("limited", Outcome.FINDING, None, (LIMIT_MARKER,)),
            ("limited-failed", Outcome.FINDING, None, (LIMIT_MARKER,)),
            ("mixed", Outcome.FINDING, None, (CUT_MARKER, "request-error:unclassified")),
        ])

    def test_a_request_never_sent_beside_an_answered_one_is_a_finding_when_a_check_ran(self) -> None:
        self.assert_outcomes([
            ("held", Outcome.FINDING, None, (NOT_SENT,)), ("held-failed", Outcome.FINDING, None, (NOT_SENT,)),
            ("held-refusal", Outcome.FINDING, None, ("local-refusal:tool-pairing", NOT_SENT)),
            ("held-cut", Outcome.FINDING, None, (CUT_MARKER, NOT_SENT)),
            ("none-held", Outcome.FINDING, None, (UNANSWERED, NOT_SENT)),
            ("held-no-check", Outcome.INCOMPLETE, "wire-check", ()),
            ("held-no-check-failed", Outcome.FAILED, "driver", ()), ("held-stopped", Outcome.TIMEOUT, None, ()),
        ])
        kept = result("held-stopped").uncounted
        assert kept is not None
        self.assertEqual(kept.markers, (NOT_SENT,))

    def test_no_error_at_the_client_is_no_finding(self) -> None:
        self.assert_outcomes([
            ("same-ok", Outcome.PASS, None, ()), ("xlat-ok", Outcome.PASS, None, ()),
            ("failed", Outcome.FAILED, "driver", ()),
        ])

    def test_an_error_beside_another_cause_keeps_both(self) -> None:
        self.assert_outcomes([
            ("loss", Outcome.FINDING, None, ()), ("loss-cut", Outcome.FINDING, None, (CUT_MARKER,)),
            ("refusal-cut", Outcome.FINDING, None, ("local-refusal:tool-pairing", CUT_MARKER)),
        ])
        self.assertEqual([f.path for f in result("loss-cut").findings], ["/input"])
        self.assertEqual(result("loss-cut").findings, result("loss").findings)

    def test_any_check_that_compared_something_is_enough(self) -> None:
        self.assert_outcomes([
            ("only-loss-check", Outcome.FINDING, None, (CUT_MARKER,)),
            ("only-budget-check", Outcome.FINDING, None, ("check-budget", CUT_MARKER)),
        ])

    def test_with_nothing_compared_the_outcome_stays_and_names_the_errors(self) -> None:
        self.assert_outcomes([
            ("no-check", Outcome.INCOMPLETE, "wire-check", ()), ("no-check-failed", Outcome.FAILED, "driver", ()),
            ("zero-check", Outcome.INCOMPLETE, "wire-check", ()),
            ("unknown-check", Outcome.INCOMPLETE, "wire-check", ()),
        ])
        for name in ("no-check", "no-check-failed", "zero-check", "unknown-check"):
            with self.subTest(name):
                self.assertIn("1 ended in an error at the client (network-error 1)", shown_detail(name))
        self.assertIn("no checks ran", shown_detail("no-check"))

    def test_no_answered_request_is_a_finding_when_a_check_ran(self) -> None:
        self.assert_outcomes([
            ("none-400", Outcome.FINDING, None, (UNANSWERED, "request-error:bad-request")),
            ("none-400-failed", Outcome.FINDING, None, (UNANSWERED, "request-error:bad-request")),
            ("none-overloaded", Outcome.FINDING, None, (UNANSWERED, "request-error:overloaded")),
            ("none-cut", Outcome.FINDING, None, (UNANSWERED, CUT_MARKER)),
            ("none-left", Outcome.FINDING, None, (UNANSWERED,)),
        ])

    def test_no_answered_request_is_added_beside_another_cause(self) -> None:
        self.assert_outcomes([
            ("none-unfinished", Outcome.FINDING, None, (CHECK_MARKER, UNANSWERED)),
            ("none-budget", Outcome.FINDING, None, ("check-budget", UNANSWERED)),
            ("none-loss", Outcome.FINDING, None, (UNANSWERED,)),
            ("none-loss-no-check", Outcome.FINDING, None, (UNANSWERED,)),
        ])
        for name in ("none-loss", "none-loss-no-check"):
            self.assertEqual([f.path for f in result(name).findings], ["/input"])
        kept = result("none-stopped").uncounted
        assert kept is not None
        self.assertEqual((result("none-stopped").markers, kept.markers), ((), (UNANSWERED,)))

    def test_no_answered_request_changes_nothing_when_no_check_ran(self) -> None:
        self.assert_outcomes([
            ("none-no-check", Outcome.INCOMPLETE, "wire-check", ()),
            ("none-no-check-failed", Outcome.FAILED, "driver", ()),
        ])

    def test_a_client_that_left_after_an_answer_is_no_finding(self) -> None:
        self.assert_outcomes([("left-later", Outcome.PASS, None, ())])

    def test_a_refusal_a_wrong_format_and_a_stop_still_decide_first(self) -> None:
        self.assert_outcomes([
            ("refused", Outcome.FAILED, "permission", ()), ("wrong-format", Outcome.FAILED, "ingress", ()),
            ("stopped", Outcome.TIMEOUT, None, ()),
        ])
        for name, marker in (("refused", "request-error:auth"), ("wrong-format", CUT_MARKER), ("stopped", CUT_MARKER)):
            with self.subTest(name):
                kept = result(name).uncounted
                assert kept is not None

                self.assertEqual(kept.markers, (marker,))
                assert kept.requests is not None
                self.assertEqual(kept.requests.errors, ((marker[len("request-error:"):], 1),))


class CoverageTests(unittest.TestCase):
    def test_a_network_error_and_no_answered_request_each_remove_coverage(self) -> None:
        rows = [("same-ok", 1), ("xlat-ok", 1), ("same-cut", 0), ("xlat-cut", 0), ("mixed", 0), ("loss", 1),
                ("loss-cut", 0), ("limited", 1), ("loss-limited", 1), ("limited-failed", 0),
                ("none-400", 0), ("none-400-failed", 0), ("none-overloaded", 0), ("none-cut", 0), ("none-left", 0),
                ("none-loss", 0), ("left-later", 1), ("held", 1), ("held-failed", 0),
                ("held-cut", 0), ("none-held", 0)]
        for name, count in rows:
            with self.subTest(name):
                self.assertEqual(covered(name), count)


class DetailTests(unittest.TestCase):
    def test_the_detail_counts_requests_and_says_why_the_cell_is_not_covered(self) -> None:
        self.assertEqual(shown_detail("mixed"), "requests: 4 answered (ok), 3 ended in an error at the client "
                                                "(network-error 2, unclassified 1); " + CUT_DETAIL)
        self.assertEqual(shown_detail("limited"), "requests: 1 answered (ok), 2 ended in an error at the client "
                                                  "(rate-limited 2)")
        self.assertEqual(shown_detail("held"), "requests: 1 answered (ok), 1 not sent to a provider")
        self.assertEqual(shown_detail("held-cut"), "requests: 1 answered (ok), 1 ended in an error at the client "
                                                   "(network-error 1), 2 not sent to a provider; " + CUT_DETAIL)
        self.assertIn("1 not sent to a provider", shown_detail("held-no-check"))
        self.assertEqual(shown_detail("same-cut").count("so the cell is not covered"), 2)
        self.assertEqual(shown_detail("same-ok"), "-")
        self.assertEqual(shown_detail("none-left"), UNANSWERED_DETAIL)
        self.assertTrue(shown_detail("none-cut").endswith(f"; {CUT_DETAIL}; {UNANSWERED_DETAIL}"))

    def test_the_verdict_legend_names_an_answered_request(self) -> None:
        self.assertIn("in which at least one request was answered",
                      section(_Run.get().built.files[report.REPORT_MD], "## Lane verdict"))


def _usage(edit: Callable[[dict], None]) -> Dict[str, str]:
    doc = json.loads(rc.usage_text(1, {"network-error": 1, "rate-limited": 1}))
    edit(doc["data"]["totals"])
    return {"usage.json": json.dumps(doc)}


def _put(key: str, value: object) -> Callable[[dict], None]:
    return lambda totals: totals.update({key: value})


def _by_class(**counts: object) -> Callable[[dict], None]:
    return _put("errors_by_class", {name.replace("_", "-"): n for name, n in counts.items()})


# (name, edit of a readable `errors` 2, one network-error and one rate-limited)
UNREADABLE: Tuple[Tuple[str, Callable[[dict], None]], ...] = (
    ("errors missing", lambda t: t.pop("errors")), ("errors negative", _put("errors", -2)),
    ("errors a boolean", _put("errors", True)), ("errors a float", _put("errors", 2.0)),
    ("errors over the count limit", _put("errors", 2**32 + 1)),
    ("ok missing", lambda t: t.pop("ok")), ("cancelled negative", _put("cancelled_total", -1)),
    ("not sent missing", lambda t: t.pop("not_sent_total")), ("not sent a boolean", _put("not_sent_total", True)),
    ("disconnects a string", _put("client_disconnect_total", "0")),
    ("classes missing", lambda t: t.pop("errors_by_class")),
    ("classes a list", _put("errors_by_class", ["network-error", "rate-limited"])),
    ("class unknown", _by_class(network_error=1, http_5xx=1)),
    ("class count a string", _by_class(network_error=1, rate_limited="1")),
    ("class count negative", _by_class(network_error=3, rate_limited=-1)),
    ("classes sum below", _by_class(network_error=1)), ("classes sum above", _by_class(network_error=3)),
    ("classes without errors", _put("errors", 0)), ("errors without classes", _put("errors_by_class", {})),
)


class UnreadableCountsTests(unittest.TestCase):
    def test_counts_that_cannot_be_read_make_the_cell_and_the_run_incomplete(self) -> None:
        readable = translated("readable", extra_files=_usage(lambda t: None))
        zero = translated("zero", extra_files=_usage(_by_class(network_error=2, rate_limited=0)))
        plans = [translated(f"bad-{n}", extra_files=_usage(edit)) for n, (_, edit) in enumerate(UNREADABLE)]
        stopped = replace(plans[0], model="bad-stopped", state=CellState.TIMEOUT, stopped_evidence=True,
                          driver_rc=None)
        with tempfile.TemporaryDirectory() as tmp:
            good = build(os.path.join(tmp, "good"), [readable, zero])
            bad = build(os.path.join(tmp, "bad"), plans)
            alone = build(os.path.join(tmp, "stopped"), [stopped])

        self.assertEqual([r.markers for r in good.results], [(CUT_MARKER, LIMIT_MARKER), (CUT_MARKER,)])
        self.assertEqual((good.complete, bad.complete, alone.complete), (True, False, False))
        for (name, _), got in zip(UNREADABLE, bad.results):
            with self.subTest(name):
                self.assertEqual((got.outcome, got.reason, got.markers), (Outcome.INCOMPLETE, "snapshot-shape", ()))
                self.assertTrue((got.detail or "").startswith("usage.json "), got.detail)
        kept = alone.results[0].uncounted
        assert kept is not None
        self.assertEqual((alone.results[0].outcome, kept.unreadable), (Outcome.TIMEOUT, "snapshot-shape"))

    def test_a_bad_answered_count_is_never_read_as_none_answered(self) -> None:
        """The groups hold no answer either, so only the bad count itself can
        refuse the cell."""
        def edited(edit: Callable[[dict], None]) -> CellPlan:
            doc = json.loads(rc.usage_text(0, REFUSED))
            edit(doc["data"]["totals"])
            return translated("counted", extra_files={"usage.json": json.dumps(doc)})

        rows: List[Tuple[str, Callable[[dict], None]]] = [
            ("zero", lambda t: None), ("missing", lambda t: t.pop("ok")), ("null", _put("ok", None)),
            ("negative", _put("ok", -1)), ("a string", _put("ok", "0")), ("false", _put("ok", False)),
        ]
        for name, edit in rows:
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                (got,) = build(tmp, [edited(edit)]).results

                expected = ((Outcome.FINDING, None, (UNANSWERED, "request-error:bad-request")) if name == "zero"
                            else (Outcome.INCOMPLETE, "snapshot-shape", ()))
                self.assertEqual((got.outcome, got.reason, got.markers), expected)


class RunStatusTests(unittest.TestCase):
    def test_a_cut_does_not_make_the_run_incomplete_and_an_unchecked_cell_does(self) -> None:
        cuts = [p for p in PLANS if p.model in ("same-cut", "xlat-cut")]
        rows = [("cuts", cuts, report.EXIT_COMPLETE, "Status: COMPLETE")]
        rows += [(name, cuts + [p for p in PLANS if p.model == name], report.EXIT_INCOMPLETE, "Status: INCOMPLETE")
                 for name in ("no-check", "stopped")]
        for name, plans, code, status in rows:
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                rc.build_run(tmp, plans)

                with self.assertLogs(report.LOG, "INFO"), mock.patch("builtins.print") as printed:
                    done = report.main(["--report-dir", tmp])

                with open(os.path.join(printed.call_args[0][0], report.REPORT_MD), encoding="ascii") as handle:
                    text = handle.read()
                self.assertEqual(done, code)
                self.assertIn(status, text.splitlines())


# --- comparison ------------------------------------------------------------

CELL = "codex.openai-compat.ollama.base-url.cell.plain-turn-01"


def record(name: str, version: int = 3) -> Record:
    """The cell's record as the loader reads it from that schema, under one
    id so any two can be compared."""
    header, *lines = _Run.get().built.files[report.CELLS_JSONL].splitlines(keepends=True)
    mine = next(line for line in lines if json.loads(line)["id"] == result(name).entry.spec.id)
    return replace(cells_record.load(rc.as_schema(header + mine, version)).records[0], id=CELL)


Row = Tuple[Optional[str], str]


def rows_of(now: str, then: str, version: int) -> Tuple[List[Row], Optional[str], Optional[str]]:
    """(marker or path, label) per new item, then the lost-coverage and the
    not-covered-now source, of the one cell compared; empty when it is not
    newly broken."""
    broken = compare.compare_cells([record(now)], [record(then, version)], frozenset()).newly_broken
    if not broken:
        return [], None, None
    b = broken[0]
    named = [(i.marker or (i.finding.path if i.finding else None), "" if i.change is None else i.change.value)
             for i in b.new]
    return named, b.lost_coverage, b.uncovered_now


class ComparisonTests(unittest.TestCase):
    def test_a_new_request_error_against_a_covered_cell_of_each_schema(self) -> None:
        for schema in (1, 2, 3):
            older = schema < 3
            label = NOT_RECORDED if older else "regression"
            cut = (None, CUT_SOURCE) if older else (CUT_SOURCE, None)
            rows = [
                ("xlat-ok", [], (None, None)),
                ("xlat-cut", [(CUT_MARKER, label)], cut),
                ("limited", [(LIMIT_MARKER, label)], (None, None)),
                ("held", [(NOT_SENT, label)], (None, None)),
                ("loss-cut", [("/input", "regression"), (CUT_MARKER, label)], cut),
                ("loss-limited", [("/input", "regression"), (LIMIT_MARKER, label)], (None, None)),
                ("loss", [("/input", "regression")], (None, None)),
            ]
            for now, items, (lost, uncovered) in rows:
                with self.subTest(schema, now=now):
                    self.assertEqual(rows_of(now, "xlat-ok", schema), (items, lost, uncovered))

    def test_coverage_lost_for_another_reason_too_stays_lost(self) -> None:
        cut = (CUT_MARKER, NOT_RECORDED)
        rows = [("xlat-cut-failed", [cut], compare.SOURCE_SESSION),
                ("same-cut", [(CHECK_MARKER, "regression"), cut], compare.SOURCE_CHECK)]
        for schema in (1, 2):
            for now, items, source in rows:
                with self.subTest(schema, now=now):
                    self.assertEqual(rows_of(now, "xlat-ok", schema), (items, source, None))

    def test_a_cell_only_an_unanswered_session_uncovers_against_each_schema(self) -> None:
        not_known = "baseline completion not known"
        for then, schema, item, cell, is_lost in (
            ("xlat-ok", 1, NOT_RECORDED, NOT_RECORDED, False), ("xlat-ok", 2, NOT_RECORDED, NOT_RECORDED, False),
            ("xlat-ok", 3, "regression", "regression", True),
            ("loss", 1, NOT_RECORDED, not_known, False), ("loss", 2, NOT_RECORDED, NOT_RECORDED, False),
            ("loss", 3, "regression", "regression", True),
        ):
            with self.subTest(then, schema=schema):
                broken = compare.compare_cells([record("none-left")], [record(then, schema)],
                                               frozenset()).newly_broken

                coverage = (UNANSWERED_SOURCE, None) if is_lost else (None, UNANSWERED_SOURCE)
                self.assertEqual([(b.lost_coverage, b.uncovered_now, b.change) for b in broken], [(*coverage, cell)])
                self.assertEqual([(i.marker, i.change, i.source) for b in broken for i in b.new],
                                 [(UNANSWERED, item, UNANSWERED_SOURCE)])

    def test_the_source_of_an_uncovered_cell_names_a_cut_or_an_unfinished_check_first(self) -> None:
        for now, source in (("none-cut", CUT_SOURCE), ("none-unfinished", compare.SOURCE_CHECK),
                            ("none-budget", compare.SOURCE_BUDGET),
                            ("none-400", UNANSWERED_SOURCE), ("none-400-failed", compare.SOURCE_SESSION)):
            with self.subTest(now):
                self.assertEqual(rows_of(now, "xlat-ok", 3)[1:], (source, None))

    def test_the_other_items_keep_the_label_of_the_baselines_coverage(self) -> None:
        limited, cut = (LIMIT_MARKER, NOT_RECORDED), (CUT_MARKER, NOT_RECORDED)
        not_known = "baseline completion not known"
        rows = [
            ("not covered then", "failed", 2, "loss-limited", [("/input", "first coverage"), limited], None),
            ("covered neither time", "failed", 2, "loss-cut",
             [("/input", "not covered in the baseline or now"), cut], None),
            ("finding then", "loss", 2, "other-cut", [("/tools", "regression"), cut], CUT_SOURCE),
            ("completion not known", "loss", 1, "other-cut", [("/tools", not_known), cut], CUT_SOURCE),
        ]
        for name, then, schema, now, items, uncovered in rows:
            with self.subTest(name):
                self.assertEqual(rows_of(now, then, schema), (items, None, uncovered))

    def test_a_request_error_the_baseline_recorded_is_standing(self) -> None:
        d = compare.compare_cells([record("xlat-cut")], [record("xlat-cut")], frozenset())

        self.assertEqual(d.newly_broken, ())
        self.assertEqual([i.marker for i in d.cells[0].standing], [CUT_MARKER])

    def test_a_baseline_that_held_a_request_never_sent_as_an_error_reads_as_not_fixed(self) -> None:
        d = compare.compare_cells([record("held")], [record("limited")], frozenset())

        self.assertEqual(d.newly_fixed, ())
        self.assertEqual([(i.marker, i.change, i.source) for b in d.newly_broken for i in b.new],
                         [(NOT_SENT, compare.Change.REGRESSION, NOT_SENT_SOURCE)])
        control = compare.compare_cells([record("xlat-ok")], [record("limited")], frozenset())
        self.assertEqual([f.cell for f in control.newly_fixed], [CELL])

    def test_a_cell_with_no_baseline_says_so(self) -> None:
        now = [record("loss-cut")]
        alone = compare.compare_cells(now, None, frozenset()).newly_broken
        changed = compare.compare_cells(now, [record("xlat-ok", 2)],
                                        frozenset({compare.cell_model(CELL)})).newly_broken

        for name, broken in (("no baseline", alone), ("model changed", changed)):
            with self.subTest(name):
                self.assertEqual([i.change for i in broken[0].new], [compare.Change.NO_BASELINE] * 2)


class RenderedTests(BaselineCase):
    def kept_as(self, schema: int) -> str:
        kept = self.kept(full_run(front_proxy()))
        path = os.path.join(kept, report.CELLS_JSONL)
        with open(path, encoding="ascii") as handle:
            text = handle.read()
        with open(path, "w", encoding="ascii") as handle:
            handle.write(rc.as_schema(text, schema))
        return kept

    def test_each_row_carries_its_own_label_and_the_header_says_what_is_missing(self) -> None:
        loss = rc.recorded("request-leg-plant")
        now = front_proxy(c3={"request_errors": CUT}, c4={"request_errors": {"rate-limited": 1}},
                          c5={"request_errors": CUT, "health": loss}, c7={"not_sent": 1})
        run_dir = self.current(full_run(now))
        ids = [mdtext.esc(p.cell_id) for p in now]
        for schema in (2, 3):
            with self.subTest(schema):
                self.fresh()
                text = self.report_md(run_dir, self.kept_as(schema))

                older = schema == 2
                label = NOT_RECORDED if older else "regression"
                self.assertEqual(table_rows(text, "Lane verdict")[FP],
                                 ["partial", "16 of 18", "PASS 14, FINDING 4", "5", "0", "0"])
                self.assertEqual({(row[0], row[6], row[7], row[-1]) for row in section_rows(text, "## New findings")}, {
                    (ids[3], "-", CUT_SOURCE, label),
                    (ids[3], "marker request-error network-error", CUT_SOURCE, label),
                    (ids[4], "marker request-error rate-limited", "a request failed at the client (rate-limited)",
                     label),
                    (ids[5], "-", CUT_SOURCE, label),
                    (ids[5], "marker request-error network-error", CUT_SOURCE, label),
                    (ids[5], "responses->openai-responses / request / changed / /input",
                     "routectl: undeclared change", "regression"),
                    (ids[7], "marker request-not-sent", NOT_SENT_SOURCE, label),
                })
                broken = section(text, "### Newly broken cells").splitlines()
                gone = "not covered now" if older else "lost coverage"
                self.assertIn(f"- {ids[3]}: PASS -> FINDING; 1 new; {gone}, source {CUT_SOURCE}; {label}", broken)
                mixed = (f"2 new (1 regression, 1 {NOT_RECORDED}); not covered now, source {CUT_SOURCE} "
                         f"({NOT_RECORDED})" if older else f"2 new; lost coverage, source {CUT_SOURCE}; regression")
                self.assertIn(f"- {ids[5]}: PASS -> FINDING; {mixed}", broken)
                header = text[:text.index("## Changes")]
                self.assertEqual(report.BASELINE_EARLIER_LINE in header, older)
                self.assertNotIn(report.BASELINE_V1_LINE, header)

    def test_an_error_kept_from_a_stopped_session_is_shown_there(self) -> None:
        now = front_proxy(c3={"request_errors": CUT, "state": CellState.TIMEOUT, "stopped_evidence": True,
                              "driver_rc": None})

        text = self.report_md(self.current(now), None)

        rows = section_rows(text, UNCOUNTED)
        self.assertEqual(ids_in(section(text, UNCOUNTED), now), [3])
        self.assertEqual([(row[6], row[7]) for row in rows], [("marker request-error network-error", CUT_SOURCE)])


if __name__ == "__main__":
    unittest.main()
