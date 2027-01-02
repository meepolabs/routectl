"""report.py: the recorded inputs (models.tsv digest, image, harness pins,
compiled-vs-harness lines, model sources) and sources_summary.

Run dirs come from report_cells (the real ledger writer); the recorded
inputs start from matrix.run_inputs over the committed tree, so the
cells.tsv and models.tsv digests match disk unless a test changes them.
"""

from __future__ import annotations

import json
import os
import sys
import unittest
from dataclasses import replace
from typing import List

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import plant  # noqa: E402
from test_report import GENERATED, RunCase  # noqa: E402
from test_report_use import PaidRoot, table_rows  # noqa: E402

import ledger  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
import sources_summary  # noqa: E402
from ledger import CompiledClients, HarnessPins, ModelRow, ModelSourceRow, RunLedger  # noqa: E402

HAND_LANE = "openai-responses"
REFRESHED_LANE = "bedrock-converse"
HARNESS = HarnessPins(
    claude="2.1.7", codex="0.130.0", pi="1.8.2", hermes="v2026.11.20",
    hermes_commit="89abcdef0123456789abcdef0123456789abcdef", as_of="2026-11-30",
)
TWO_LANE_MODELS = (
    ModelRow(HAND_LANE, "fixture-codex", "gpt-fixture", "primary", "gpt", "yes"),
    ModelRow(REFRESHED_LANE, "converse-a", "us.vendor.a-1", "primary", "a", "yes"),
    ModelRow(REFRESHED_LANE, "converse-b", "us.vendor.b-1", "extra", "b", "no"),
    ModelRow(REFRESHED_LANE, "converse-c", "us.vendor.c-1", "extra", "c", "yes"),
    ModelRow(REFRESHED_LANE, "converse-d", "us.vendor.d-1", "listed", "d", "no"),
    ModelRow(REFRESHED_LANE, "converse-e", "us.vendor.e-1", "listed", "e", "no"),
)
TWO_LANE_SOURCES = (
    ModelSourceRow(HAND_LANE, "hand", "2026-10-15", "hand-picked in lane config", "hand-unverified"),
    ModelSourceRow(REFRESHED_LANE, "refreshed", "2026-12-01", "bedrock ListFoundationModels",
                   "bedrock-lifecycle-active"),
)
DIGEST_LINE = "- `run.json` was expanded from a different `models.tsv` than the one on disk"
NULL_IMAGE_LINE = "- `run.json` refused: image is null, so nothing records which capture image ran"


def committed_inputs(**changes: object) -> ledger.RunInputs:
    return replace(rc.matrix.run_inputs(rc.PATHS), **changes)  # type: ignore[arg-type]


def header(built: report.Built) -> List[str]:
    text = built.files[report.REPORT_MD]
    return text[: text.index("Cells: ")].splitlines()


class ModelsDigestTests(RunCase):
    def build_at(self, root: PaidRoot) -> report.Built:
        rc.build_run(self.run_dir, [plant("clean-control")])
        return report.build(self.run_dir, root.paths, report.context(root.paths, None), GENERATED)

    def test_a_models_tsv_changed_on_disk_makes_the_run_incomplete(self) -> None:
        root = PaidRoot(self._tmp.name, "")
        with open(root.paths.models_tsv, "a", encoding="utf-8") as handle:
            handle.write("# edited after the run\n")

        built = self.build_at(root)

        self.assertFalse(built.complete)
        self.assertIn(DIGEST_LINE, header(built))

    def test_a_models_tsv_matching_the_recorded_digest_adds_no_line(self) -> None:
        built = self.build_at(PaidRoot(self._tmp.name, ""))

        self.assertTrue(built.complete)
        self.assertNotIn("different `models.tsv`", built.files[report.REPORT_MD])


class ImageTests(RunCase):
    def test_a_null_image_publishes_incomplete_with_its_reason(self) -> None:
        led = RunLedger.new(committed_inputs(), [plant("clean-control").spec()]).with_identity(rc.IDENTITY)
        ledger.write_atomic(os.path.join(self.run_dir, "run.json"), led)

        built = report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

        self.assertFalse(built.complete)
        self.assertIn(NULL_IMAGE_LINE, header(built))
        self.assertFalse(any(line.startswith("Image: ") for line in header(built)))

    def test_a_recorded_image_is_shown_and_not_refused(self) -> None:
        built = self.build([plant("clean-control")])

        self.assertTrue(built.complete)
        self.assertIn("Image: " + mdtext.esc(rc.IMAGE), header(built))
        self.assertNotIn("image is null", built.files[report.REPORT_MD])


class CellTimeLimitHeaderTests(RunCase):
    def test_the_header_shows_the_recorded_limit(self) -> None:
        for recorded, shown in ((600, "600"), (45, "45"), (2.5, "2.5")):
            with self.subTest(recorded):
                self.fresh()

                built = self.build([plant("clean-control")], cell_timeout_s=recorded)

                self.assertTrue(built.complete)
                limits = [line for line in header(built) if line.startswith("Cell time limit: ")]
                self.assertEqual(limits, [f"Cell time limit: {shown} s"])


class HarnessHeaderTests(RunCase):
    def built_with(self, compiled: CompiledClients) -> report.Built:
        self.fresh()
        inputs = committed_inputs(harness=HARNESS, compiled_clients=compiled)
        return self.build([plant("clean-control"), plant("request-leg-plant")], inputs=inputs)

    def test_the_header_shows_every_pin_with_its_as_of(self) -> None:
        built = self.built_with(CompiledClients(claude=HARNESS.claude, codex=HARNESS.codex))

        e = mdtext.esc
        expected = (f"Harness pins (as of 2026-11-30): claude {e(HARNESS.claude)}, codex {e(HARNESS.codex)}, "
                    f"pi {e(HARNESS.pi)}, hermes {e(HARNESS.hermes)}, hermes commit {HARNESS.hermes_commit}")
        self.assertIn(expected, header(built))

    def test_each_client_line_shows_compiled_beside_harness_and_the_gap(self) -> None:
        e = mdtext.esc
        cases = [
            ("same", CompiledClients(claude=HARNESS.claude, codex=HARNESS.codex),
             f"routectl presents Claude Code {e(HARNESS.claude)} / harness {e(HARNESS.claude)} (same)",
             f"routectl presents Codex {e(HARNESS.codex)} / harness {e(HARNESS.codex)} (same)"),
            ("differs", CompiledClients(claude="2.0.9", codex="0.129.1"),
             f"routectl presents Claude Code {e('2.0.9')} / harness {e(HARNESS.claude)} (differs)",
             f"routectl presents Codex {e('0.129.1')} / harness {e(HARNESS.codex)} (differs)"),
            ("unknown", CompiledClients(claude="unknown", codex="unknown"),
             f"routectl presents Claude Code unknown / harness {e(HARNESS.claude)} (not compared)",
             f"routectl presents Codex unknown / harness {e(HARNESS.codex)} (not compared)"),
        ]
        for name, compiled, claude_line, codex_line in cases:
            with self.subTest(name):
                lines = header(self.built_with(compiled))

                self.assertIn(claude_line, lines)
                self.assertIn(codex_line, lines)

    def test_the_compiled_gap_never_changes_status_or_tallies(self) -> None:
        same = self.built_with(CompiledClients(claude=HARNESS.claude, codex=HARNESS.codex))
        gap = self.built_with(CompiledClients(claude="1.0.0", codex="unknown"))

        def verdict(built: report.Built) -> List[str]:
            return [line for line in built.files[report.REPORT_MD].splitlines()
                    if line.startswith(("Status: ", "- ", "Cells: "))]

        self.assertTrue(same.complete)
        self.assertEqual(same.complete, gap.complete)
        self.assertEqual(verdict(same), verdict(gap))
        self.assertEqual([r.outcome for r in same.results], [r.outcome for r in gap.results])
        self.assertIn("Status: COMPLETE", verdict(gap))


class SourcesTableTests(RunCase):
    def two_lane_report(self) -> str:
        inputs = committed_inputs(models=TWO_LANE_MODELS, model_sources=TWO_LANE_SOURCES)
        return self.build([plant("clean-control")], inputs=inputs).files[report.REPORT_MD]

    def test_only_the_hand_lane_is_not_refreshed_and_the_count_says_one_of_two(self) -> None:
        text = self.two_lane_report()
        rows = table_rows(text, "Model sources")

        self.assertEqual(sorted(rows), sorted([HAND_LANE, REFRESHED_LANE]))
        self.assertEqual(rows[HAND_LANE][0], "hand NOT REFRESHED")
        self.assertEqual(rows[REFRESHED_LANE][0], "refreshed")
        self.assertEqual(text.count(sources_summary.NOT_REFRESHED), 1)
        self.assertIn("\nmodels refreshed: 1 of 2 lanes\n", text)

    def test_each_row_shows_as_of_source_window_primary_extras_and_listed_count(self) -> None:
        rows = table_rows(self.two_lane_report(), "Model sources")

        e = mdtext.esc
        self.assertEqual(rows[REFRESHED_LANE], [
            "refreshed", "2026-12-01", e("bedrock ListFoundationModels"), "bedrock-lifecycle-active",
            "converse-a", "converse-b, converse-c", "2",
        ])
        self.assertEqual(rows[HAND_LANE], [
            "hand NOT REFRESHED", "2026-10-15", e("hand-picked in lane config"), "hand-unverified",
            "fixture-codex", "-", "0",
        ])

    def test_the_committed_sources_render_with_their_refreshed_count(self) -> None:
        text = self.build([plant("clean-control")]).files[report.REPORT_MD]
        sources = rc.matrix.run_inputs(rc.PATHS).model_sources
        refreshed = sum(1 for row in sources if row.state == "refreshed")

        self.assertEqual(len(table_rows(text, "Model sources")), len(sources))
        self.assertEqual(refreshed, 7)
        self.assertIn(f"\nmodels refreshed: {refreshed} of {len(sources)} lanes\n", text)

    def test_a_recorded_string_reaches_the_table_through_the_escaper(self) -> None:
        models = (replace(TWO_LANE_MODELS[0], nickname="x|`[a](b)` www.example.com"),) + TWO_LANE_MODELS[1:]
        inputs = committed_inputs(models=models, model_sources=TWO_LANE_SOURCES)

        text = self.build([plant("clean-control")], inputs=inputs).files[report.REPORT_MD]

        self.assertIn(mdtext.esc("x|`[a](b)` www.example.com"), text)
        self.assertNotIn("www.example", text)

    def test_a_key_shaped_recorded_string_stops_the_publish(self) -> None:
        planted = "sk-" + "ant-api03-" + "Q" * 40
        sources = (replace(TWO_LANE_SOURCES[0], source=planted + " x"), TWO_LANE_SOURCES[1])
        inputs = committed_inputs(models=TWO_LANE_MODELS, model_sources=sources)
        built = self.build([plant("clean-control")], inputs=inputs)
        self.assertNotIn(planted, built.files[report.REPORT_MD])

        with self.assertRaises(report.Unpublishable):
            report.publish(self.run_dir, "20261012T180000Z", built.files, built.raw_texts)

    def test_a_refused_file_name_is_not_quoted(self) -> None:
        rows = [
            ("refused name", field, "Odd Name" + suffix, "d" * 64,
             f"inputs.{field} holds a name that is not a {suffix} file name")
            for field, suffix in (("case_files", ".json"), ("lane_configs", ".toml"))
        ] + [
            ("refused digest", field, "oddname" + suffix, "d" * 63,
             f"inputs.{field} holds a digest that is not 64 lowercase hex digits")
            for field, suffix in (("case_files", ".json"), ("lane_configs", ".toml"))
        ]
        rc.build_run(self.run_dir, [plant("clean-control")])
        path = os.path.join(self.run_dir, report.RUN_JSON)
        with open(path, encoding="ascii") as handle:
            recorded = json.load(handle)
        for case, field, name, digest, said in rows:
            with self.subTest(case, field=field):
                text = json.dumps({**recorded, "inputs": {**recorded["inputs"], field: {name: digest}}})
                with open(path, "w", encoding="ascii") as handle:
                    handle.write(text)

                with self.assertRaises(ledger.LedgerError) as caught:
                    RunLedger.from_json(text)
                built = report.build(self.run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)

                self.assertEqual(str(caught.exception), said)
                self.assertFalse(built.complete)
                shown = built.files[report.REPORT_MD]
                self.assertIn(mdtext.esc(said), shown)
                self.assertNotIn(mdtext.esc(name), shown)


class SummarizeTests(unittest.TestCase):
    def test_lanes_follow_the_sources_order_with_their_rows(self) -> None:
        summary = sources_summary.summarize(TWO_LANE_MODELS, TWO_LANE_SOURCES)

        self.assertEqual([lane.lane for lane in summary.lanes], [HAND_LANE, REFRESHED_LANE])
        refreshed = summary.lanes[1]
        self.assertEqual((refreshed.primaries, refreshed.extras, refreshed.listed),
                         (("converse-a",), ("converse-b", "converse-c"), 2))
        self.assertEqual((summary.refreshed, summary.total), (1, 2))
        self.assertEqual(sources_summary.refreshed_line(summary), "models refreshed: 1 of 2 lanes")

    def test_only_the_exact_refreshed_state_counts(self) -> None:
        for state in ("hand", "Refreshed", "refreshed ", "stale"):
            with self.subTest(state):
                sources = (replace(TWO_LANE_SOURCES[1], state=state),)
                summary = sources_summary.summarize(TWO_LANE_MODELS, sources)

                self.assertFalse(summary.lanes[0].refreshed)
                self.assertEqual(summary.refreshed, 0)


if __name__ == "__main__":
    unittest.main()
