"""compare.py: the inputs half (models, harness pins, compiled clients).

Both sides start from inputs_fixture.run_inputs and differ only by what
each test replaces, so every listed change is one the test made.
"""

from __future__ import annotations

import os
import sys
import unittest
from dataclasses import replace

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import inputs_fixture  # noqa: E402

import compare  # noqa: E402
from compare import ModelChange, VersionChange  # noqa: E402
from ledger import ModelRow, RunInputs  # noqa: E402

LANE = "openai-responses"
KEPT = ModelRow(LANE, "fixture-codex", "gpt-fixture", "primary", "gpt", "yes")
RETIERED = ModelRow(LANE, "fixture-retier", "gpt-retier", "listed", "gpt", "no")
REPOINTED = ModelRow(LANE, "fixture-repoint", "gpt-repoint-1", "extra", "gpt", "no")
GONE = ModelRow(LANE, "fixture-gone", "gpt-gone", "listed", "gpt", "no")
NEW = ModelRow(LANE, "fixture-new", "gpt-new", "extra", "gpt", "yes")


def with_models(*rows: ModelRow) -> RunInputs:
    return replace(inputs_fixture.run_inputs(), models=rows)


def model_pair() -> "tuple[RunInputs, RunInputs]":
    baseline = with_models(KEPT, RETIERED, REPOINTED, GONE)
    current = with_models(
        KEPT, replace(RETIERED, tier="extra"), replace(REPOINTED, upstream="gpt-repoint-2"), NEW,
    )
    return baseline, current


class ModelChangesTest(unittest.TestCase):
    def test_model_changes(self) -> None:
        baseline, current = model_pair()

        diff = compare.diff_inputs(baseline, current)

        self.assertEqual(diff.models_new, (NEW,))
        self.assertEqual(diff.models_gone, (GONE,))
        self.assertEqual(diff.tier_changed, (ModelChange(LANE, "fixture-retier", "listed", "extra"),))
        self.assertEqual(
            diff.upstream_changed, (ModelChange(LANE, "fixture-repoint", "gpt-repoint-1", "gpt-repoint-2"),),
        )

    def test_same_nickname_on_another_lane_is_a_different_model(self) -> None:
        moved = replace(GONE, lane="bedrock-converse")
        baseline, current = with_models(KEPT, GONE), with_models(KEPT, moved)

        diff = compare.diff_inputs(baseline, current)

        self.assertEqual((diff.models_new, diff.models_gone), ((moved,), (GONE,)))
        self.assertEqual(diff.baseline_less, frozenset())

    def test_upstream_change_is_baseline_less(self) -> None:
        baseline, current = model_pair()

        diff = compare.diff_inputs(baseline, current)

        self.assertIn((LANE, "fixture-repoint"), diff.baseline_less)
        self.assertNotIn((LANE, "fixture-retier"), diff.baseline_less)
        self.assertEqual(diff.baseline_less, frozenset({(LANE, "fixture-repoint")}))


class VersionChangesTest(unittest.TestCase):
    def test_version_changes(self) -> None:
        baseline = inputs_fixture.run_inputs()
        pins = {
            "claude": "2.0.1", "codex": "0.101.0", "pi": "0.51.0", "hermes": "v2026.2.1",
            "hermes_commit": "f" * 40,
        }
        for name, new in pins.items():
            with self.subTest(pin=name):
                current = replace(baseline, harness=replace(baseline.harness, **{name: new}))

                diff = compare.diff_inputs(baseline, current)

                old = getattr(baseline.harness, name)
                self.assertEqual([(c.name, c.old, c.new) for c in diff.harness], [(name, old, new)])
                self.assertEqual(diff.compiled_clients, ())
        for name, new in (("claude", "2.0.2"), ("codex", "unknown")):
            with self.subTest(compiled=name):
                current = replace(baseline, compiled_clients=replace(baseline.compiled_clients, **{name: new}))

                diff = compare.diff_inputs(baseline, current)

                old = getattr(baseline.compiled_clients, name)
                self.assertEqual([(c.name, c.old, c.new) for c in diff.compiled_clients], [(name, old, new)])
                self.assertEqual(diff.harness, ())

    def test_version_change_carries_the_summary_label(self) -> None:
        baseline = inputs_fixture.run_inputs()
        current = replace(baseline, harness=replace(baseline.harness, hermes_commit="f" * 40))

        diff = compare.diff_inputs(baseline, current)

        self.assertEqual(
            diff.harness, (VersionChange("hermes_commit", "hermes commit", baseline.harness.hermes_commit, "f" * 40),),
        )

    def test_as_of_alone_is_not_a_version_change(self) -> None:
        baseline = inputs_fixture.run_inputs()
        current = replace(baseline, harness=replace(baseline.harness, as_of="2026-12-01"))

        self.assertEqual(compare.diff_inputs(baseline, current).harness, ())


class IdenticalInputsTest(unittest.TestCase):
    def test_identical_inputs_no_changes(self) -> None:
        baseline, current = model_pair()
        changed = compare.diff_inputs(baseline, current)
        self.assertTrue(changed.models_new and changed.models_gone and changed.tier_changed
                        and changed.upstream_changed and changed.baseline_less)

        same = compare.diff_inputs(baseline, baseline)

        self.assertEqual(same, compare.InputsDiff((), (), (), (), (), (), frozenset(), (), ()))


class EditedFilesTest(unittest.TestCase):
    FIELDS = ("case_files", "lane_configs")

    def test_a_file_both_runs_used_with_another_digest_is_edited(self) -> None:
        then = {"a": "1" * 64, "b": "2" * 64, "c": "3" * 64}
        rows = (
            ("same", then, ()),
            ("two edited", {**then, "c": "4" * 64, "a": "5" * 64}, ("a", "c")),
            ("one no longer used, one first used", {"a": "1" * 64, "b": "2" * 64, "d": "4" * 64}, ()),
        )
        base = inputs_fixture.run_inputs()
        for field in self.FIELDS:
            for name, now, edited in rows:
                with self.subTest(field, row=name):
                    diff = compare.diff_inputs(replace(base, **{field: then}), replace(base, **{field: now}))

                    got = {f: getattr(diff, f) for f in self.FIELDS}
                    self.assertEqual(got, {**dict.fromkeys(self.FIELDS, ()), field: edited})

    def test_a_side_without_digests_leaves_the_edits_not_known(self) -> None:
        good = inputs_fixture.run_inputs()
        older = replace(good, only=None, case_files=None, lane_configs=None)
        for name, then, now in (("baseline", older, good), ("run", good, older), ("both", older, older)):
            with self.subTest(name):
                diff = compare.diff_inputs(then, now)

                self.assertEqual((diff.case_files, diff.lane_configs), (None, None))


class RefusalTest(unittest.TestCase):
    def test_refuses_inputs_it_cannot_compare(self) -> None:
        good = inputs_fixture.run_inputs()
        cases = {
            "baseline schema 1 models": (replace(good, models=None), good, "baseline inputs record no models"),
            "current schema 1 harness": (good, replace(good, harness=None), "current inputs record no harness"),
            "current schema 1 compiled": (good, replace(good, compiled_clients=None),
                                          "current inputs record no compiled"),
            "duplicate nickname": (with_models(KEPT, replace(KEPT, upstream="other")), good,
                                   "nickname fixture-codex twice"),
        }
        for name, (baseline, current, message) in cases.items():
            with self.subTest(name):
                with self.assertRaisesRegex(compare.CompareError, message):
                    compare.diff_inputs(baseline, current)


if __name__ == "__main__":
    unittest.main()
