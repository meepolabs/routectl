"""The counts, failed attempts, answering targets and translated-route notes
report.md shows, and that none of them changes a result.

Every cell comes from report_cells: the real ledger writer and evidence
writer over a usage.json in the daemon's shape.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Callable, Dict, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_completion import section_rows  # noqa: E402
from test_evidence import STATUS_SRC, _rust_struct_fields  # noqa: E402
from test_report import GENERATED, PERMISSION_403  # noqa: E402
from test_report_baseline import section  # noqa: E402
from test_report_use import table_rows  # noqa: E402
from test_request_errors import FINISHED, build, health, same, translated  # noqa: E402

import classify  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
import traffic  # noqa: E402
from classify import CellResult  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

COUNTS = "Counts shown only"
ATTEMPTS = "## Failed attempts"
NOTE = "PASS does not prove that the content is right"
ANYWAY = "the session was answered anyway, by "
OLLAMA = mdtext.esc("openai-compat.ollama")
NOT_LINKED = "the evidence does not link a failed attempt to its request"
SHOWN = tuple(name for name, _ in traffic.TOTALS_COUNTS + traffic.OBSERVATION_COUNTS)

# Every field of the two usage structs that is not shown as a count.
NOT_SHOWN: Dict[str, Dict[str, Tuple[str, ...]]] = {
    "UsageTotals": {
        "decides a result": ("requests", "errors", "errors_by_class"),
        "token column": ("input_tokens", "output_tokens", "reasoning_tokens", "cache_read_billed",
                         "cache_write_tokens"),
    },
    "WindowObservation": {"decides a result": ("complete",), "window bound": ("from_ms", "to_ms")},
}


def error(status: int, body: str = '{"error":"planted"}', kind: str = "openai-compat") -> str:
    return rc.error_line(kind, status, body)


def unauthorized(kind: str = "anthropic") -> Tuple[str, ...]:
    return (error(401, kind=kind),)


class Built:
    def __init__(self, plans: Sequence[CellPlan]) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            self.built = build(os.path.join(tmp, "run"), plans)
        self.text = self.built.files[report.REPORT_MD]
        self.results: Dict[str, CellResult] = {r.entry.spec.model: r for r in self.built.results}

    def counts(self) -> Dict[str, List[str]]:
        return table_rows(self.text, COUNTS)

    def attempts(self) -> Dict[str, List[str]]:
        """{model: the row after the cell id, unescaped}."""
        rows = {row[0]: [c.replace("\\", "") for c in row[1:]] for row in section_rows(self.text, ATTEMPTS)}
        return {m: rows[mdtext.esc(r.entry.spec.id)] for m, r in self.results.items()
                if mdtext.esc(r.entry.spec.id) in rows}

    def detail(self, model: str) -> str:
        rows = table_rows(self.text, "Cells")
        return rows[mdtext.esc(self.results[model].entry.spec.id)][-1].replace("\\", "")

    def judged(self) -> Tuple[object, ...]:
        """Everything a count must not change."""
        verdict = section(self.text, "## Lane verdict")
        return (self.built.complete, self.built.files[report.CELLS_JSONL].splitlines()[1:], verdict,
                [(r.outcome, r.reason, r.markers, r.findings) for r in self.built.results])


@unittest.skipUnless(os.path.isdir(STATUS_SRC), "crates/ absent: no source to weld against")
class WeldTests(unittest.TestCase):
    def test_every_field_of_the_usage_structs_is_placed_once(self) -> None:
        rows = [("UsageTotals", "usage.rs", traffic.TOTALS_COUNTS),
                ("WindowObservation", "usage_health.rs", traffic.OBSERVATION_COUNTS)]
        for struct, source, shown in rows:
            with self.subTest(struct):
                placed = [name for name, _ in shown] + [n for names in NOT_SHOWN[struct].values() for n in names]

                self.assertEqual(sorted(placed), sorted(_rust_struct_fields(os.path.join(STATUS_SRC, source), struct)))


class CountsTests(unittest.TestCase):
    def test_each_count_at_one_changes_its_row_and_no_result(self) -> None:
        zero = Built([same("a"), translated("b")])
        base = {name: row for name, row in zero.counts().items() if name != "ok"}
        self.assertEqual({tuple(row[1:]) for row in base.values()}, {("0", "0", "-")})
        for name in SHOWN:
            with self.subTest(name):
                # One answered request already counts; the others start at 0.
                value = 2 if name == "ok" else 1
                targets = (("p", "m", 2, 0),) if name == "ok" else None

                one = Built([same("a"), translated("b", counts={name: value}, targets=targets)])

                changed = {n for n, row in one.counts().items() if row != zero.counts()[n]}
                self.assertEqual(changed, {name})
                self.assertEqual(one.counts()[name][1:], ["3", "2", "anthropic-api, " + OLLAMA]
                                 if name == "ok" else ["1", "1", OLLAMA])
                self.assertEqual(one.judged(), zero.judged())

    def test_the_rows_are_always_there_in_one_order(self) -> None:
        nothing = Built([same("none", state=CellState.NOT_RUN, reason="held", detail="seat")])

        self.assertEqual(tuple(nothing.counts()), SHOWN)
        self.assertEqual(tuple(Built([same("a")]).counts()), SHOWN)

    def test_a_count_sums_over_cells_and_names_each_lane_once(self) -> None:
        got = Built([same("a", counts={"field_repairs": 2}), same("b", counts={"field_repairs": 3}), translated("c")])

        self.assertEqual(got.counts()["field_repairs"][1:], ["5", "2", "anthropic-api"])

    def test_the_cells_left_out_are_named_and_not_counted(self) -> None:
        repaired = {"field_repairs": 1}
        stopped = same("stopped", counts=repaired, state=CellState.TIMEOUT, stopped_evidence=True, driver_rc=None)
        broken = same("broken", counts=repaired, health_status="absent")
        held = same("held", state=CellState.NOT_RUN, reason="held", detail="seat")
        got = Built([same("a", counts=repaired), stopped, broken, held])

        self.assertEqual(got.counts()["field_repairs"][1:], ["1", "1", "anthropic-api"])
        body = section(got.text, "## " + COUNTS)
        for kind, plan in (("stopped", stopped), ("no readable evidence", broken)):
            self.assertIn(f"Left out, {kind}: 1 ({mdtext.esc(plan.cell_id)})", body.splitlines())
        self.assertIn("Left out, not run: 1", body.splitlines())
        self.assertIn("missing_terminals counts every attempt of a request, so it can include an attempt that a "
                      "fallback recovered", body)


Edit = Callable[[dict], None]


def _set(block: str, key: str, value: object) -> Edit:
    return lambda data: data[block].update({key: value})


def _group(**fields: object) -> Edit:
    return lambda data: data["groups"][0].update(fields)


class UnreadableTests(unittest.TestCase):
    def test_a_missing_or_malformed_value_is_snapshot_shape(self) -> None:
        rows: List[Tuple[str, Edit]] = []
        for block, names in (("totals", traffic.TOTALS_COUNTS), ("observation", traffic.OBSERVATION_COUNTS)):
            rows += [(f"{name} missing", lambda data, b=block, n=name: data[b].pop(n)) for name, _ in names]
            rows += [(f"{name} {value!r}", _set(block, name, value)) for name, _ in names for value in (-1, True, "0")]
        rows += [
            ("groups missing", lambda data: data.pop("groups")), ("groups an object", lambda d: d.update(groups={})),
            ("a group a string", lambda d: d.update(groups=["p"])),
            ("no group for the request", lambda d: d.update(groups=[])),
            ("group ok below the total", _group(ok=0)), ("group errors above the total", _group(errors=1)),
            ("group ok a boolean", _group(ok=True)), ("provider a number", _group(provider=1)),
            ("model a list", _group(model=[])), ("provider missing", lambda d: d["groups"][0].pop("provider")),
        ]
        plans = []
        for n, (_, edit) in enumerate(rows):
            doc = json.loads(rc.usage_text())
            edit(doc["data"])
            plans.append(same(f"bad-{n}", extra_files={"usage.json": json.dumps(doc)}))
        null = json.loads(rc.usage_text(targets=[(None, None, 1, 0)]))
        got = Built(plans + [same("good"), same("null", extra_files={"usage.json": json.dumps(null)})])

        self.assertEqual([got.results[m].outcome for m in ("good", "null")], [Outcome.PASS] * 2)
        for (name, _), plan in zip(rows, plans):
            with self.subTest(name):
                bad = got.results[plan.model]
                self.assertEqual((bad.outcome, bad.reason), (Outcome.INCOMPLETE, "snapshot-shape"))
                self.assertTrue((bad.detail or "").startswith("usage.json "), bad.detail)


class TranslatedRouteTests(unittest.TestCase):
    def test_only_a_pass_checked_on_a_translated_route_carries_the_note(self) -> None:
        def on(*lanes: Tuple[str, str, int]) -> str:
            def edit(data: dict) -> None:
                row = data["wire_check"]["checks"][0]
                data["wire_check"]["checks"] = [dict(row, lane=lane, outcome=o, count=n) for lane, o, n in lanes]
            return rc.edited_health("clean-control", edit)

        untranslated, other = ("anthropic->anthropic-api", "clean", 1), ("anthropic->openai-compat", "clean", 1)
        rows = [
            ("untranslated", same("untranslated", health=on(untranslated)), Outcome.PASS, False),
            ("translated", same("translated", health=on(other)), Outcome.PASS, True),
            ("both", same("both", health=on(untranslated, other)), Outcome.PASS, True),
            ("not-run-there", same("not-run-there", health=on(untranslated, (other[0], "clean", 0))),
             Outcome.PASS, False),
            ("no-dialect", same("no-dialect", health=on(("anthropic->bedrock-converse", "clean", 1))),
             Outcome.PASS, True),
            ("finding", translated("finding", FINISHED, loss="/input"), Outcome.FINDING, False),
        ]
        got = Built([plan for _, plan, _, _ in rows])
        for name, _, outcome, noted in rows:
            with self.subTest(name):
                self.assertEqual(got.results[name].outcome, outcome)
                self.assertEqual(NOTE in got.detail(name), noted)

    def test_the_lane_verdict_legend_states_the_limit(self) -> None:
        legend = section(Built([same("a")]).text, "## Lane verdict")

        self.assertIn("neither PASS nor clean proves that the content is right there; a reply cut after its finish "
                      "reason leaves no trace there", legend)


ONE_FAILED = (error(500),)
FIRST, SECOND = (("pa", "ma", 1, 0),), (("pb", "mb", 1, 0),)


class FailedAttemptsTests(unittest.TestCase):
    def test_a_recovered_attempt_shows_and_changes_no_result(self) -> None:
        good = Built([translated("x", targets=FIRST)])
        self.assertEqual(section(good.text, ATTEMPTS).splitlines()[-1:], ["- none"])
        for name, targets, answered in (("retried", FIRST, "provider pa model ma (1)"),
                                        ("other target", SECOND, "provider pb model mb (1)")):
            with self.subTest(name):
                got = Built([translated("x", errors=ONE_FAILED, targets=targets)])

                self.assertEqual(got.attempts()["x"], ["PASS", "500 openai-compat x 1",
                                                       "yes: 1 answered, 0 ended in an error", answered, "0"])
                self.assertEqual(got.judged(), good.judged())

    def test_attempts_are_counted_by_status_and_kind(self) -> None:
        got = Built([translated("x", errors=(error(500), error(429), error(500), error(500, kind="gemini")))])

        self.assertEqual(got.attempts()["x"][1], "500 gemini x 1, 429 openai-compat x 1, 500 openai-compat x 2")

    def test_every_answering_target_is_listed_and_no_other(self) -> None:
        targets = (("pb", "mb", 1, 0), ("pa", "ma", 2, 0), ("pc", "mc", 0, 1), (None, None, 1, 0))
        got = Built([translated("x", errors=ONE_FAILED, ok=4, request_errors={"server-error": 1}, targets=targets)])

        self.assertEqual(got.attempts()["x"][3], "target not recorded (1), provider pa model ma (2), "
                                                 "provider pb model mb (1)")

    def test_a_cell_with_an_unanswered_request_calls_no_attempt_recovered(self) -> None:
        limited = {"rate-limited": 1}
        rows = [
            ("error", {"request_errors": limited}, "no: 1 answered, 1 ended in an error; " + NOT_LINKED),
            ("left", {"disconnected": 1}, "no: 1 answered, 0 ended in an error, 1 ended when the client "
                                          "disconnected; " + NOT_LINKED),
            ("cancelled", {"cancelled": 2}, "no: 1 answered, 0 ended in an error, 2 cancelled; " + NOT_LINKED),
            ("nothing", {"ok": 0, "request_errors": limited}, "no: 0 answered, 1 ended in an error; " + NOT_LINKED),
        ]
        got = Built([translated(name, errors=ONE_FAILED, **kw) for name, kw, _ in rows])
        for name, _, text in rows:
            with self.subTest(name):
                self.assertEqual(got.attempts()[name][2], text)

    def test_a_repair_shows_beside_the_attempt_and_a_stopped_cell_is_listed(self) -> None:
        got = Built([translated("repaired", errors=(error(400),), counts={"field_repairs": 1}),
                     translated("stopped", errors=ONE_FAILED, state=CellState.TIMEOUT, stopped_evidence=True,
                                driver_rc=None)])

        self.assertEqual([got.attempts()[m][-1] for m in ("repaired", "stopped")], ["1", "0"])
        self.assertEqual(got.attempts()["stopped"][0], "TIMEOUT")

    def test_the_section_says_what_the_evidence_cannot_show(self) -> None:
        body = section(Built([same("a")]).text, ATTEMPTS)

        self.assertIn("A failure without an HTTP status (a connection that failed or was cut, a timeout) leaves no "
                      "row here", body)
        self.assertIn("not what routectl did next", body)


class RecoveredRefusalTests(unittest.TestCase):
    def test_a_recovered_and_an_unrecovered_refusal_read_differently_and_both_stay(self) -> None:
        auth = {"auth": 1}
        access = '{"error":{"message":"bedrock access denied (AccessDeniedException)"}}'
        rows: List[Tuple[str, CellPlan, Outcome, str, str, Optional[str]]] = [
            ("recovered", same("recovered", errors=unauthorized(), targets=SECOND), Outcome.FAILED, "credential",
             "upstream 401 anthropic", ANYWAY + "provider pb model mb (1)"),
            ("unrecovered", same("unrecovered", errors=unauthorized(), ok=0, request_errors=auth), Outcome.FAILED,
             "credential", "upstream 401 anthropic", None),
            ("some-answered", same("some-answered", errors=unauthorized(), request_errors=auth,
                                   targets=(("pa", "ma", 0, 1), ("pb", "mb", 1, 0))), Outcome.FAILED, "credential",
             "upstream 401 anthropic", "some requests were answered, by provider pb model mb (1); " + NOT_LINKED),
            ("permission", same("permission", errors=(error(403, PERMISSION_403, "anthropic"),), targets=SECOND),
             Outcome.FAILED, "permission", "upstream 403 anthropic", ANYWAY + "provider pb model mb (1)"),
            ("no-access", replace(same("no-access", errors=(error(403, access, "bedrock"),), targets=SECOND),
                                  lane="bedrock-invoke"), Outcome.NOT_RUN, "model-access", "upstream 403 bedrock",
             ANYWAY + "provider pb model mb (1)"),
        ]
        got = Built([plan for _, plan, *_ in rows])
        for name, _, outcome, reason, refusal, answered in rows:
            with self.subTest(name):
                result, detail = got.results[name], got.detail(name)

                self.assertEqual((result.outcome, result.reason), (outcome, reason))
                self.assertIn(refusal, detail)
                if answered is None:
                    self.assertNotIn("answered anyway", detail)
                    self.assertNotIn("some requests were answered", detail)
                else:
                    self.assertIn(answered, detail)

    def test_an_answered_cell_with_no_refusal_says_nothing_of_it(self) -> None:
        self.assertNotIn("answered anyway", Built([translated("x", errors=ONE_FAILED)]).detail("x"))


class ContainerTextTests(unittest.TestCase):
    KEY = "sk-" + "ant-api03-" + "Q" * 40

    def test_names_are_escaped_and_reach_the_scrub_check(self) -> None:
        targets = (("p|x", "[m](http://h.example)", 1, 0),)
        stopped = translated("stopped", errors=ONE_FAILED, targets=(("ps", "ms", 1, 0),), state=CellState.TIMEOUT,
                             stopped_evidence=True, driver_rc=None)
        got = Built([translated("x", errors=(error(500, kind="k|d"),), targets=targets), stopped])

        row = next(line for line in section(got.text, ATTEMPTS).splitlines() if "k\\|d" in line)
        self.assertIn(mdtext.esc("p|x"), row)
        self.assertIn(mdtext.esc("[m](http://h.example)"), row)
        self.assertLessEqual({"p|x", "[m](http://h.example)", "k|d", "ps", "ms"}, set(got.built.raw_texts))

    def test_a_key_shaped_model_name_stops_the_report(self) -> None:
        for name, model, published in (("plain", "ma", True), ("key", self.KEY, False)):
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                rc.build_run(tmp, [translated("x", errors=ONE_FAILED, targets=(("pa", model, 1, 0),))])
                got = report.build(tmp, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
                if published:
                    report.publish(tmp, "20261225T000000Z", got.files, got.raw_texts)
                    continue

                with self.assertRaises(report.Unpublishable):
                    report.publish(tmp, "20261225T000000Z", got.files, got.raw_texts)


if __name__ == "__main__":
    unittest.main()
