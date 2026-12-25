"""The facts classify keeps beside a cell's outcome: rejection provenance,
the driver's exit, and the markers naming FINDING causes without a row.

Run dirs come from report_cells.build_run (ledger.RunLedger and the real
cell_evidence.py writer); health snapshots are the recorded ones with rows
edited. The provenance and refusal-reason replicas are welded to the Rust
source in test_report WeldTests.
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from typing import Callable, List, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan, plant  # noqa: E402
from test_report import LEARNED_ROW  # noqa: E402

import classify  # noqa: E402
import report  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"
CHAT_LANE = "chat->openai-compat"
RING_LANE = "responses->openai-responses"


def refusal_row(reason: str, count: int = 1, lane: str = CHAT_LANE) -> dict:
    return {"lane": lane, "reason": reason, "count": count, "last_seen_unix_secs": 1}


def rejection_row(provenance: str) -> dict:
    return {"lane": CHAT_LANE, "leg": "request", "path": "/tools", "field_repair_outcome": "unrepaired",
            "provenance": provenance, "ts_unix_secs": 1}


def clean_with(edit: Callable[[dict], None]) -> str:
    return rc.edited_health("clean-control", edit)


def learned_health(*rows: dict) -> str:
    """The control with these learned rows, each LEARNED_ROW edited."""
    def edit(data: dict) -> None:
        data["learned_negatives"] = [dict(LEARNED_ROW, **row) for row in rows]

    return clean_with(edit)


def refusals(*rows: dict) -> str:
    def edit(data: dict) -> None:
        data["wire_check"]["local_refusals"] = list(rows)

    return clean_with(edit)


def rejections(*rows: dict) -> str:
    def edit(data: dict) -> None:
        data["wire_check"]["unrepaired_rejections"] = list(rows)

    return clean_with(edit)


def overflow_health(local_refusals: Sequence[dict] = ()) -> str:
    """request-leg-plant with 200 counted `missing` losses and 128
    retained, the shape of a full finding ring, and only clean checks."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        template = wc["loss_findings"][0]
        wc["loss"] = [dict(wc["loss"][0], lane=RING_LANE, path_class="missing", count=200)]
        wc["loss_findings"] = [dict(template, lane=RING_LANE, path_class="missing", path=f"/input/{i}/name")
                               for i in range(128)]
        wc["checks"] = [row for row in wc["checks"] if row["outcome"] == classify.CHECK_CLEAN]
        wc["local_refusals"] = list(local_refusals)

    return rc.edited_health("request-leg-plant", edit)


class FactsCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)

    def classify(self, plans: Sequence[CellPlan]) -> List[classify.CellResult]:
        run_dir = tempfile.mkdtemp(prefix="run-", dir=self._tmp.name)
        rc.build_run(run_dir, plans)
        built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
        return list(built.results)

    def one(self, plan: CellPlan) -> classify.CellResult:
        return self.classify([plan])[0]


class RejectionProvenanceTests(FactsCase):
    def test_rejection_provenance(self) -> None:
        for provenance in ("client_unchanged", "routectl_added"):
            with self.subTest(provenance):
                def edit(data: dict, provenance: str = provenance) -> None:
                    data["wire_check"]["unrepaired_rejections"] = [rejection_row(provenance)]

                health = rc.edited_health("request-leg-plant", edit)

                result = self.one(plant("request-leg-plant", health=health))

                self.assertEqual(result.outcome, Outcome.FINDING)
                by_class = {(f.path_class, f.provenance) for f in result.findings}
                self.assertEqual(by_class, {("changed", None), (classify.REJECTION_CLASS, provenance)})


class UnknownLabelTests(FactsCase):
    def test_unknown_label_is_snapshot_shape(self) -> None:
        cases = [
            ("provenance-unknown", rejections(rejection_row("upstream_added")),
             rejections(rejection_row("client_changed"))),
            ("provenance-missing", rejections({k: v for k, v in rejection_row("n_a").items() if k != "provenance"}),
             rejections(rejection_row("n_a"))),
            ("reason-unknown", refusals(refusal_row("tool_pairing")), refusals(refusal_row("tool-pairing"))),
            ("reason-missing", refusals({k: v for k, v in refusal_row("gemini-seed").items() if k != "reason"}),
             refusals(refusal_row("gemini-seed"))),
        ]
        for name, hostile, control in cases:
            with self.subTest(name):
                refused, accepted = self.classify([plant("clean-control", health=hostile, model="hostile"),
                                                   plant("clean-control", health=control, model="control")])

                self.assertEqual((refused.outcome, refused.reason), (Outcome.INCOMPLETE, "snapshot-shape"))
                self.assertEqual((refused.findings, refused.markers), ((), ()))
                self.assertEqual(accepted.outcome, Outcome.FINDING)


class DriverRcTests(FactsCase):
    def test_driver_rc_kept(self) -> None:
        cases: List[tuple] = [
            ("finding-rc-1", plant("request-leg-plant", driver_rc=1), Outcome.FINDING, 1),
            ("pass-rc-0", plant("clean-control"), Outcome.PASS, 0),
            ("not-run-no-evidence", plant("clean-control", state=CellState.NOT_RUN, reason="credential",
                                          detail="missing", health=None), Outcome.NOT_RUN, None),
        ]
        for name, plan, outcome, driver_rc in cases:
            with self.subTest(name):
                result = self.one(plan)

                self.assertEqual((result.outcome, result.driver_rc), (outcome, driver_rc))


def _check_loss(data: dict) -> None:
    checks = data["wire_check"]["checks"]
    checks.append(dict(checks[0], outcome="loss", count=1))


class MarkerTests(FactsCase):
    def test_markers_single_source(self) -> None:
        cases: List[tuple] = [
            ("local-refusal", plant("clean-control", health=refusals(refusal_row("tool-pairing"))),
             ("local-refusal:tool-pairing",)),
            ("local-refusal-per-reason-sorted",
             plant("clean-control", health=refusals(refusal_row("schema-size"), refusal_row("cache-ttl-order"),
                                                    refusal_row("schema-size", lane=RING_LANE))),
             ("local-refusal:cache-ttl-order", "local-refusal:schema-size")),
            ("parser-unlocalized", plant("clean-control", unlocalized=2), ("parser-unlocalized",)),
            ("verdicts-learned", plant("clean-control", learned=1), ("verdicts-learned",)),
            ("local-refusal-on-ring-overflow",
             plant("request-leg-plant", health=overflow_health([refusal_row("tool-pairing", lane=RING_LANE)])),
             ("local-refusal:tool-pairing",)),
            ("ring-overflow-alone", plant("request-leg-plant", health=overflow_health()), ()),
        ]
        for name, plan, markers in cases:
            with self.subTest(name):
                result = self.one(plan)

                self.assertEqual((result.outcome, result.markers), (Outcome.FINDING, markers))

    def test_a_loss_check_beside_its_loss_rows_adds_no_marker(self) -> None:
        health = rc.recorded_doc("request-leg-plant")["data"]["wire_check"]
        self.assertIn("loss", [row["outcome"] for row in health["checks"]])

        result = self.one(plant("request-leg-plant"))

        self.assertEqual((result.outcome, result.markers), (Outcome.FINDING, ()))
        self.assertEqual([(f.leg, f.path_class, f.path) for f in result.findings], [("request", "changed", "/input")])

    def test_a_loss_check_with_no_loss_counted_is_never_a_pass(self) -> None:
        result = self.one(plant("clean-control", health=clean_with(_check_loss)))

        self.assertEqual((result.outcome, result.reason, result.markers),
                         (Outcome.INCOMPLETE, "wire-check", ()))

    def test_a_zero_count_local_refusal_is_no_marker(self) -> None:
        result = self.one(plant("clean-control", health=refusals(refusal_row("tool-pairing", count=0))))

        self.assertEqual((result.outcome, result.markers), (Outcome.PASS, ()))

    def test_a_marker_is_never_on_a_non_finding(self) -> None:
        result = self.one(plant("clean-control", unlocalized=2, trace_ingress="anthropic"))

        self.assertEqual((result.outcome, result.reason, result.markers), (Outcome.FAILED, "ingress", ()))


class LearnedVerdictTests(FactsCase):
    def test_each_distinct_verdict_is_kept_sorted_with_its_value(self) -> None:
        health = learned_health(
            {"capability_key": "field:thinking.budget", "value": "ceiling:32000"}, {}, {"state_key": "other#upstream"},
            {"capability_key": "field:thinking.budget"}, {"verdict": "suspect"}, {"verdict": "verified"})

        result = self.one(plant("clean-control", health=health))

        self.assertEqual((result.outcome, result.markers, result.findings), (Outcome.FINDING, (), ()))
        self.assertEqual([(v.capability, v.value, v.verdict) for v in result.learned], [
            ("field:thinking.budget", None, "broken"), ("field:thinking.budget", "ceiling:32000", "broken"),
            ("web_search", None, "broken"), ("web_search", None, "suspect"),
        ])

    def test_text_the_daemon_cannot_have_admitted_is_snapshot_shape(self) -> None:
        longest = "k" * classify.LEARNED_MAX_CHARS
        rows = [("space", "web search"), ("empty", ""), ("too long", longest + "k"), ("newline", "web\n"),
                ("control byte", "a\x1b[2m"), ("non-ascii", "recherche-\u00e9"), ("number", 7)]
        cases = [(f"{key} {name}", {key: value}, "INCOMPLETE") for key in ("capability_key", "value", "verdict")
                 for name, value in rows]
        cases += [("null capability", {"capability_key": None}, "INCOMPLETE"),
                  ("null verdict", {"verdict": None}, "INCOMPLETE")]
        cases += [(f"longest {key}", {key: longest}, "FINDING") for key in ("capability_key", "value", "verdict")]
        cases += [("a verified row is read too", {"verdict": "verified", "value": "a b"}, "INCOMPLETE")]
        plans = [plant("clean-control", model=f"m{n}", health=learned_health(row))
                 for n, (_, row, _) in enumerate(cases)]

        for (name, _, outcome), result in zip(cases, self.classify(plans)):
            with self.subTest(name):
                self.assertEqual((result.outcome.value, result.reason),
                                 (outcome, "snapshot-shape" if outcome == "INCOMPLETE" else None))

    def test_a_missing_value_is_snapshot_shape(self) -> None:
        def edit(data: dict) -> None:
            data["learned_negatives"] = [{k: v for k, v in LEARNED_ROW.items() if k != "value"}]

        result = self.one(plant("clean-control", health=clean_with(edit)))

        self.assertEqual((result.outcome, result.reason), (Outcome.INCOMPLETE, "snapshot-shape"))


if __name__ == "__main__":
    unittest.main()
