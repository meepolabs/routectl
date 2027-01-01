"""report.py and classify.py over run directories built by the real writers.

Every run.json here comes from ledger.RunLedger and every .cell-evidence/
from scripts/drivers/lib/cell_evidence.py (see report_cells.py). The
planted-drop health snapshots are the ones RECORDED from a real hermetic
daemon by planted_drop.test.sh --record, copied byte for byte.

Upstream error samples and where each comes from:
  Bedrock 403   the evidence never holds the AWS body: routectl replaces a
                Bedrock 403 body with its own string before the DEBUG line
                (crates/routectl-providers/src/aws_error.rs,
                access_denied_message / sanitized_debug_body), naming the AWS
                type and any credential reason. The strings are loaded from
                crates/routectl-providers/tests/fixtures/bedrock_403_detail_strings.json,
                which a Rust test asserts byte-equal to that rendering of the
                recorded captures. Status 403 AccessDeniedException per
                https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html
  Mantle 404    the Mantle Anthropic vocabulary answers with the Anthropic
                error envelope; shape and not_found_error quoted from
                https://platform.claude.com/docs/en/api/errors ("The
                requested resource could not be found."); 404
                ResourceNotFound per
                https://docs.aws.amazon.com/bedrock/latest/userguide/troubleshooting-api-error-codes.html
  400 invalid   {"message":"The provided model identifier is invalid."},
  model id      recorded from bedrock-runtime and kept in
                crates/routectl-router/tests/fixtures/bedrock_validation_capture.json
                (supp-bad-model-id)
  400 data      the recorded Invoke body in
  retention     crates/routectl-router/tests/fixtures/rejections/bedrock/data-retention-mode-unavailable-invoke.json
  400 Mantle    the recorded Mantle chat completions body in
  route         crates/routectl-router/tests/fixtures/rejections/openai-compat/model-unsupported-on-route-control-mantle.json;
                its near-misses are recorded Mantle 400s from the same folders
  400 other     {"__type":"com.amazon.coral.validate#ValidationException",
                "message":"The parameter response_schema is not supported
                for this model."} from
                crates/routectl-router/src/router/learn_capture_tests.rs;
                a ValidationException that mentions "model" yet is a wire
                result, not a refusal
  401 / 403     Anthropic envelope types authentication_error /
  non-Bedrock   permission_error from
                https://platform.claude.com/docs/en/api/errors
  Bedrock 401   NotAuthorized, HTTP Status Code 401, per
                https://docs.aws.amazon.com/bedrock/latest/APIReference/CommonErrors.html;
                the rule keys on status alone, so the body in that test (the
                Anthropic 401 envelope) is not asserted on
  429 / 422     bodies a wire-watch run recorded in upstream_errors.jsonl:
                Bedrock Converse "Too many tokens, please wait before
                trying again." (ThrottlingException, HTTP 429, per
                https://docs.aws.amazon.com/bedrock/latest/userguide/troubleshooting-api-error-codes.html),
                NVIDIA NIM's 429 problem body, and NIM's 422 "input rejected
                by content safety screening"
"""

from __future__ import annotations

import ast
import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from datetime import datetime, timedelta, timezone
from dataclasses import replace
from typing import Any, Dict, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from test_evidence import _rust_struct_fields  # noqa: E402
from report_cells import CellPlan, plant  # noqa: E402

import cells_record  # noqa: E402
import kept_trace  # noqa: E402  (drivers/lib is on the path through evidence)
import classify  # noqa: E402
import evidence  # noqa: E402
import matrix  # noqa: E402
import legs  # noqa: E402
import mdtext  # noqa: E402
import refusal  # noqa: E402
import report  # noqa: E402
import set_apart  # noqa: E402
import traffic  # noqa: E402
import ledger  # noqa: E402
from ledger import CellState, Outcome, RunStop, Tokens  # noqa: E402

SCRUB = os.path.join(rc.REPO, "scripts", "scrub-fixture.sh")
GENERATED = "2026-10-12T18:00:00Z"
CORE_WIRE_CHECK = os.path.join(rc.REPO, "crates", "routectl-core", "src", "wire_check")
CAPTURE_FIXTURES = os.path.join(rc.REPO, "scripts", "capture_fixtures.sh")
CAPTURE_DRIVER = os.path.join(rc.REPO, "scripts", "capture_driver.sh")
DRIVERS_DIR = os.path.join(rc.REPO, "scripts", "drivers")
STATUS_HEALTH = os.path.join(rc.REPO, "crates", "routectl-cli", "src", "handlers", "status", "health.rs")

# One /status/health learned row in the daemon's current shape. The recorded
# snapshots learn nothing, so this is the only row the classifier reads; its
# key set is welded to the daemon's DTO below.
LEARNED_ROW = {
    "state_key": "mock#planted-upstream", "capability_key": "web_search", "verdict": "broken",
    "signal_tier": "self-identifying", "observations": 1, "phase": "f1", "source": "live",
    "last_seen_ms": 1, "action": "route_away", "layer": "learned", "overrode_layer": None,
    "age_ms": 0, "expires_at_ms": 2, "value": None, "ceiling": None, "ceiling_usable": None,
}

DETAIL_STRINGS = os.path.join(rc.REPO, "crates", "routectl-providers", "tests", "fixtures",
                              "bedrock_403_detail_strings.json")


def bedrock_403(name: str = "model_access") -> str:
    """The DEBUG body routectl renders for a Bedrock 403 of kind `name`."""
    if not os.path.isfile(DETAIL_STRINGS):
        raise unittest.SkipTest("crates/ absent: no rendered 403 strings to load")
    with open(DETAIL_STRINGS, encoding="utf-8") as handle:
        return json.load(handle)["strings"][name]


REJECTIONS = os.path.join(rc.REPO, "crates", "routectl-router", "tests", "fixtures", "rejections")


def recorded_rejection(name: str) -> str:
    """The upstream body of a recorded rejection fixture, `<folder>/<name>`."""
    path = os.path.join(REJECTIONS, name + ".json")
    if not os.path.isfile(path):
        raise unittest.SkipTest("crates/ absent: no recorded rejections to load")
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)["body"]


MANTLE_404 = '{"type":"error","error":{"type":"not_found_error","message":"The requested resource could not be found."}}'
INVALID_MODEL_400 = '{"message":"The provided model identifier is invalid."}'
SCHEMA_400 = (
    '{"__type":"com.amazon.coral.validate#ValidationException",'
    '"message":"The parameter response_schema is not supported for this model."}'
)
AUTH_401 = '{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}'
PERMISSION_403 = '{"type":"error","error":{"type":"permission_error","message":"you do not have permission"}}'
THROTTLED_429 = '{"message":"Too many tokens, please wait before trying again."}'
NIM_429 = '{"status":429,"title":"Too Many Requests"}'
CONTENT_SCREENING_422 = '{"error":{"message":"input rejected by content safety screening"}}'
NIM_LANE = "openai-compat.nim"


def _with_loss(data: dict) -> None:
    data["wire_check"] = rc.recorded_doc("request-leg-plant")["data"]["wire_check"]


RING_LANE = "responses->openai-responses"


def ring_health(counters: Sequence[Tuple[str, int]], retained: Sequence[Tuple[str, int]], lane: str = RING_LANE,
                counter_lane: Optional[str] = None) -> str:
    """request-leg-plant with its loss counters and retained loss findings
    replaced: `counters` are (path_class, count) rows, `retained` are
    (path_class, how many findings) with one distinct indexed path each,
    the shape a long tool session leaves once the daemon's 128-entry
    finding ring is full."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        template = wc["loss_findings"][0]
        wc["loss"] = [dict(wc["loss"][0], lane=counter_lane or lane, path_class=cls, count=n)
                      for cls, n in counters]
        wc["loss_findings"] = [dict(template, lane=lane, path_class=cls, path=f"/input/{i}/name")
                               for cls, n in retained for i in range(n)]

    return rc.edited_health("request-leg-plant", edit)


KEY_FILE_NAME = "bedrock-api-key.us-west-2"


def converse(**kw: Any) -> CellPlan:
    base = CellPlan(driver="claude-code-print.sh", ingress="anthropic", lane="bedrock-converse",
                    health=rc.recorded("clean-control"), key_file=KEY_FILE_NAME)
    return replace(base, **kw)


class RunCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.fresh()

    def fresh(self) -> None:
        """A new, empty run dir: one per subTest."""
        self.run_dir = tempfile.mkdtemp(prefix="run-", dir=self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def build(self, plans: Sequence[CellPlan], key_dir: Optional[str] = None, **kw: object) -> report.Built:
        rc.build_run(self.run_dir, plans, **kw)  # type: ignore[arg-type]
        ctx = report.context(rc.PATHS, key_dir)
        return report.build(self.run_dir, rc.PATHS, ctx, GENERATED)

    def one(self, plan: CellPlan, key_dir: Optional[str] = None) -> classify.CellResult:
        return self.build([plan], key_dir).results[0]

    def records(self, built: report.Built) -> Tuple[cells_record.Record, ...]:
        return cells_record.load(built.files[report.CELLS_JSONL]).records

    def findings(self, built: report.Built) -> List[Tuple[str, cells_record.FindingRecord]]:
        """(cell id, finding) for every finding cells.jsonl records."""
        return [(r.id, f) for r in self.records(built) for f in r.findings]


class RecordedPlantTests(RunCase):
    def test_request_leg_plant_yields_one_request_row(self) -> None:
        built = self.build([plant("request-leg-plant")])

        rows = self.findings(built)

        self.assertEqual([(f.lane, f.leg, f.path_class, f.path) for _, f in rows],
                         [("responses->openai-responses", "request", "changed", "/input")])
        self.assertEqual([f.count for f in built.results[0].findings], [1])

    def test_a_response_leg_finding_keeps_its_leg(self) -> None:
        health = rc.edited_health("request-leg-plant", rc.response_leg_finding)

        rows = self.findings(self.build([plant("request-leg-plant", health=health)]))

        self.assertEqual([(f.lane, f.leg, f.path) for _, f in rows],
                         [("responses->openai-responses", "response", "/output/0/status")])

    def test_clean_control_passes_with_no_rows(self) -> None:
        built = self.build([plant("clean-control")])

        self.assertEqual(self.findings(built), [])
        self.assertTrue(built.complete)
        self.assertIn("| PASS |", built.files[report.REPORT_MD])

    def test_planted_cells_are_findings_despite_the_rig_refusal_exit(self) -> None:
        result = self.one(plant("request-leg-plant", rc=5))

        self.assertEqual(result.outcome, Outcome.FINDING)

    def test_a_refused_capture_leaves_every_leg_uncaptured(self) -> None:
        result = self.one(plant("request-leg-plant"))

        self.assertEqual(result.legs, (False, False, False, False))


class IncompleteEvidenceTests(RunCase):
    def assert_incomplete(self, plan: CellPlan, reason: str) -> None:
        built = self.build([plan])
        result = built.results[0]
        self.assertEqual((result.outcome, result.reason), (Outcome.INCOMPLETE, reason))
        self.assertFalse(built.complete)
        self.assertIn("Status: INCOMPLETE", built.files[report.REPORT_MD])

    def test_missing_health_json_is_incomplete(self) -> None:
        self.assert_incomplete(plant("clean-control", health_status="http 500"), "artifact-missing")

    def test_unknown_health_schema_version_is_incomplete(self) -> None:
        doc = rc.recorded_doc("clean-control")
        doc["schema_version"] = doc["schema_version"] + 1
        self.assert_incomplete(plant("clean-control", health=json.dumps(doc)), "snapshot-schema")

    def test_truncated_health_json_is_incomplete(self) -> None:
        text = rc.recorded("clean-control")
        self.assert_incomplete(plant("clean-control", health=text[: len(text) // 2]), "artifact-corrupt")

    def test_no_evidence_directory_is_incomplete(self) -> None:
        self.assert_incomplete(plant("clean-control", health=None), "no-evidence")

    def test_a_run_with_no_check_rows_is_not_a_pass(self) -> None:
        def no_checks(data: dict) -> None:
            data["wire_check"]["checks"] = []

        self.assert_incomplete(plant("clean-control", health=rc.edited_health("clean-control", no_checks)), "wire-check")

    def test_only_zero_count_clean_checks_is_not_a_pass(self) -> None:
        def zero_checks(data: dict) -> None:
            data["wire_check"]["checks"] = [dict(data["wire_check"]["checks"][0], count=0)]

        self.assert_incomplete(plant("clean-control", health=rc.edited_health("clean-control", zero_checks)),
                               "wire-check")

    def test_retained_findings_the_loss_counters_do_not_cover_are_incomplete(self) -> None:
        cases = [
            ("counter-below-retained", [("missing", 1)], [("missing", 2)], "1 losses counted, 2 findings retained"),
            ("retained-without-counter", [], [("missing", 1)], "0 losses counted, 1 findings retained"),
            ("zero-counter", [("missing", 0)], [("missing", 1)], "0 losses counted, 1 findings retained"),
            ("one-class-short-other-over", [("missing", 200), ("added", 4)], [("missing", 128), ("added", 5)],
             "204 losses counted, 133 findings retained"),
        ]
        for name, counters, retained, detail in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plant("request-leg-plant", health=ring_health(counters, retained))])
                result = built.results[0]
                self.assertEqual((result.outcome, result.reason, result.detail),
                                 (Outcome.INCOMPLETE, "findings-truncated", detail + " (ring or window)"))
                self.assertFalse(built.complete)

    def test_a_path_outside_the_daemon_pointer_grammar_is_incomplete(self) -> None:
        hostile = (
            "/x_www.evil.com/login", "/[x](https://evil.example)", "/a b", "/\x1b]8;;x\x07", "x",
            "/", "//a", "/" + "a" * 33, "/a" * 9, "/$schema", "/-a", "/" + "1" * 21,
        )
        for path in hostile:
            with self.subTest(path):
                self.fresh()

                def plant_path(data: dict) -> None:
                    data["wire_check"]["loss_findings"][0]["path"] = path

                self.assert_incomplete(
                    plant("request-leg-plant", health=rc.edited_health("request-leg-plant", plant_path)),
                    "snapshot-shape")

    def test_paths_inside_the_daemon_pointer_grammar_are_read(self) -> None:
        for path in ("/temperature", "/system_fingerprint", "", "/tools/0/input_schema/properties/*",
                     "/tools/12/input_schema/$defs/*/$ref", "/a" * 8, "/" + "a" * 32):
            with self.subTest(path):
                self.assertTrue(classify.is_wire_path(path))

    def test_an_unknown_path_class_is_incomplete_not_a_finding(self) -> None:
        def odd_class(data: dict) -> None:
            data["wire_check"]["loss_findings"][0]["path_class"] = "vanished"

        self.assert_incomplete(plant("request-leg-plant", health=rc.edited_health("request-leg-plant", odd_class)),
                               "snapshot-shape")

    def test_a_bound_stopped_or_unfinished_cell_makes_the_run_incomplete(self) -> None:
        plans = [
            plant("clean-control"),
            CellPlan(driver="codex.sh", ingress="openai-responses", lane="anthropic-api", state=CellState.TIMEOUT),
            CellPlan(driver="pi-chat.sh", ingress="openai", lane="anthropic-api", state=CellState.RUNNING),
        ]
        built = self.build(plans)

        self.assertFalse(built.complete)
        text = built.files[report.REPORT_MD]
        self.assertIn("- 1 cell(s) TIMEOUT", text)
        self.assertIn("- 1 cell(s) INCOMPLETE", text)

    def test_run_json_from_another_cells_tsv_makes_the_run_incomplete(self) -> None:
        current = rc.matrix.run_inputs(rc.PATHS)
        stale = replace(current, cells_sha256="0" * 64)

        built = self.build([plant("clean-control")], inputs=stale)

        self.assertFalse(built.complete)
        self.assertIn("different `cells.tsv`", built.files[report.REPORT_MD])


class RingOverflowTests(RunCase):
    """The daemon bumps rc_wire_loss_total{lane,path_class} and pushes one
    finding per loss into a ring that keeps the newest 128 per kind
    (crates/routectl-router/src/wire_check_state.rs), so a long session's
    counters run past its retained findings."""

    def test_counters_past_the_retained_findings_are_a_finding_whose_totals_match_the_counters(self) -> None:
        health = ring_health([("missing", 200), ("added", 5)], [("missing", 128), ("added", 5)])

        built = self.build([plant("request-leg-plant", health=health)])

        self.assertEqual(built.results[0].outcome, Outcome.FINDING)
        self.assertEqual({(f.lane, f.path_class) for _, f in self.findings(built)},
                         {(RING_LANE, "missing"), (RING_LANE, "added")})
        totals: Dict[Tuple[str, str], int] = {}
        for f in built.results[0].findings:
            key = (f.lane, f.path_class)
            totals[key] = totals.get(key, 0) + f.count
        self.assertEqual(totals, {(RING_LANE, "missing"): 200, (RING_LANE, "added"): 5})

    def test_each_short_counter_gets_one_unknown_leg_row_without_example_paths(self) -> None:
        other_lane = "chat->openai-compat"
        cases = [
            ("one-class-short", RING_LANE, [("missing", 200), ("added", 5)], [("missing", 128), ("added", 5)],
             [("missing", 72)]),
            ("nothing-retained", RING_LANE, [("missing", 129)], [], [("missing", 129)]),
            ("two-classes-short", RING_LANE, [("missing", 300), ("changed", 40)],
             [("missing", 100), ("changed", 28)], [("changed", 12), ("missing", 200)]),
            ("lane-from-the-counter", other_lane, [("added", 9)], [], [("added", 9)]),
            ("count-at-the-bound", RING_LANE, [("missing", traffic.COUNT_MAX)], [],
             [("missing", 2**32)]),
        ]
        for name, counter_lane, counters, retained, expected in cases:
            with self.subTest(name):
                self.fresh()
                health = ring_health(counters, retained, counter_lane=counter_lane)
                built = self.build([plant("request-leg-plant", health=health)])
                recorded = [(f.lane, f.path_class, f.path) for _, f in self.findings(built)
                            if f.leg == classify.LEG_UNKNOWN]
                counted = [(f.lane, f.path_class, f.count) for f in built.results[0].findings
                           if f.leg == classify.LEG_UNKNOWN]
                self.assertEqual(recorded, [(counter_lane, cls, None) for cls, _ in expected])
                self.assertEqual(counted, [(counter_lane, cls, n) for cls, n in expected])

    def test_a_count_past_the_bound_is_refused(self) -> None:
        def check_count(data: dict) -> None:
            data["wire_check"]["checks"][0]["count"] = 2**32 + 1

        def refusal_count(data: dict) -> None:
            data["wire_check"]["local_refusals"] = [{"lane": RING_LANE, "reason": "tool-pairing", "count": 2**32 + 1,
                                                     "last_seen_unix_secs": 1}]

        cases = [
            ("loss-past-2-32", ring_health([("missing", 2**32 + 1)], []), str(2**32 + 1)),
            ("loss-past-2-53", ring_health([("missing", 2**53 + 1)], []), str(2**53 + 1)),
            ("duplicate-loss-rows-summing-past-the-bound",
             ring_health([("missing", 2**32), ("missing", 2**32)], []), str(2**33)),
            ("checks-past-2-32", rc.edited_health("request-leg-plant", check_count), str(2**32 + 1)),
            ("local-refusals-past-2-32", rc.edited_health("request-leg-plant", refusal_count), str(2**32 + 1)),
        ]
        for name, health, absent in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plant("request-leg-plant", health=health)])
                result = built.results[0]
                self.assertEqual((result.outcome, result.reason), (Outcome.INCOMPLETE, "snapshot-shape"))
                self.assertEqual(self.findings(built), [])
                for text in built.files.values():
                    self.assertNotIn(absent, text)

    def test_counters_matching_the_retained_findings_add_no_overflow_row(self) -> None:
        built = self.build([plant("request-leg-plant", health=ring_health([("missing", 3)], [("missing", 3)]))])

        rows = self.findings(built)

        self.assertEqual([f.leg for _, f in rows], ["request"] * 3)
        self.assertIsNone(built.results[0].detail)

    def test_an_overflow_cell_leaves_the_report_complete_and_names_retained_of_counted(self) -> None:
        overflow = plant("request-leg-plant",
                         health=ring_health([("missing", 200), ("added", 5)], [("missing", 128), ("added", 5)]))

        built = self.build([overflow, plant("clean-control")])

        self.assertTrue(built.complete)
        text = built.files[report.REPORT_MD]
        self.assertIn("Status: COMPLETE", text)
        cells_table = text[text.index("## Cells\n"):]
        row = next(line for line in cells_table.splitlines()
                   if line.startswith("| " + mdtext.esc(overflow.cell_id) + " |"))
        self.assertIn("| FINDING |", row)
        self.assertIn(mdtext.esc("133 of 205 losses detailed (finding ring or status window)"), row)
        new_findings = text[text.index("## New findings\n"):text.index("## Lane verdict\n")]
        self.assertNotIn(f"| {mdtext.esc(RING_LANE)} / unknown / missing / - |", new_findings)
        self.assertIn(f"| {mdtext.esc(RING_LANE)} / request / missing / /input/0/name |", new_findings)
        apart = text[text.index("## Findings set apart\n"):text.index("## Model sources\n")]
        self.assertIn(f"| overflow beside detailed rows | {mdtext.esc(RING_LANE)} / unknown / missing / - | "
                      + mdtext.esc("133 of 205 losses detailed (finding ring or status window)") + " |", apart)

    def test_an_overflow_is_new_unless_its_lane_and_class_also_have_retained_rows(self) -> None:
        cases = [
            ("beside-retained-same-class", ring_health([("missing", 200)], [("missing", 128)]), False),
            ("no-retained-row", ring_health([("missing", 3)], []), True),
            ("retained-other-class-only", ring_health([("missing", 3), ("added", 2)], [("added", 2)]), True),
        ]
        for name, health, new in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plant("request-leg-plant", health=health)])
                result = built.results[0]
                cell = next(k for k in report.compare_run(None, None, built.results,
                                                          set_apart.classifier).cells.cells
                            if k.cell == result.entry.spec.id)
                overflow_new = [i for i in cell.new if i.key.leg == classify.LEG_UNKNOWN]
                overflow_apart = [i for i in cell.apart if i.key.leg == classify.LEG_UNKNOWN]

                self.assertEqual(result.outcome, Outcome.FINDING)
                self.assertEqual((bool(overflow_new), bool(overflow_apart)), (new, not new))

    def test_overflow_counter_labels_outside_the_daemon_vocabulary_are_refused_and_shown_nowhere(self) -> None:
        cases = [
            ("pipe-lane", "responses->x|y", "missing"),
            ("esc-lane", "responses->x\x1b]0;owned\x07", "missing"),
            ("newline-lane", "responses->x\n| forged |", "missing"),
            ("unknown-class", RING_LANE, "vanished|\x1b[31m"),
        ]
        for name, lane, path_class in cases:
            with self.subTest(name):
                self.fresh()

                def hostile(data: dict) -> None:
                    data["wire_check"]["loss"].append({"lane": lane, "path_class": path_class, "count": 7,
                                                       "last_seen_unix_secs": 1})

                health = rc.edited_health("request-leg-plant", hostile)
                self.assertIn(json.dumps(lane)[1:-1], health)
                self.assertIn(json.dumps(path_class)[1:-1], health)
                built = self.build([plant("request-leg-plant", health=health)])
                result = built.results[0]
                self.assertEqual((result.outcome, result.reason), (Outcome.INCOMPLETE, "snapshot-shape"))
                for text in built.files.values():
                    self.assertNotIn("\x1b", text)
                    self.assertNotIn("vanished", text)
                    self.assertNotIn("responses->x", text)
                    self.assertNotIn("forged", text)

    def test_rules_six_and_seven_still_win_over_an_overflow(self) -> None:
        health = ring_health([("missing", 200)], [("missing", 128)])
        cases = [
            ("refusal", converse(health=health, errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),)),
             (Outcome.NOT_RUN, "model-access")),
            ("ingress", plant("request-leg-plant", health=health, trace_ingress="anthropic"),
             (Outcome.FAILED, "ingress")),
        ]
        for name, plan, expected in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plan])
                self.assertEqual((built.results[0].outcome, built.results[0].reason), expected)
                self.assertEqual(self.findings(built), [])


class FindingTests(RunCase):
    def test_a_newly_learned_verdict_is_a_finding(self) -> None:
        self.assertEqual(self.one(plant("clean-control", learned=1)).outcome, Outcome.FINDING)

    def test_a_learned_health_row_is_a_finding(self) -> None:
        def learned(data: dict) -> None:
            data["learned_negatives"] = [dict(LEARNED_ROW)]

        self.assertEqual(self.one(plant("clean-control", health=rc.edited_health("clean-control", learned))).outcome,
                         Outcome.FINDING)

    def learned_rows(self, *verdicts: str) -> str:
        def learned(data: dict) -> None:
            data["learned_negatives"] = [dict(LEARNED_ROW, verdict=v) for v in verdicts]

        return rc.edited_health("clean-control", learned)

    def test_a_verified_only_learned_table_passes(self) -> None:
        result = self.one(plant("clean-control", health=self.learned_rows("verified", "verified")))

        self.assertEqual(result.outcome, Outcome.PASS)

    def test_an_unknown_learned_verdict_is_a_finding(self) -> None:
        result = self.one(plant("clean-control", health=self.learned_rows("suspect")))

        self.assertEqual(result.outcome, Outcome.FINDING)

    def test_mixed_learned_rows_count_only_the_non_verified(self) -> None:
        plan = plant("clean-control", health=self.learned_rows("verified", "broken"))

        result = self.one(plan)

        self.assertEqual([v.verdict for v in result.learned], ["broken"])
        self.assertEqual(result.outcome, Outcome.FINDING)

    def test_a_nonzero_parser_unlocalized_counter_is_a_finding(self) -> None:
        self.assertEqual(self.one(plant("clean-control", unlocalized=2)).outcome, Outcome.FINDING)

    def test_an_unrepaired_rejection_is_a_finding_row(self) -> None:
        def rejected(data: dict) -> None:
            data["wire_check"]["unrepaired_rejections"] = [{
                "lane": "chat->openai-compat", "leg": "request", "path": "/tools", "provenance": "client_unchanged",
                "field_repair_outcome": "unrepaired", "ts_unix_secs": 1,
            }]

        built = self.build([plant("clean-control", health=rc.edited_health("clean-control", rejected))])

        self.assertEqual([(f.path_class, f.leg) for _, f in self.findings(built)], [("unrepaired", "request")])

    def test_a_local_refusal_is_a_finding(self) -> None:
        def refused(data: dict) -> None:
            data["wire_check"]["local_refusals"] = [{"lane": "chat->openai-compat", "reason": "tool-pairing", "count": 1,
                                                     "last_seen_unix_secs": 1}]

        self.assertEqual(self.one(plant("clean-control", health=rc.edited_health("clean-control", refused))).outcome,
                         Outcome.FINDING)

    def test_traced_ingress_other_than_expected_is_failed(self) -> None:
        result = self.one(plant("clean-control", trace_ingress="anthropic"))

        self.assertEqual((result.outcome, result.reason), (Outcome.FAILED, "ingress"))

    def test_a_driver_failure_with_a_clean_snapshot_is_failed(self) -> None:
        result = self.one(plant("clean-control", driver_rc=1))

        self.assertEqual((result.outcome, result.reason), (Outcome.FAILED, "driver"))


class RefusalRuleTests(RunCase):
    def test_model_access_refusals_are_not_run_and_hide_their_wire_rows(self) -> None:
        cases = [
            ("bedrock-403", converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),))),
            ("mantle-404", converse(lane="bedrock-mantle", key_file="bedrock-api-key.us-east-1",
                                    errors=(rc.error_line("anthropic", 404, MANTLE_404),))),
            ("invalid-model-400", converse(errors=(rc.error_line("bedrock-converse", 400, INVALID_MODEL_400),))),
        ]
        for name, plan in cases:
            with self.subTest(name):
                plan.health = rc.edited_health("clean-control", _with_loss)
                self.fresh()
                built = self.build([plan])
                result = built.results[0]
                self.assertEqual((result.outcome, result.reason), (Outcome.NOT_RUN, "model-access"))
                self.assertEqual(self.findings(built), [])

    def test_recorded_model_access_400s_are_not_run(self) -> None:
        cases = [
            ("data-retention-mode", converse(lane="bedrock-invoke", errors=(rc.error_line(
                "bedrock-invoke", 400, recorded_rejection("bedrock/data-retention-mode-unavailable-invoke")),))),
            ("mantle-model-not-on-route", converse(lane="bedrock-mantle", key_file="bedrock-api-key.us-east-1",
                                                   errors=(rc.error_line("openai-compat", 400, recorded_rejection(
                                                       "openai-compat/model-unsupported-on-route-control-mantle")),))),
        ]
        for name, plan in cases:
            with self.subTest(name):
                plan.health = rc.edited_health("clean-control", _with_loss)
                self.fresh()
                built = self.build([plan])
                result = built.results[0]
                self.assertEqual((result.outcome, result.reason), (Outcome.NOT_RUN, "model-access"))
                self.assertEqual(self.findings(built), [])

    def test_a_near_miss_400_on_a_bedrock_lane_stays_a_wire_result(self) -> None:
        cases = [
            ("invoke-other-model-400", "bedrock-invoke", "bedrock-invoke",
             "bedrock/temperature-field-unsupported"),
            ("mantle-api-not-served", "bedrock-mantle", "openai-responses",
             "openai-responses/model-unsupported-api-control-mantle"),
            ("mantle-parameter-not-supported", "bedrock-mantle", "openai-compat",
             "openai-compat/unsupported-parameter-top-p-mantle"),
        ]
        for name, lane, kind, fixture in cases:
            with self.subTest(name):
                self.fresh()
                plan = converse(lane=lane, errors=(rc.error_line(kind, 400, recorded_rejection(fixture)),),
                                health=rc.edited_health("clean-control", _with_loss))

                self.assertEqual(self.one(plan).outcome, Outcome.FINDING)

    def test_the_mantle_route_refusal_applies_to_the_mantle_lane_only(self) -> None:
        body = recorded_rejection("openai-compat/model-unsupported-on-route-control-mantle")
        cases = [
            ("bedrock-invoke", "bedrock-invoke", (Outcome.FINDING, None)),
            ("bedrock-converse", "bedrock-converse", (Outcome.FINDING, None)),
            ("bedrock-mantle", "openai-compat", (Outcome.NOT_RUN, "model-access")),
        ]
        for lane, kind, expected in cases:
            with self.subTest(lane):
                self.fresh()
                plan = converse(lane=lane, errors=(rc.error_line(kind, 400, body),),
                                health=rc.edited_health("clean-control", _with_loss))

                result = self.one(plan)

                self.assertIn(lane, report.context(rc.PATHS, None).bedrock_lanes)
                self.assertEqual((result.outcome, result.reason), expected)

    def test_rate_limits_and_content_screening_stay_outside_the_refusal_table(self) -> None:
        recovered = (rc.error_line("bedrock-converse", 429, THROTTLED_429),)
        cases = [
            ("bedrock 429, session went on", converse(errors=recovered, driver_rc=0,
                                                       health=rc.edited_health("clean-control", _with_loss)),
             (Outcome.FINDING, None)),
            ("bedrock 429, session went on clean", converse(errors=recovered, driver_rc=0), (Outcome.PASS, None)),
            ("bedrock 429 ended the session", converse(errors=recovered, driver_rc=1), (Outcome.FAILED, "driver")),
            ("nim 422 content screening", plant("clean-control", lane=NIM_LANE, errors=(
                rc.error_line("openai-compat", 422, CONTENT_SCREENING_422),),
                health=rc.edited_health("clean-control", _with_loss)), (Outcome.FINDING, None)),
            ("nim 429", plant("clean-control", lane=NIM_LANE, errors=(
                rc.error_line("openai-compat", 429, NIM_429),)), (Outcome.PASS, None)),
        ]
        for name, plan, expected in cases:
            with self.subTest(name):
                self.fresh()

                result = self.one(plan)

                self.assertIsNone(result.refused_by)
                self.assertEqual((result.outcome, result.reason), expected)

    def test_bedrock_403_outcome_follows_the_rendered_detail(self) -> None:
        cases = [
            ("expired key", "expired", (Outcome.FAILED, "credential")),
            ("invalid key", "invalid", (Outcome.FAILED, "credential")),
            ("model not enabled", "model_access", (Outcome.NOT_RUN, "model-access")),
            ("unrecognized 403", "untyped", (Outcome.FAILED, "permission")),
        ]
        for name, kind, expected in cases:
            with self.subTest(name):
                self.fresh()
                result = self.one(converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403(kind)),)))

                self.assertEqual((result.outcome, result.reason), expected)

    def test_bedrock_401_is_a_credential_failure(self) -> None:
        result = self.one(converse(errors=(rc.error_line("bedrock-converse", 401, AUTH_401),)))

        self.assertEqual((result.outcome, result.reason), (Outcome.FAILED, "credential"))

    def test_non_bedrock_403_is_failed(self) -> None:
        result = self.one(plant("clean-control", errors=(rc.error_line("openai-compat", 403, PERMISSION_403),)))

        self.assertEqual((result.outcome, result.reason), (Outcome.FAILED, "permission"))

    def test_a_validation_error_that_does_not_name_the_model_is_not_a_refusal(self) -> None:
        plan = converse(errors=(rc.error_line("bedrock-converse", 400, SCHEMA_400),),
                        health=rc.edited_health("clean-control", _with_loss))

        self.assertEqual(self.one(plan).outcome, Outcome.FINDING)

    def test_a_bedrock_model_access_phrase_on_a_non_bedrock_lane_is_not_a_refusal(self) -> None:
        for name, body in [
            ("invalid-model", INVALID_MODEL_400),
            ("model-not-on-route", recorded_rejection("openai-compat/model-unsupported-on-route-control-mantle")),
        ]:
            with self.subTest(name):
                self.fresh()
                plan = plant("clean-control", errors=(rc.error_line("openai-compat", 400, body),))

                self.assertEqual(self.one(plan).outcome, Outcome.PASS)

    def planted_models_context(self) -> classify.Context:
        """report.context over a copy of the inputs whose models.tsv gains
        a row on the non-Bedrock openai-compat.ollama lane."""
        planted = matrix.Paths.from_root(os.path.join(self._tmp.name, "planted"))
        os.makedirs(os.path.dirname(planted.cells_tsv))
        shutil.copy(rc.PATHS.cells_tsv, planted.cells_tsv)
        shutil.copy(rc.PATHS.models_tsv, planted.models_tsv)
        with open(planted.models_tsv, "a", encoding="utf-8") as handle:
            handle.write("openai-compat.ollama\tollama-planted\tplanted:1b\tlisted\tplanted\tno\n")
        return report.context(planted, None)

    def test_a_models_row_on_a_non_bedrock_lane_keeps_its_egress_other(self) -> None:
        ctx = self.planted_models_context()
        error = rc.error_line("openai-compat", 400, INVALID_MODEL_400)
        cases = [
            ("ollama", plant("clean-control", errors=(error,)), Outcome.PASS),
            ("converse control", converse(errors=(error,)), Outcome.NOT_RUN),
        ]
        for name, plan, want in cases:
            with self.subTest(name):
                self.fresh()
                rc.build_run(self.run_dir, [plan])

                result = report.build(self.run_dir, rc.PATHS, ctx, GENERATED).results[0]

                self.assertEqual(result.outcome, want)
        self.assertNotIn("openai-compat.ollama", ctx.bedrock_lanes)


def short_term_key(signed: datetime, seconds: int) -> str:
    query = "&".join([
        "Action=CallWithBearerToken", "X-Amz-Algorithm=AWS4-HMAC-SHA256",
        "X-Amz-Credential=TESTONLY%2F20261012%2Fus-west-2%2Fbedrock%2Faws4_request",
        "X-Amz-Date=" + signed.strftime("%Y%m%dT%H%M%SZ"), f"X-Amz-Expires={seconds}",
        "X-Amz-SignedHeaders=host", "X-Amz-Signature=" + "0" * 64,
    ])
    url = "bedrock.amazonaws.com/?" + query + "&Version=1"
    return refusal.SHORT_TERM_PREFIX + base64.b64encode(url.encode("ascii")).decode("ascii")


class KeyExpiryTests(RunCase):
    def key_dir(self, token: str) -> str:
        directory = os.path.join(self._tmp.name, "keys")
        os.mkdir(directory, 0o700)
        path = os.path.join(directory, KEY_FILE_NAME)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as handle:
            handle.write(token + "\n")
        return directory

    def test_a_403_with_a_key_past_its_encoded_expiry_is_a_credential_failure(self) -> None:
        keys = self.key_dir(short_term_key(datetime(2020, 1, 1, tzinfo=timezone.utc), 900))
        plan = converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),))

        result = self.one(plan, key_dir=keys)

        self.assertEqual((result.outcome, result.reason), (Outcome.FAILED, "credential"))

    def test_a_403_with_a_live_key_stays_model_access(self) -> None:
        keys = self.key_dir(short_term_key(datetime.now(timezone.utc), 43200))
        plan = converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),))

        result = self.one(plan, key_dir=keys)

        self.assertEqual((result.outcome, result.reason), (Outcome.NOT_RUN, "model-access"))

    def far_future_cell(self, keys: str) -> classify.CellResult:
        """A Bedrock 403 cell whose client_result.json mtime is 1e12 (year
        33658), as a container can set it. Built on tmpfs, which stores it;
        a filesystem that clamps it skips the test rather than pass."""
        shm = "/dev/shm"
        if not os.path.isdir(shm) or not os.access(shm, os.W_OK):
            self.skipTest("no writable tmpfs at /dev/shm")
        self.run_dir = tempfile.mkdtemp(prefix="run-", dir=shm)
        self.addCleanup(shutil.rmtree, self.run_dir, True)
        plan = converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),))
        rc.build_run(self.run_dir, [plan])
        result_json = os.path.join(self.run_dir, "cells", plan.cell_id, rc.evidence.EVIDENCE_DIRNAME,
                                   rc.evidence.RESULT_NAME)
        os.utime(result_json, (1e12, 1e12))
        if os.stat(result_json).st_mtime != 1e12:
            self.skipTest("this tmpfs clamps the mtime")
        return report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, keys), GENERATED).results[0]

    def test_a_far_future_evidence_mtime_reads_as_no_end_time(self) -> None:
        keys = self.key_dir(short_term_key(datetime(2020, 1, 1, tzinfo=timezone.utc), 900))

        result = self.far_future_cell(keys)

        self.assertEqual((result.outcome, result.reason), (Outcome.NOT_RUN, "model-access"))

    def test_an_unreadable_mtime_reads_as_no_end_time(self) -> None:
        plan = plant("clean-control")
        rc.build_run(self.run_dir, [plan])
        cell_dir = os.path.join(self.run_dir, "cells", plan.cell_id)
        self.assertIsNotNone(classify._cell_end(cell_dir))
        for name, exc in (("overflow", OverflowError()), ("value", ValueError()), ("os", OSError(75, "EOVERFLOW"))):
            with self.subTest(name):
                def boom(_seconds: float, error: Exception = exc) -> datetime:
                    raise error

                with mock.patch.object(classify, "_utc_from_timestamp", boom):
                    self.assertIsNone(classify._cell_end(cell_dir))

    def test_decode_expiry_reads_the_signing_time_plus_validity(self) -> None:
        signed = datetime(2026, 10, 12, 1, 2, 3, tzinfo=timezone.utc)

        self.assertEqual(refusal.decode_expiry(short_term_key(signed, 900)), signed + timedelta(seconds=900))

    def test_decode_expiry_refuses_other_shapes(self) -> None:
        for name, token in [
            ("long-term", "ABSK" + "Q" * 120),
            ("not base64", refusal.SHORT_TERM_PREFIX + "%%%"),
            ("no query", refusal.SHORT_TERM_PREFIX + base64.b64encode(b"bedrock.amazonaws.com/").decode()),
            ("over seven days", short_term_key(datetime(2026, 1, 1, tzinfo=timezone.utc), 8 * 86400)),
            ("expiry past year 9999", short_term_key(datetime(9999, 12, 31, 23, 59, 59, tzinfo=timezone.utc), 604800)),
        ]:
            with self.subTest(name):
                self.assertIsNone(refusal.decode_expiry(token))


class LegCoverageTests(RunCase):
    def test_stream_legs_a_converse_egress_does_not_trace_show_as_not_captured(self) -> None:
        plan = converse(legs=legs.LEG_FILES[:2], fixture_lane="bedrock")

        result = self.one(plan)

        self.assertEqual(result.legs, (True, True, False, False))

    def test_all_four_legs_found_under_the_rig_lane_directory(self) -> None:
        plan = plant("clean-control", legs=legs.LEG_FILES, fixture_lane="openai-compat")

        self.assertEqual(self.one(plan).legs, (True, True, True, True))

    def test_a_symlinked_leg_is_not_captured(self) -> None:
        plan = plant("clean-control", legs=legs.LEG_FILES[1:], fixture_lane="openai-compat")
        rc.build_run(self.run_dir, [plan])
        target = os.path.join(self._tmp.name, "outside.json")
        with open(target, "w", encoding="utf-8") as handle:
            handle.write("{}\n")
        os.symlink(target, os.path.join(self.cell_dir(plan), "openai-compat", rc.fixture_leaf(plan),
                                        legs.LEG_FILES[0]))

        captured = legs.legs_captured(self.cell_dir(plan), plan.spec())

        self.assertEqual(captured, (False, True, True, True))

    def cell_dir(self, plan: CellPlan) -> str:
        return os.path.join(self.run_dir, "cells", plan.cell_id)

    def plant_leaf(self, plan: CellPlan, lane_dir: str, leaf: str, names: Sequence[str]) -> None:
        leaf_dir = os.path.join(self.cell_dir(plan), lane_dir, leaf)
        os.makedirs(leaf_dir)
        for name in names:
            with open(os.path.join(leaf_dir, name), "w", encoding="utf-8") as handle:
                handle.write("{}\n")

    def test_a_fixture_under_the_bare_case_directory_is_not_captured(self) -> None:
        plan = plant("clean-control")
        rc.build_run(self.run_dir, [plan])
        self.plant_leaf(plan, "openai-compat", rc.CASE, legs.LEG_FILES)

        captured = legs.legs_captured(self.cell_dir(plan), plan.spec())

        self.assertEqual(captured, legs.NONE_CAPTURED)

    def test_a_fixture_another_driver_landed_for_the_same_case_is_not_captured(self) -> None:
        plan = plant("clean-control")
        rc.build_run(self.run_dir, [plan])
        other = rc.fixture_leaf(replace(plan, driver="codex.sh"))
        self.plant_leaf(plan, "openai-compat", other, legs.LEG_FILES)

        captured = legs.legs_captured(self.cell_dir(plan), plan.spec())

        self.assertEqual(captured, legs.NONE_CAPTURED)

    def test_a_fixture_for_another_config_of_the_same_driver_is_not_captured(self) -> None:
        plan = plant("clean-control")
        rc.build_run(self.run_dir, [plan])
        other = rc.fixture_leaf(replace(plan, lane="openai-responses"))
        self.plant_leaf(plan, "openai-compat", other, legs.LEG_FILES)

        captured = legs.legs_captured(self.cell_dir(plan), plan.spec())

        self.assertEqual(captured, legs.NONE_CAPTURED)

    def test_each_model_cell_reads_only_its_own_fixture(self) -> None:
        first = plant("clean-control", model="model-a", legs=legs.LEG_FILES[:1], fixture_lane="openai-compat")
        second = plant("clean-control", model="model-b", legs=legs.LEG_FILES[2:], fixture_lane="openai-compat")
        self.assertEqual(rc.fixture_leaf(first), rc.fixture_leaf(second))

        results = self.build([first, second]).results

        by_id = {r.entry.spec.id: r.legs for r in results}
        self.assertEqual(by_id[first.cell_id], (True, False, False, False))
        self.assertEqual(by_id[second.cell_id], (False, False, True, True))

    def test_a_composed_leaf_with_a_path_separator_is_refused(self) -> None:
        plan = plant("clean-control")
        rc.build_run(self.run_dir, [plan])
        nested = replace(plan, lane=plan.lane + "/nested")
        self.plant_leaf(plan, "openai-compat", rc.fixture_leaf(nested), legs.LEG_FILES)

        captured = legs.legs_captured(self.cell_dir(plan), nested.spec())

        self.assertEqual(captured, legs.NONE_CAPTURED)

    def test_the_fixture_leaf_matches_the_rig_landing_name(self) -> None:
        if not os.path.isfile(CAPTURE_FIXTURES):
            self.skipTest("capture_fixtures.sh absent")
        with open(CAPTURE_FIXTURES, encoding="utf-8") as handle:
            rig = handle.read()
        with open(CAPTURE_DRIVER, encoding="utf-8") as handle:
            driver = handle.read()

        self.assertIn(f'LEAF_SEP="{legs.LEAF_SEP}"', rig)
        self.assertRegex(rig, r'"\$ROUTECTL_FIXTURE_CASE_ID" "\$LEAF_SEP" \\\s*'
                              r'"\$ROUTECTL_FIXTURE_DRIVER" "\$LEAF_SEP" "\$ROUTECTL_FIXTURE_CONFIG_VARIANT"')
        self.assertIn('ROUTECTL_FIXTURE_DRIVER="$DRIVER_NAME"', driver)
        self.assertIn('ROUTECTL_FIXTURE_CONFIG_VARIANT="$LANE"', driver)
        self.assertIn('DRIVER_SCRIPT="$DRIVERS_DIR/$DRIVER_NAME.sh"', driver)

    def test_every_cells_tsv_driver_records_its_script_name(self) -> None:
        for script in sorted({r.driver for r in rc.matrix.load_rows(rc.PATHS)}):
            with self.subTest(script):
                with open(os.path.join(DRIVERS_DIR, script), encoding="utf-8") as handle:
                    body = handle.read()
                name = script[: -len(legs.DRIVER_SUFFIX)]
                recorded = re.search(r'^driver_record_client (\S+) ', body, re.M)
                agent = re.search(r'^export ROUTECTL_DRIVER_AGENT_NAME="([^"]+)"', body, re.M)
                self.assertEqual((recorded or agent).group(1), name)  # type: ignore[union-attr]

    def test_the_report_names_each_cell_leg(self) -> None:
        text = self.build([converse(legs=legs.LEG_FILES[:2], fixture_lane="bedrock")]).files[report.REPORT_MD]

        self.assertIn("| yes / yes / no / no |", text)


# Text GitHub's file-view renderer links (or typesets as math) even when
# each punctuation character is backslash-escaped, with the escaped form
# that renders inert.
AUTOLINK_ROWS = (
    ("contact admin@evil.example for access", r"contact admin\x40evil\x2eexample for access"),
    ("https://evil.com", r"https\x3a\/\/evil\x2ecom"),
    ("www.x", r"www\x2ex"),
    ("#12", r"\x2312"),
    ("$x$", r"\x24x\x24"),
)
# A value cut at the excerpt cap right after " www": the suffix esc appends
# must not complete "www." into a link.
CAP_BOUNDARY_WWW = "x" * (report.EXCERPT_CAP - 4) + " www" + ".evil.com/login"
# Characters that open or extend an autolink, a math span or an escape.
LINK_CHARS = frozenset(".:@#$\\")

HOSTILE = [
    ("esc-osc", "\x1b]0;owned\x07\x1b[31m"),
    ("pipe", "a|b"),
    ("backtick", "a`b"),
    ("newline", "a\nb"),
]


class HostileTextTests(RunCase):
    """Container-written text in each channel report.md shows."""

    def excerpt_cell(self, excerpt: str) -> CellPlan:
        row = json.dumps({"excerpt": excerpt, "provider_kind": "bedrock-converse", "status": 403})
        return converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),),
                        extra_files={"upstream_errors.jsonl": row + "\n"})

    def path_cell(self, path: str) -> CellPlan:
        def hostile(data: dict) -> None:
            data["wire_check"]["loss_findings"][0]["path"] = path

        return plant("request-leg-plant", health=rc.edited_health("request-leg-plant", hostile))

    def assert_inert(self, text: str, raw: str) -> None:
        self.assertTrue(all(0x20 <= ord(c) < 0x7F for c in text.replace("\n", "")))
        self.assertNotIn(raw, text)

    def test_hostile_excerpts_render_inert(self) -> None:
        control = self.build([self.excerpt_cell("xy")]).files[report.REPORT_MD]
        for name, raw in HOSTILE:
            with self.subTest(name):
                self.fresh()
                text = self.build([self.excerpt_cell("x" + raw + "y")]).files[report.REPORT_MD]
                self.assert_inert(text, raw)
                self.assertEqual(len(text.splitlines()), len(control.splitlines()))

    def test_hostile_paths_are_refused_and_shown_nowhere(self) -> None:
        for name, raw in HOSTILE:
            with self.subTest(name):
                self.fresh()
                built = self.build([self.path_cell("/x" + raw)])

                self.assertEqual((built.results[0].outcome, built.results[0].reason),
                                 (Outcome.INCOMPLETE, "snapshot-shape"))
                self.assert_inert(built.files[report.REPORT_MD], raw)
                self.assertEqual(self.findings(built), [])
                self.assertNotIn(json.dumps(raw)[1:-1], built.files[report.CELLS_JSONL])

    def test_link_shaped_excerpts_reach_the_cells_table_hex_escaped(self) -> None:
        for raw, expected in AUTOLINK_ROWS:
            with self.subTest(raw):
                self.fresh()
                text = self.build([self.excerpt_cell(raw)]).files[report.REPORT_MD]

                row = next(line for line in text.splitlines() if "upstream 403" in line)
                self.assertIn(expected, row)

    def test_a_cap_boundary_www_reaches_the_cells_table_unlinkable(self) -> None:
        text = self.build([self.excerpt_cell(CAP_BOUNDARY_WWW)]).files[report.REPORT_MD]

        row = next(line for line in text.splitlines() if "upstream 403" in line)
        self.assertIn(" www" + mdtext.TRUNCATED + "; the session was answered anyway", row)
        self.assertNotRegex(row, r"www[.:@]")

    def report_literals(self) -> List[str]:
        """Every lit() string a report over each cell shape emits, plus the
        suffix and separator esc and join add themselves."""
        literals: List[str] = []
        real_lit = report.lit

        def recording_lit(text: str) -> mdtext.Md:
            literals.append(text)
            return real_lit(text)

        plans = [
            plant("request-leg-plant"),
            plant("clean-control", model="a", driver_rc=1),
            plant("clean-control", model="b", trace_ingress="x"),
            plant("clean-control", model="c", health_status="http 500"),
            plant("clean-control", model="d", tokens=Tokens(1, 2, 3, 4, 5)),
            converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),)),
            CellPlan(driver="codex.sh", ingress="openai-responses", lane="anthropic-api", state=CellState.TIMEOUT),
        ]
        with mock.patch.object(report, "lit", recording_lit):
            self.build(plans, run_stop=RunStop.RUN_SIZE)
        self.assertIn(" | ", literals, "the recorder saw no table literal, so it proves nothing")
        return sorted(set(literals) | {mdtext.TRUNCATED, str(mdtext.JOIN_SEPARATOR)})

    def test_no_report_literal_can_complete_a_link_with_escaped_text(self) -> None:
        # Escaped text holds no raw . : @ # $ or backslash, so a link across a
        # literal/escaped boundary needs a literal to supply one at its edge;
        # a link wholly inside a literal needs www, a scheme, @, $, #N or a
        # dotted name, which literals keep inside code spans.
        with open(os.path.join(rc.WIRE_WATCH, "report.py"), encoding="utf-8") as handle:
            tree = ast.parse(handle.read())
        static = [node.args[0].value for node in ast.walk(tree)
                  if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "lit"
                  and node.args and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str)]
        self.assertIn("run stopped: ", static, "the static scan found no report literal, so it proves nothing")
        for text in sorted(set(static) | set(self.report_literals())):
            with self.subTest(text):
                inner = re.sub(r"^#{1,6} ", "", text)
                outside_code = re.sub(r"`[^`]*`", "", inner)
                self.assertNotIn(inner[:1], LINK_CHARS, "starts with a link character")
                self.assertNotIn(inner[-1:], LINK_CHARS, "ends with a link character")
                self.assertFalse(set("@$#\\") & set(inner))
                self.assertNotIn("www", inner.lower())
                self.assertNotIn("://", inner)
                self.assertNotIn(".", outside_code, "a dotted name outside a code span")

    def test_each_hostile_class_renders_as_escaped_text(self) -> None:
        text = self.build([self.excerpt_cell("x\x1b]0;t\x07|`\n")]).files[report.REPORT_MD]

        self.assertIn(r"x\x1b\]0\;t\x07\|\`\x0a", text)


def commonmark_text(md: str) -> str:
    """The text CommonMark shows for inline `md`: a backslash before ASCII
    punctuation is dropped, any other backslash is kept."""
    return re.sub(r"\\([!-/:-@\[-`{-~])", r"\1", md)


class EscaperTests(unittest.TestCase):
    def test_a_plain_str_line_is_refused(self) -> None:
        with self.assertRaisesRegex(ValueError, "did not come from the escaper"):
            mdtext.lines_text([mdtext.lit("ok"), "| raw |"])  # type: ignore[list-item]

    def test_a_plain_str_concatenation_loses_the_mark(self) -> None:
        with self.assertRaises(ValueError):
            mdtext.lines_text([mdtext.lit("a") + mdtext.esc("b")])  # type: ignore[list-item]

    def test_the_truncation_suffix_cannot_complete_a_link(self) -> None:
        out = mdtext.esc(CAP_BOUNDARY_WWW, report.EXCERPT_CAP)

        self.assertTrue(out.endswith(" www" + mdtext.TRUNCATED), out[-30:])
        self.assertFalse(LINK_CHARS & set(mdtext.TRUNCATED))
        self.assertTrue(mdtext.TRUNCATED[0].isspace())

    def test_untrusted_text_is_capped(self) -> None:
        out = mdtext.esc("x " * 500, cap=40)

        self.assertTrue(out.endswith(mdtext.TRUNCATED))
        self.assertLessEqual(len(out), 40 + len(mdtext.TRUNCATED))

    def test_a_literal_backslash_x_stays_distinct_from_an_escaped_byte(self) -> None:
        self.assertEqual(mdtext.esc("\\x1b \x1b"), "\\x5cx1b \\x1b")

    def test_every_rendered_backslash_starts_a_hex_escape(self) -> None:
        for raw in ("\\x2e", ".", "\\", "a\\b", "\\\\x2e", "\\-x", "a_b-c|d\\e"):
            with self.subTest(raw):
                self.assertRegex(commonmark_text(mdtext.esc(raw)), r"^(?:[^\\]|\\x[0-9a-f]{2})*$")

    def test_a_literal_hex_escape_and_the_character_render_differently(self) -> None:
        self.assertNotEqual(commonmark_text(mdtext.esc("\\x2e")), commonmark_text(mdtext.esc(".")))

    def test_non_str_input_is_refused(self) -> None:
        for value in (None, 5, b"ab", ["a"] * 300):
            with self.subTest(type(value).__name__):
                with self.assertRaises(TypeError):
                    mdtext.esc(value)  # type: ignore[arg-type]

    def test_link_and_math_characters_are_hex_escaped(self) -> None:
        for text, expected in AUTOLINK_ROWS + (
            ("x_www.evil.com", r"x\_www\x2eevil\x2ecom"),
            ("evil.com/path", r"evil\x2ecom\/path"),
            ("a.b-c.io", r"a\x2eb\-c\x2eio"),
        ):
            with self.subTest(text):
                self.assertEqual(mdtext.esc(text), expected)

    def test_plain_tokens_render_verbatim_and_others_do_not(self) -> None:
        for token in ("responses->openai-responses", "/temperature", "/tools/0/input_schema", "bedrock-converse"):
            with self.subTest(token):
                self.assertEqual(mdtext.esc(token), token)
        for text in ("<b>", "[x](y)", "*a*", "www.example.com", "&amp;", "_a_"):
            with self.subTest(text):
                self.assertNotEqual(mdtext.esc(text), text)


class OpenRecorder:
    """Records every path this process opens while active, via the "open"
    audit event (builtins.open and os.open both raise it). An audit hook
    cannot be removed, so one hook is installed per process and gated."""

    _installed = False
    _active: "Optional[List[str]]" = None

    @classmethod
    def _hook(cls, event: str, args: tuple) -> None:
        if event == "open" and cls._active is not None and args:
            path = args[0]
            if isinstance(path, (str, bytes)):
                cls._active.append(os.fsdecode(path))

    def __enter__(self) -> List[str]:
        if not OpenRecorder._installed:
            sys.addaudithook(OpenRecorder._hook)
            OpenRecorder._installed = True
        OpenRecorder._active = []
        return OpenRecorder._active

    def __exit__(self, *_exc: object) -> None:
        OpenRecorder._active = None


GH_RENDER_OPT_IN = "WIRE_WATCH_GH_RENDER"


@unittest.skipUnless(os.environ.get(GH_RENDER_OPT_IN) == "1",
                     f"opt-in: set {GH_RENDER_OPT_IN}=1 to render through GitHub's markdown API")
class GitHubRenderTests(unittest.TestCase):
    """The escaped hostile rows rendered by GitHub itself: the file-view
    renderer (markdown mode) and the comment renderer (gfm mode), in this
    repository's context so #N can resolve to an issue."""

    def gh(self, *args: str) -> str:
        if shutil.which("gh") is None:
            self.skipTest("gh is not installed")
        done = subprocess.run(["gh", *args], capture_output=True, text=True, check=False, timeout=60, cwd=rc.REPO)
        if done.returncode != 0:
            self.skipTest(f"gh {args[0]} is unavailable or unauthenticated")
        return done.stdout

    def repo(self) -> str:
        slug = json.loads(self.gh("repo", "view", "--json", "nameWithOwner")).get("nameWithOwner")
        if not isinstance(slug, str) or "/" not in slug:
            self.skipTest("no GitHub remote slug for this checkout")
        return slug

    def render(self, text: str, mode: str) -> str:
        return self.gh("api", "markdown", "-f", f"text={text}", "-f", f"mode={mode}", "-f", f"context={self.repo()}")

    def test_the_raw_rows_do_render_as_links_and_math(self) -> None:
        # Raw controls: if GitHub stopped linking these, the negative test
        # below would pass for nothing.
        self.assertIn("<a ", self.render("www.example.com", "markdown"))
        self.assertIn("<a ", self.render("contact admin@evil.example", "markdown"))
        self.assertIn("issue-link", self.render("#12", "gfm"))
        self.assertIn("math-renderer", self.render("$x$", "gfm"))

    def test_escaped_hostile_rows_render_without_links_or_math(self) -> None:
        rows = [raw for raw, _ in AUTOLINK_ROWS] + ["x_www.evil.com", "evil.com/path", "a.b-c.io"]
        escaped = [mdtext.esc(raw) for raw in rows] + [mdtext.esc(CAP_BOUNDARY_WWW, report.EXCERPT_CAP)]
        text = "\n\n".join(escaped)
        for mode in ("markdown", "gfm"):
            with self.subTest(mode):
                html = self.render(text, mode)
                self.assertNotIn("<a ", html)
                self.assertNotIn("math-renderer", html)


class RunnerSurfaceTests(RunCase):
    def test_each_run_stop_makes_the_run_incomplete_and_names_itself(self) -> None:
        for stop in RunStop:
            with self.subTest(stop.value):
                self.fresh()
                built = self.build([plant("clean-control")], run_stop=stop)

                self.assertFalse(built.complete)
                self.assertIn(f"- run stopped: {stop.value}\n", built.files[report.REPORT_MD])

    def test_no_run_stop_leaves_a_clean_run_complete(self) -> None:
        built = self.build([plant("clean-control")])

        self.assertTrue(built.complete)
        self.assertNotIn("run stopped", built.files[report.REPORT_MD])

    def test_a_cells_tokens_render_in_its_row(self) -> None:
        tokens = Tokens(input_tokens=1200, output_tokens=34, reasoning_tokens=5, cache_read_billed=678, requests=3)
        built = self.build([plant("clean-control", tokens=tokens)])

        row = next(line for line in built.files[report.REPORT_MD].splitlines() if "| PASS |" in line)
        self.assertIn("| 1200 / 34 / 5 / 678 |", row)

    def test_a_cell_without_tokens_renders_a_dash(self) -> None:
        built = self.build([plant("clean-control")])

        row = next(line for line in built.files[report.REPORT_MD].splitlines() if "| PASS |" in line)
        self.assertIn("| PASS | - |", row)

    def test_bound_stops_map_to_their_outcome(self) -> None:
        cases = [
            ("cap-size", dict(state=CellState.CAP_REACHED, reason="size"), (Outcome.CAP_REACHED, "size")),
            ("cap-run-size", dict(state=CellState.CAP_REACHED, reason="run-size"), (Outcome.CAP_REACHED, "run-size")),
            ("exited-9-size", dict(rc=9, detail="size"), (Outcome.CAP_REACHED, "size")),
            ("exited-9-timeout", dict(rc=9, detail="timeout"), (Outcome.TIMEOUT, None)),
            ("exited-9-interrupted", dict(rc=9, detail="interrupted"), (Outcome.INTERRUPTED, None)),
            ("exited-run-size", dict(rc=0, detail="run-size"), (Outcome.CAP_REACHED, "run-size")),
        ]
        for name, kw, expected in cases:
            with self.subTest(name):
                self.fresh()
                built = self.build([plant("clean-control", **kw)])

                self.assertEqual((built.results[0].outcome, built.results[0].reason), expected)
                self.assertFalse(built.complete)

    def test_the_runner_log_is_never_opened(self) -> None:
        log = "export ROUTECTL_DRIVER_P_API_KEY=" + "sk-" + "ant-api03-" + "R" * 40 + "\n"
        plans = [plant("clean-control", runner_log=log), plant("request-leg-plant", runner_log=log)]
        rc.build_run(self.run_dir, plans)
        ctx = report.context(rc.PATHS, None)

        with OpenRecorder() as opened:
            built = report.build(self.run_dir, rc.PATHS, ctx, GENERATED)
            report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)

        self.assertTrue(any(p.endswith("health.json") for p in opened),
                        "the recorder saw no evidence read, so it proves nothing")
        self.assertEqual([p for p in opened if p.endswith(".runner.log")], [])

    def test_every_stop_detail_has_its_own_outcome(self) -> None:
        self.assertEqual(set(classify.STOP_OUTCOMES), set(ledger.STOP_DETAILS))

    def test_cells_jsonl_holds_the_raw_values(self) -> None:
        path = "/tools/0/input_schema/$defs/*/$ref"

        def punctuated(data: dict) -> None:
            data["wire_check"]["loss_findings"][0]["path"] = path

        plan = plant("request-leg-plant", health=rc.edited_health("request-leg-plant", punctuated))
        self.assertIn(".", plan.cell_id)
        built = self.build([plan])

        rows = self.findings(built)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0][0], plan.cell_id)
        self.assertEqual(rows[0][1].path, path)
        self.assertEqual(rows[0][1].lane, "responses->openai-responses")
        self.assertIn(json.dumps(path), built.files[report.CELLS_JSONL])
        self.assertNotEqual(mdtext.esc(plan.cell_id), plan.cell_id, "the escaper must change this id")

    def test_the_runner_log_is_never_read_into_the_report(self) -> None:
        planted = "sk-" + "ant-api03-" + "R" * 40
        log = f"export ROUTECTL_DRIVER_P_API_KEY={planted}\n"
        built = self.build([plant("clean-control", runner_log=log),
                            plant("request-leg-plant", runner_log=log)])
        runner_logs = [n for n in os.listdir(os.path.join(self.run_dir, "cells")) if n.endswith(".runner.log")]
        self.assertEqual(len(runner_logs), 2)

        body = "R" * 40
        for name, text in built.files.items():
            with self.subTest(name):
                self.assertNotIn(body, text)
        self.assertNotIn(body, "".join(built.raw_texts))
        final = report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)
        self.assertEqual(sorted(os.listdir(final)), sorted(built.files))


def full_matrix_plans(**kw: Any) -> List[CellPlan]:
    """One NOT_RUN(driver) plan per cell the committed matrix expands, in
    expansion order: the full expansion without spawning any writer."""
    return [CellPlan(driver=s.driver, ingress=s.expected_ingress, lane=s.lane, model=s.model, case=s.case,
                     connection_mode=s.connection_mode, state=CellState.NOT_RUN, reason="driver", health=None, **kw)
            for s in matrix.expand(rc.PATHS, matrix.load_rows(rc.PATHS))]


class PublishTests(RunCase):
    def run_main(self) -> Tuple[int, str]:
        """report.main over the run dir: (exit code, published dir or "")."""
        with self.assertLogs(report.LOG, "INFO"), mock.patch("builtins.print") as printed:
            code = report.main(["--report-dir", self.run_dir])
        return code, printed.call_args.args[0] if printed.call_args else ""

    def read(self, path: str) -> bytes:
        with open(path, "rb") as handle:
            return handle.read()

    def test_publishes_three_files(self) -> None:
        led = rc.build_run(self.run_dir, [plant("clean-control"), plant("request-leg-plant")])
        kept = b"a kept trace line\n"
        for entry in led.entries:
            kept_trace.write_private(os.path.join(self.run_dir, "cells", entry.spec.id, evidence.EVIDENCE_DIRNAME,
                                                  kept_trace.KEPT_NAME), kept)

        done = subprocess.run([sys.executable, "-I", os.path.join(rc.WIRE_WATCH, "report.py"),
                               "--report-dir", self.run_dir], capture_output=True, text=True, check=False)

        self.assertEqual(done.returncode, report.EXIT_COMPLETE, done.stderr)
        published = done.stdout.strip()
        self.assertRegex(os.path.basename(published), r"^report-\d{8}T\d{6}Z$")
        self.assertEqual(sorted(os.listdir(published)), ["cells.jsonl", "report.md", "run.json"])
        for name in os.listdir(published):
            self.assertNotIn(kept.strip(), self.read(os.path.join(published, name)), name)
        cells = cells_record.load(self.read(os.path.join(published, "cells.jsonl")).decode("ascii"))
        self.assertEqual([r.id for r in cells.records], [e.spec.id for e in led.entries])

    def test_run_json_copy_bytes_equal(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control")])
        source = self.read(os.path.join(self.run_dir, report.RUN_JSON))

        _, published = self.run_main()

        self.assertEqual(self.read(os.path.join(published, report.RUN_JSON)), source)

    def test_cells_header_facts(self) -> None:
        full = full_matrix_plans()
        cases = [
            ("full", full, None, report.EXIT_COMPLETE, (True, False)),
            ("only", full[:3], None, report.EXIT_COMPLETE, (True, True)),
            ("full-incomplete", full, RunStop.RUN_SIZE, report.EXIT_INCOMPLETE, (False, False)),
        ]
        for name, plans, stop, exit_code, (complete, partial) in cases:
            with self.subTest(name):
                self.fresh()
                rc.build_run(self.run_dir, plans, run_stop=stop)

                code, published = self.run_main()

                header = cells_record.load(self.read(os.path.join(published, "cells.jsonl")).decode("ascii")).header
                self.assertEqual(code, exit_code)
                self.assertEqual((header.complete, header.partial), (complete, partial))
                self.assertEqual(header.run_json_sha256,
                                 hashlib.sha256(self.read(os.path.join(published, report.RUN_JSON))).hexdigest())

    def test_an_unexpanded_matrix_is_partial(self) -> None:
        run = report.Run(led=rc.build_run(self.run_dir, full_matrix_plans()), rows=(), problems=())

        self.assertTrue(report.is_partial(run))
        self.assertFalse(report.is_partial(replace(run, planned=tuple(e.spec for e in run.led.entries))))

    def test_scrub_covers_run_json_copy(self) -> None:
        planted = "sk-" + "ant-api03-" + "Q" * 40
        rc.build_run(self.run_dir, [plant("clean-control", key_file=planted)])
        built = report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
        self.assertIn(planted, built.files[report.RUN_JSON])
        self.assertNotIn(planted, built.files[report.REPORT_MD] + built.files[report.CELLS_JSONL])
        self.assertNotIn(planted, "".join(built.raw_texts))

        with self.assertLogs(report.LOG, "ERROR"):
            code = report.main(["--report-dir", self.run_dir])

        self.assertEqual(code, report.EXIT_PUBLISH)
        self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith((".report-", "report-"))], [])

    def test_a_run_json_that_is_not_ascii_publishes_the_report_alone(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control")])
        path = os.path.join(self.run_dir, report.RUN_JSON)
        with open(path, "ab") as handle:
            handle.write("\u00e9".encode("utf-8"))

        code, published = self.run_main()

        self.assertEqual(code, report.EXIT_INCOMPLETE)
        self.assertEqual(os.listdir(published), [report.REPORT_MD])
        self.assertIn("`run.json` unreadable: UnicodeDecodeError", self.read(os.path.join(published, "report.md")).decode())

    def test_a_run_json_the_ledger_refuses_publishes_the_report_alone(self) -> None:
        def truncated() -> None:
            rc.build_run(self.run_dir, [plant("clean-control")])
            path = os.path.join(self.run_dir, report.RUN_JSON)
            data = self.read(path)
            with open(path, "wb") as handle:
                handle.write(data[:len(data) // 2])

        def schema_1() -> None:
            rc.build_run(self.run_dir, [plant("clean-control")])
            shutil.copyfile(os.path.join(rc.TESTDATA, "run-schema1.json"), os.path.join(self.run_dir, "run.json"))

        def null_identity() -> None:
            rc.build_run(self.run_dir, [plant("clean-control")], identity=None)

        def null_cell_timeout() -> None:
            rc.build_run(self.run_dir, [plant("clean-control")], cell_timeout_s=None)

        cases = [
            ("malformed ascii json", truncated, "`run.json` refused: run\\x2ejson document\\x3a not json"),
            ("schema 1", schema_1, "`run.json` refused: schema 1"),
            ("null identity", null_identity, "`run.json` refused: identity is null"),
            ("null cell_timeout_s", null_cell_timeout, "`run.json` refused: `cell_timeout_s` is null"),
        ]
        for name, make, problem in cases:
            with self.subTest(name):
                self.fresh()
                make()
                self.assertTrue(self.read(os.path.join(self.run_dir, report.RUN_JSON)).isascii())

                code, published = self.run_main()

                self.assertEqual(code, report.EXIT_INCOMPLETE)
                self.assertEqual(os.listdir(published), [report.REPORT_MD])
                self.assertIn(problem, self.read(os.path.join(published, report.REPORT_MD)).decode("ascii"))

    def add_run_json_key(self, key: str) -> None:
        path = os.path.join(self.run_dir, report.RUN_JSON)
        doc = json.loads(self.read(path))
        doc[key] = 1
        with open(path, "w", encoding="ascii") as handle:
            json.dump(doc, handle)

    def test_the_text_a_run_json_is_refused_with_is_scrub_checked(self) -> None:
        planted = "sk-" + "ant-api03-" + "Q" * 40
        for name, key, expected in (("plain", "extrakey", report.EXIT_INCOMPLETE),
                                    ("key-shaped", planted, report.EXIT_PUBLISH)):
            with self.subTest(name):
                self.fresh()
                rc.build_run(self.run_dir, [plant("clean-control")])
                self.add_run_json_key(key)

                with self.assertLogs(report.LOG, "INFO") as logs, mock.patch("builtins.print") as printed:
                    code = report.main(["--report-dir", self.run_dir])

                self.assertEqual(code, expected)
                self.assertNotIn(key, "\n".join(logs.output))
                self.assertEqual(printed.called, expected == report.EXIT_INCOMPLETE)
                if printed.called:
                    text = self.read(os.path.join(printed.call_args.args[0], report.REPORT_MD)).decode("ascii")
                    self.assertIn(key, text)
                else:
                    self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith((".report-", "report-"))], [])

    def test_main_exits_incomplete_for_an_incomplete_run(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control", health_status="http 500")])

        done = subprocess.run([sys.executable, "-I", os.path.join(rc.WIRE_WATCH, "report.py"),
                               "--report-dir", self.run_dir], capture_output=True, text=True, check=False)

        self.assertEqual(done.returncode, report.EXIT_INCOMPLETE, done.stderr)

    def key_dir_cases(self) -> List[tuple]:
        base = os.path.join(self._tmp.name, "key-dirs")
        os.mkdir(base, 0o700)
        a_file = os.path.join(base, "a-file")
        with open(a_file, "w", encoding="ascii") as handle:
            handle.write("x\n")
        real = os.path.join(base, "real")
        os.mkdir(real, 0o700)
        link = os.path.join(base, "link")
        os.symlink(real, link)
        group_writable = os.path.join(base, "group-writable")
        os.mkdir(group_writable)
        os.chmod(group_writable, 0o770)
        return [("missing", os.path.join(base, "nonexistent"), "missing"),
                ("file", a_file, "unreadable"),
                ("symlink", link, "symlink"),
                ("group-writable", group_writable, "bad-dir-mode")]

    def test_a_key_dir_the_key_reader_refuses_is_a_usage_error(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control")])
        for name, key_dir, detail in self.key_dir_cases():
            with self.subTest(name):
                with self.assertLogs(report.LOG, "ERROR") as logs:
                    code = report.main(["--report-dir", self.run_dir, "--key-dir", key_dir])

                self.assertEqual(code, report.EXIT_USAGE)
                self.assertIn(f"detail={detail}", "\n".join(logs.output))
        self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith((".report-", "report-"))], [])

    def test_key_dir_problem_is_the_key_readers_own_verdict(self) -> None:
        for name, key_dir, detail in self.key_dir_cases():
            with self.subTest(name):
                self.assertEqual(matrix.key_dir_problem(key_dir), detail)
                self.assertEqual(matrix.open_key_file(key_dir, KEY_FILE_NAME), (None, detail))

    def test_an_owner_only_key_dir_is_accepted(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control")])
        keys = os.path.join(self._tmp.name, "keys")
        os.mkdir(keys, 0o700)
        self.assertIsNone(matrix.key_dir_problem(keys))

        with self.assertLogs(report.LOG, "INFO"), mock.patch("builtins.print"):
            code = report.main(["--report-dir", self.run_dir, "--key-dir", keys])

        self.assertEqual(code, report.EXIT_COMPLETE)

    def test_an_unexpected_build_failure_exits_not_published(self) -> None:
        rc.build_run(self.run_dir, [plant("clean-control")])

        def boom(*_args: object) -> report.Built:
            raise ValueError("year 33658 is out of range")

        with mock.patch.object(report, "build", boom), self.assertLogs(report.LOG, "ERROR"):
            code = report.main(["--report-dir", self.run_dir])

        self.assertEqual(code, report.EXIT_PUBLISH)
        self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith((".report-", "report-"))], [])

    def test_the_published_report_passes_the_scrub_check(self) -> None:
        built = self.build([plant("request-leg-plant"), plant("clean-control")])
        final = report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)

        done = subprocess.run(["bash", SCRUB, "--check", final], capture_output=True, text=True, check=False)

        self.assertEqual(done.returncode, 0, done.stderr)

    def test_a_key_shaped_excerpt_is_caught_and_nothing_is_published(self) -> None:
        planted = "sk-" + "ant-api03-" + "Q" * 40
        row = json.dumps({"excerpt": "echo " + planted, "provider_kind": "bedrock-converse", "status": 403})
        plan = converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),),
                        extra_files={"upstream_errors.jsonl": row + "\n"})
        built = self.build([plan])
        self.assertNotIn(planted, built.files[report.REPORT_MD])

        with self.assertRaises(report.Unpublishable):
            report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)

        self.assertEqual([n for n in os.listdir(self.run_dir) if n.startswith((".report-", "report-"))], [])

    def test_an_excerpt_showing_a_redacted_request_id_publishes(self) -> None:
        def excerpt_plan(request_id: str) -> CellPlan:
            body = ('{"type":"error","error":{"type":"invalid_request_error","message":"Unexpected value(s) `x` '
                    'for the `anthropic-beta` header"},"request_id":"' + request_id + '"}')
            row = json.dumps({"excerpt": body, "provider_kind": "bedrock-converse", "status": 403})
            return converse(errors=(rc.error_line("bedrock-converse", 403, bedrock_403()),),
                            extra_files={"upstream_errors.jsonl": row + "\n"})

        for name, request_id, publishes in (("placeholder", "req_REDACTED", True),
                                            ("raw id", "req_" + "0Ab" * 8, False)):
            with self.subTest(name):
                self.fresh()
                built = self.build([excerpt_plan(request_id)])
                self.assertTrue(any(request_id in text for text in built.raw_texts))

                if publishes:
                    final = report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)
                    done = subprocess.run(["bash", SCRUB, "--check", final], capture_output=True, text=True,
                                          check=False)
                    self.assertEqual(done.returncode, 0, done.stderr)
                else:
                    with self.assertRaises(report.Unpublishable):
                        report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)

    def test_the_scrub_check_catches_the_planted_key_in_a_plain_file(self) -> None:
        directory = os.path.join(self._tmp.name, "control")
        os.mkdir(directory)
        with open(os.path.join(directory, "x.md"), "w", encoding="ascii") as handle:
            handle.write("sk-" + "ant-api03-" + "Q" * 40 + "\n")

        done = subprocess.run(["bash", SCRUB, "--check", directory], capture_output=True, text=True, check=False)

        self.assertEqual(done.returncode, 1)


def _rust_labels(path: str, enum: str, fn: Optional[str] = None) -> List[str]:
    """The string arms of `impl <enum>`, or of its `fn <fn>` alone, in
    source order; labels may be snake_case or kebab-case."""
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    body = re.search(rf"impl {enum} \{{(.*?)\n\}}", text, re.DOTALL)
    if body is None:
        raise AssertionError(f"impl {enum} not found in {path}")
    scope = body.group(1)
    if fn is not None:
        found = re.search(rf"fn {fn}\(.*?\n    \}}", scope, re.DOTALL)
        if found is None:
            raise AssertionError(f"fn {fn} not found in impl {enum}")
        scope = found.group(0)
    return re.findall(r'Self::[A-Za-z]+ => "([a-z_-]+)"', scope)


@unittest.skipUnless(os.path.isdir(CORE_WIRE_CHECK), "crates/ absent: no source to weld against")
class WeldTests(unittest.TestCase):
    """The classifier's replicas of the daemon's closed labels."""

    def test_the_learned_row_fixture_has_the_daemon_fields(self) -> None:
        with open(STATUS_HEALTH, encoding="utf-8") as handle:
            body = re.search(r"struct LearnedNegative \{(.*?)\n\}", handle.read(), re.DOTALL)
        assert body is not None, "struct LearnedNegative not found"
        fields = re.findall(r"^\s+([a-z_]+):", body.group(1), re.MULTILINE)
        self.assertEqual(sorted(LEARNED_ROW), sorted(fields))

    def test_the_usage_fixture_has_the_daemon_fields(self) -> None:
        data = json.loads(rc.usage_text())["data"]
        cases = [
            ("UsagePanel", sorted(data), "usage.rs"),
            ("UsageTotals", sorted(data["totals"]), "usage.rs"),
            ("UsageGroup", sorted(data["groups"][0]), "usage.rs"),
            ("WindowObservation", sorted(data["observation"]), "usage_health.rs"),
        ]
        for struct, keys, source in cases:
            with self.subTest(struct):
                fields = _rust_struct_fields(os.path.join(os.path.dirname(STATUS_HEALTH), source), struct)
                self.assertEqual(keys, sorted(fields))

    def test_path_classes_match_the_daemon(self) -> None:
        self.assertEqual(list(classify.PATH_CLASSES), _rust_labels(os.path.join(CORE_WIRE_CHECK, "edits.rs"), "PathClass"))

    def test_provenance_labels_match_the_daemon(self) -> None:
        labels = _rust_labels(os.path.join(CORE_WIRE_CHECK, "edits.rs"), "RejectionProvenance", "label")

        self.assertEqual(list(classify.PROVENANCES), labels)

    def test_refusal_reasons_match_the_daemon(self) -> None:
        source = os.path.join(os.path.dirname(CORE_WIRE_CHECK), "refusal_reason.rs")

        labels = _rust_labels(source, "RefusalReason", "as_str")

        self.assertEqual(list(classify.REFUSAL_REASONS), labels)

    def test_check_outcomes_match_the_daemon(self) -> None:
        source = os.path.join(rc.REPO, "crates", "routectl-router", "src", "wire_check_state.rs")

        self.assertEqual(sorted(classify.CHECK_OUTCOMES), sorted(_rust_labels(source, "CheckOutcome", "label")))

    def test_the_longest_key_the_daemon_learns_is_readable(self) -> None:
        source = os.path.join(rc.REPO, "crates", "routectl-router", "src", "field_capability.rs")
        with open(source, encoding="utf-8") as handle:
            text = handle.read()
        prefix = re.search(r'const FIELD_CAPABILITY_PREFIX: &str = "([^"]+)";', text)
        cap = re.search(r"const MAX_FIELD_PATH_BYTES: usize = (\d+);", text)
        assert prefix is not None and cap is not None

        self.assertTrue(classify.is_learned_text(prefix.group(1) + "x" * int(cap.group(1))))

    def test_legs_match_the_daemon(self) -> None:
        self.assertEqual(list(classify.LEGS), _rust_labels(os.path.join(CORE_WIRE_CHECK, "lane.rs"), "Leg"))

    def test_lane_ingress_labels_match_the_daemon(self) -> None:
        dialects = _rust_labels(os.path.join(CORE_WIRE_CHECK, "lane.rs"), "IngressDialect")
        self.assertEqual(classify.LANE_LABEL_RE.pattern.split("(")[1].split(")")[0].split("|"), dialects)

    def test_the_pointer_grammar_matches_the_daemon(self) -> None:
        with open(os.path.join(CORE_WIRE_CHECK, "path.rs"), encoding="utf-8") as handle:
            text = handle.read()

        def const(name: str) -> str:
            found = re.search(rf"const {name}: [^=]+= (.*?);", text, re.DOTALL)
            if found is None:
                raise AssertionError(f"{name} not found in path.rs")
            return found.group(1)

        self.assertEqual(int(const("MAX_WIRE_PATH_DEPTH")), classify.PATH_MAX_DEPTH)
        self.assertEqual(int(const("MAX_WIRE_PATH_LEN")), classify.PATH_MAX_CHARS)
        self.assertEqual(int(const("MAX_WIRE_KEY_LEN")), classify.PATH_KEY_MAX_CHARS)
        self.assertEqual(json.loads(const("WILDCARD_SEGMENT")), classify.PATH_WILDCARD)
        keywords = re.findall(r'"([^"]+)"', const("SCHEMA_KEYWORDS"))
        identifier = re.compile(r"[A-Za-z_][A-Za-z0-9_-]*")
        self.assertEqual(sorted(k for k in keywords if not identifier.fullmatch(k)),
                         sorted(classify.PATH_SCHEMA_SIGIL_KEYWORDS))
        self.assertIn("b.is_ascii_alphabetic() || b == b'_'", text)
        self.assertIn("b.is_ascii_alphanumeric() || b == b'_' || b == b'-'", text)

    def test_leg_files_match_what_the_rig_writes(self) -> None:
        with open(CAPTURE_FIXTURES, encoding="utf-8") as handle:
            text = handle.read()
        for name in legs.LEG_FILES:
            with self.subTest(name):
                self.assertIn(f'> "$tmp/{name}"', text)


_AWS_BEDROCK_DOCS = re.compile(r"https://docs\.aws\.amazon\.com/bedrock/\S+")
_BEDROCK_RECORDING = re.compile(
    r"crates/[a-z0-9-]+/tests/fixtures/bedrock_[a-z0-9_]+\.json"
    r"|crates/routectl-router/tests/fixtures/rejections/bedrock/[a-z0-9-]+\.json"
)


def _bedrock_source_allowed(rule: refusal.Rule) -> bool:
    return bool(_AWS_BEDROCK_DOCS.fullmatch(rule.source)
                or (rule.phrase is not None and _BEDROCK_RECORDING.fullmatch(rule.source)))


def _json_strings(value: object) -> List[str]:
    if isinstance(value, str):
        return [value]
    if isinstance(value, dict):
        return [s for v in value.values() for s in _json_strings(v)]
    if isinstance(value, list):
        return [s for v in value for s in _json_strings(v)]
    return []


class RulesTableTests(unittest.TestCase):
    def test_the_committed_table_loads(self) -> None:
        rules = refusal.load_rules(report.RULES_TSV)

        self.assertTrue(all(r.source for r in rules))

    @unittest.skipUnless(os.path.isdir(CORE_WIRE_CHECK), "crates/ absent: cited sources not in this tree")
    def test_every_cited_repo_path_exists(self) -> None:
        cited_paths = [r.source for r in refusal.load_rules(report.RULES_TSV) if not r.source.startswith("https://")]
        self.assertTrue(cited_paths)
        for path in cited_paths:
            with self.subTest(path):
                self.assertTrue(os.path.exists(os.path.join(rc.REPO, path)))

    def test_every_bedrock_rule_cites_aws_or_a_recording(self) -> None:
        bedrock = [r for r in refusal.load_rules(report.RULES_TSV) if r.bedrock]
        self.assertTrue(bedrock)
        for rule in bedrock:
            with self.subTest(rule.line):
                self.assertTrue(_bedrock_source_allowed(rule), rule.source)

    def test_the_bedrock_source_rule_accepts_only_aws_docs_and_bedrock_recordings(self) -> None:
        template = refusal.load_rules(report.RULES_TSV)[0]
        cases = [
            ("aws-doc", "https://docs.aws.amazon.com/bedrock/latest/userguide/data-retention.html", "x", True),
            ("bedrock-prefixed-fixture", "crates/routectl-providers/tests/fixtures/bedrock_403_detail_strings.json",
             "x", True),
            ("bedrock-rejection-capture",
             "crates/routectl-router/tests/fixtures/rejections/bedrock/input-too-long-invoke.json", "x", True),
            ("recording-without-phrase",
             "crates/routectl-router/tests/fixtures/rejections/bedrock/input-too-long-invoke.json", None, False),
            ("anthropic-api-rejection",
             "crates/routectl-router/tests/fixtures/rejections/anthropic-api/thinking-display-enum.json", "x", False),
            ("openai-compat-rejection",
             "crates/routectl-router/tests/fixtures/rejections/openai-compat/model-unsupported-on-route-control-mantle.json",
             "x", False),
            ("nested-under-bedrock",
             "crates/routectl-router/tests/fixtures/rejections/bedrock/sub/input-too-long-invoke.json", "x", False),
            ("other-crate-rejections",
             "crates/routectl-providers/tests/fixtures/rejections/bedrock/input-too-long-invoke.json", "x", False),
            ("vendor-doc", "https://platform.claude.com/docs/en/api/errors", "x", False),
        ]
        for name, source, phrase, allowed in cases:
            with self.subTest(name):
                rule = replace(template, source=source, phrase=phrase)

                self.assertEqual(_bedrock_source_allowed(rule), allowed)

    @unittest.skipUnless(os.path.isdir(CORE_WIRE_CHECK), "crates/ absent: cited sources not in this tree")
    def test_every_recording_cited_phrase_is_in_its_recording(self) -> None:
        cited = [r for r in refusal.load_rules(report.RULES_TSV)
                 if r.phrase is not None and not r.source.startswith("https://")]
        self.assertTrue(cited)
        for rule in cited:
            with self.subTest(rule.line):
                with open(os.path.join(rc.REPO, rule.source), encoding="utf-8") as handle:
                    texts = _json_strings(json.load(handle))

                self.assertTrue(any(rule.phrase in text for text in texts), rule.phrase)

    def test_the_egress_column_is_a_closed_set(self) -> None:
        cases = [
            ("bedrock", (True, None)),
            ("bedrock-mantle", (True, "bedrock-mantle")),
            ("other", (False, None)),
            ("bedrock-converse", None),
            ("mantle", None),
        ]
        for egress, want in cases:
            with self.subTest(egress), tempfile.TemporaryDirectory() as tmp:
                path = os.path.join(tmp, "rules.tsv")
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write("\t".join(refusal.COLUMNS) + "\n")
                    handle.write(f"{egress}\t400\t-\tFAILED\tx\tsrc\n")

                if want is None:
                    with self.assertRaisesRegex(refusal.RefusalError, r":2: egress"):
                        refusal.load_rules(path)
                else:
                    rule = refusal.load_rules(path)[0]
                    self.assertEqual((rule.bedrock, rule.lane), want)

    def test_a_malformed_row_is_refused_naming_its_line(self) -> None:
        with tempfile.NamedTemporaryFile("w", suffix=".tsv", delete=False) as handle:
            handle.write("\t".join(refusal.COLUMNS) + "\n")
            handle.write("bedrock\t403\t-\tPASS\tx\tsrc\n")
        try:
            with self.assertRaisesRegex(refusal.RefusalError, r":2: outcome"):
                refusal.load_rules(handle.name)
        finally:
            os.unlink(handle.name)


if __name__ == "__main__":
    unittest.main()
