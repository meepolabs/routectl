"""decide_md.py: the Changes, New findings and Standing findings sections.

One baseline run and one current run, each built once through
report_cells.build_run (ledger.RunLedger and the real cell_evidence.py
writer), classified by report.build, written by cells_record.text and read
back by cells_record.load, then compared by compare.compare_cells. The
inputs diff compares the current run's recorded inputs with a baseline
copy edited in harness pins, compiled clients and models. Only the hostile
path and source rows build compare values by hand: the strict loaders
refuse such text before it can reach a record.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
import unittest
from dataclasses import replace
from typing import Dict, List, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_classify_facts import refusal_row, refusals  # noqa: E402
from test_report import HOSTILE, PERMISSION_403  # noqa: E402

import cells_record  # noqa: E402
import compare  # noqa: E402
import decide_md  # noqa: E402
import ledger  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
from cells_record import FindingRecord, Record  # noqa: E402
from classify import CellResult  # noqa: E402
from compare import BrokenCell, CellKeys, CellsDiff, Change, FindingKey, InputsDiff, Item  # noqa: E402
from ledger import CellState, ModelRow, Outcome, RunInputs  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"
DRIVER, INGRESS, LANE = "codex.sh", "openai-responses", "openai-responses"
WIRE_LANE = "responses->openai-responses"
LOSS = rc.edited_health("request-leg-plant", lambda data: None)
REFUSAL = refusals(refusal_row("tool-pairing"))
REFUSED_EXCERPT = "you do not have permission"
UPSTREAM_ROW = json.dumps({"excerpt": REFUSED_EXCERPT, "provider_kind": "openai-compat", "status": 403})
# The model on this lane whose upstream the current inputs record.
LISTED_MODEL = "fixture-codex"


def cell(model: str, health: str = "", **kw: object) -> CellPlan:
    """A cell on the one driver and lane; health "" = the clean control."""
    return CellPlan(driver=DRIVER, ingress=INGRESS, lane=LANE, model=model,
                    health=health or rc.recorded("clean-control"), **kw)  # type: ignore[arg-type]


def refused(model: str, excerpt_row: str = UPSTREAM_ROW) -> CellPlan:
    return cell(model, driver_rc=1, errors=(rc.error_line("openai-compat", 403, PERMISSION_403),),
                extra_files={"upstream_errors.jsonl": excerpt_row + "\n"})


BASELINE = (
    cell("hidden-x", LOSS), cell("hidden-y"), cell("fixed", LOSS), cell("lost"), cell(LISTED_MODEL),
    cell("dropped"), cell("gone"), cell("held-then", state=CellState.NOT_RUN, reason="held", detail="account-on-hold"),
)
CURRENT = (
    cell("hidden-x", LOSS), cell("hidden-y", LOSS), cell("fixed"), cell("lost", driver_rc=1),
    refused(LISTED_MODEL), cell("dropped", state=CellState.NOT_RUN, reason="credential", detail="missing"),
    cell("added", REFUSAL), cell("held-then", driver_rc=1), cell("added-failing", driver_rc=1),
)


def raw_id(model: str) -> str:
    return next(p.cell_id for p in BASELINE + CURRENT if p.model == model)


def cid(model: str) -> str:
    """The cell id as report.md shows it: through mdtext.esc."""
    return mdtext.esc(raw_id(model))


def _run(tmp: str, name: str, plans: Sequence[CellPlan]) -> Tuple[Tuple[Record, ...], Tuple[CellResult, ...],
                                                                   RunInputs]:
    run_dir = os.path.join(tmp, name)
    rc.build_run(run_dir, plans)
    built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
    path = os.path.join(run_dir, report.RUN_JSON)
    with open(path, "rb") as handle:
        digest = hashlib.sha256(handle.read()).hexdigest()
    header = cells_record.Header(complete=built.complete, partial=True, run_json_sha256=digest)
    records = cells_record.load(cells_record.text(header, cells_record.records(built.results))).records
    return records, built.results, ledger.load(path).inputs


def baseline_inputs(current: RunInputs) -> RunInputs:
    """The current inputs as a baseline that had an older codex pin and
    Claude client, one model fewer, one model more, one tier and one
    upstream different."""
    assert current.harness and current.compiled_clients and current.models
    models = list(current.models)
    new_row = models.pop()
    tiered = next(i for i, r in enumerate(models) if r.tier == "extra")
    repointed = next(i for i, r in enumerate(models) if r.lane == "anthropic-api")
    models[tiered] = replace(models[tiered], tier="listed")
    models[repointed] = replace(models[repointed], upstream="claude-opus-4-7")
    models.append(ModelRow(new_row.lane, "retired-model", "retired-upstream", "listed", new_row.family, "no"))
    return replace(current, harness=replace(current.harness, codex="0.173.0"),
                   compiled_clients=replace(current.compiled_clients, claude="2.1.290"), models=tuple(models))


class _Pair:
    """The run pair every test here shares: build_run spawns the evidence
    writer per cell, so each run is built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    baseline: Tuple[Record, ...]
    current: Tuple[Record, ...]
    results: Tuple[CellResult, ...]
    inputs: RunInputs

    @classmethod
    def get(cls) -> "type[_Pair]":
        if not hasattr(cls, "current"):
            cls._tmp = tempfile.TemporaryDirectory()
            cls.baseline, _, _ = _run(cls._tmp.name, "baseline", BASELINE)
            cls.current, cls.results, cls.inputs = _run(cls._tmp.name, "current", CURRENT)
        return cls


def tearDownModule() -> None:
    if hasattr(_Pair, "_tmp"):
        _Pair._tmp.cleanup()


def inputs_diff() -> InputsDiff:
    pair = _Pair.get()
    return compare.diff_inputs(baseline_inputs(pair.inputs), pair.inputs)


def cells_diff() -> CellsDiff:
    pair = _Pair.get()
    return compare.compare_cells(pair.current, pair.baseline, inputs_diff().baseline_less)


def text(lines: List[mdtext.Md]) -> str:
    return mdtext.lines_text(lines)


def lists(lines: List[mdtext.Md]) -> Dict[str, List[str]]:
    """{### heading: the lines under it, between the blank line after the
    heading and the next blank line}."""
    out: Dict[str, List[str]] = {}
    current = None
    for line in text(lines).splitlines():
        if line.startswith("### "):
            current = line[4:]
            out[current] = []
        elif current is not None and line == "":
            current = None if out[current] else current
        elif current is not None:
            out[current].append(line)
    return out


def table(lines: List[mdtext.Md]) -> List[List[str]]:
    """The section's table rows past the heading and rule, split by cell."""
    rows = [line for line in text(lines).splitlines() if line.startswith("| ")]
    return [row[2:-2].split(" | ") for row in rows[2:]]


def column(rows: List[List[str]], name: str) -> List[str]:
    i = decide_md.FINDING_HEADINGS.index(name)
    return [row[i] for row in rows]


class ChangesTests(unittest.TestCase):
    def test_changes_lists(self) -> None:
        pair = _Pair.get()
        harness = pair.inputs.harness
        assert harness is not None

        got = lists(decide_md.changes_section(inputs_diff(), cells_diff()))
        body = text(decide_md.changes_section(inputs_diff(), cells_diff()))

        broken = got["Newly broken cells"]
        self.assertEqual([line.split(": ")[0][2:] for line in broken],
                         [cid("hidden-y"), cid("lost"), cid(LISTED_MODEL), cid("added")])
        self.assertIn("- " + cid("lost") + ": PASS -> FAILED(driver); lost coverage, source harness failed; "
                      "regression",
                      broken)
        self.assertIn("- " + cid(LISTED_MODEL) + ": PASS -> FAILED(permission); lost coverage, source unknown; "
                      "regression",
                      broken)
        self.assertIn("- " + cid("added") + ": not in the baseline -> FINDING; 1 new; first coverage", broken)
        self.assertEqual(got["Newly fixed cells"], ["- " + cid("fixed") + ": FINDING -> PASS"])
        self.assertEqual(got["New cells"], ["- " + cid("added"), "- " + cid("added-failing")])
        self.assertEqual(got["Gone cells"], ["- " + cid("gone")])
        self.assertEqual(got["Covered cells now NOT_RUN"], ["- " + cid("dropped") + ": PASS -> NOT_RUN(credential)"])
        self.assertIn("Covered in the baseline, now NOT_RUN: 1", body.splitlines())
        self.assertEqual(got["Failing cells the baseline did not cover"], [
            "- " + cid("held-then") + ": NOT_RUN(held) -> FAILED(driver); source harness failed",
            "- " + cid("added-failing") + ": not in the baseline -> FAILED(driver); source harness failed",
        ])
        last = pair.inputs.models[-1] if pair.inputs.models else None
        assert last is not None
        self.assertEqual(got["Models new"], [f"- {last.lane} {last.nickname} (`{last.upstream}`, {last.tier})"])
        self.assertEqual(got["Models gone"], [f"- {last.lane} retired-model (`retired-upstream`, listed)"])
        changed = got["Models changed"]
        self.assertEqual(len(changed), 2)
        self.assertRegex(changed[0], r"^- \S+ \S+: tier listed -> extra$")
        self.assertRegex(changed[1], r"^- anthropic-api \S+: upstream `claude-opus-4-7` -> `claude-opus-5-5` "
                                     r"\(a different model: its cells have no baseline\)$")
        self.assertEqual(got["Harness versions changed"], [f"- codex: `0.173.0` -> `{harness.codex}`"])
        self.assertEqual(got["Compiled-client versions changed"],
                         [f"- Claude Code: `2.1.290` -> `{pair.inputs.compiled_clients.claude}`"])  # type: ignore[union-attr]

    def test_empty_lists_render_none(self) -> None:
        pair = _Pair.get()
        passed = tuple(r for r in pair.current if r.outcome is Outcome.PASS)
        same = compare.compare_cells(passed, passed, frozenset())

        got = lists(decide_md.changes_section(compare.diff_inputs(pair.inputs, pair.inputs), same))

        self.assertEqual(len(got), 13)
        self.assertEqual(got, {heading: [decide_md.NONE_LISTED] for heading in got})
        self.assertIn("Covered in the baseline, now NOT_RUN: 0",
                      text(decide_md.changes_section(compare.diff_inputs(pair.inputs, pair.inputs), same)))

    def test_no_baseline_lists_only_newly_broken(self) -> None:
        pair = _Pair.get()
        alone = compare.compare_cells(pair.current, None, frozenset())

        got = lists(decide_md.changes_section(None, alone))

        self.assertEqual([line.split(": ")[0][2:] for line in got["Newly broken cells"]],
                         [cid("hidden-x"), cid("hidden-y"), cid("added")])
        compared = {h: v for h, v in got.items() if h != "Newly broken cells"}
        self.assertEqual(compared, {h: [decide_md.NOT_COMPARED] for h in compared})
        self.assertEqual(len(compared), 12)


    def test_a_failing_cell_whose_model_changed_reads_no_baseline(self) -> None:
        pair = _Pair.get()
        d = compare.compare_cells(pair.current, pair.baseline, frozenset({(LANE, "held-then")}))

        got = lists(decide_md.changes_section(inputs_diff(), d))

        self.assertIn("- " + cid("held-then") + ": no baseline -> FAILED(driver); source harness failed",
                      got["Failing cells the baseline did not cover"])


class FindingRowTests(unittest.TestCase):
    def test_new_finding_row_columns(self) -> None:
        pair = _Pair.get()
        harness = pair.inputs.harness
        assert harness is not None

        rows = table(decide_md.new_findings_section(cells_diff(), pair.results, pair.inputs))

        by_cell = {(row[0], row[6]): row for row in rows}
        upstream = next(r.upstream for r in pair.inputs.models or () if (r.lane, r.nickname) == (LANE, LISTED_MODEL))
        self.assertEqual(by_cell[(cid(LISTED_MODEL), "-")], [
            cid(LISTED_MODEL), LANE, f"codex `{harness.codex}`", f"{LISTED_MODEL} (`{upstream}`)", rc.CASE,
            "FAILED(permission)", "-", "unknown", f"exit 1; upstream 403 openai-compat - {mdtext.esc(REFUSED_EXCERPT)}",
            "regression",
        ])
        self.assertEqual(by_cell[(cid("hidden-y"), f"{WIRE_LANE} / request / changed / /input")], [
            cid("hidden-y"), LANE, f"codex `{harness.codex}`", "hidden-y", rc.CASE, "FINDING",
            f"{WIRE_LANE} / request / changed / /input", "routectl: undeclared change", "exit 0", "regression",
        ])
        self.assertEqual(by_cell[(cid("lost"), "-")][7:], ["harness failed", "exit 1", "regression"])
        self.assertEqual(by_cell[(cid("added"), "marker local-refusal tool-pairing")][7],
                         "routectl refused locally (tool-pairing)")
        self.assertNotIn((cid("hidden-y"), "marker check-loss"), by_cell)
        self.assertTrue(all(len(row) == len(decide_md.NEW_FINDING_HEADINGS) for row in rows))

    def test_unknown_source_renders_unknown(self) -> None:
        pair = _Pair.get()

        rows = table(decide_md.new_findings_section(cells_diff(), pair.results, pair.inputs))

        sources = {row[0]: row[7] for row in rows if row[6] == "-"}
        self.assertEqual(sources[cid(LISTED_MODEL)], compare.SOURCE_UNKNOWN)
        self.assertNotIn("upstream", sources[cid(LISTED_MODEL)])
        self.assertNotIn("routectl", sources[cid(LISTED_MODEL)])

    def test_a_cell_without_its_result_is_refused(self) -> None:
        pair = _Pair.get()
        missing = tuple(r for r in pair.results if r.entry.spec.id != raw_id("hidden-y"))

        with self.assertRaises(ValueError):
            decide_md.new_findings_section(cells_diff(), missing, pair.inputs)


class StandingTests(unittest.TestCase):
    def test_standing_never_mixed(self) -> None:
        pair = _Pair.get()
        d = cells_diff()

        new = table(decide_md.new_findings_section(d, pair.results, pair.inputs))
        standing = table(decide_md.standing_findings_section(d, pair.results, pair.inputs))

        new_keys = {(row[0], row[6]) for row in new}
        standing_keys = {(row[0], row[6]) for row in standing}
        loss = f"{WIRE_LANE} / request / changed / /input"
        self.assertIn((cid("hidden-x"), loss), standing_keys)
        self.assertIn((cid("hidden-y"), loss), new_keys)
        self.assertEqual(new_keys & standing_keys, set())
        self.assertNotIn(cid("hidden-x"), column(new, "Cell"))
        self.assertNotIn(cid("hidden-y"), column(standing, "Cell"))
        self.assertEqual(len(standing), sum(len(k.standing) for k in d.cells))
        self.assertEqual(len(new), sum(len(b.new) + (b.lost_coverage is not None) for b in d.newly_broken))

    def test_no_standing_renders_none(self) -> None:
        pair = _Pair.get()
        alone = compare.compare_cells(pair.current, None, frozenset())

        body = text(decide_md.standing_findings_section(alone, pair.results, pair.inputs)).splitlines()

        self.assertIn(decide_md.NONE_LISTED, body)
        self.assertEqual([line for line in body if line.startswith("| ")], [])


def _hostile_diff(raw: str, result: CellResult) -> CellsDiff:
    spec = result.entry.spec
    finding = FindingRecord(WIRE_LANE, "request", "changed", "/x" + raw, "x" + raw)
    key = FindingKey(cell=spec.id, lane=WIRE_LANE, leg="request", path_class="changed", path="/x" + raw)
    item = Item(key=key, finding=finding, marker=None, source="x" + raw)
    broken = BrokenCell(cell=spec.id, outcome=Outcome.FINDING, reason=None, was=Outcome.PASS, new=(item,),
                        lost_coverage=None, change=Change.REGRESSION)
    return CellsDiff(newly_broken=(broken,), newly_fixed=(), cells_new=(), cells_gone=(), not_run_now=(),
                     failing=(), cells=(CellKeys(cell=spec.id, outcome=Outcome.FINDING, new=(), standing=(item,)),))


class HostileTextTests(unittest.TestCase):
    def assert_inert(self, body: str, raw: str) -> None:
        self.assertTrue(all(0x20 <= ord(c) < 0x7F for c in body.replace("\n", "")))
        self.assertNotIn(raw, body)

    def test_hostile_text_inert(self) -> None:
        pair = _Pair.get()
        result = next(r for r in pair.results if r.entry.spec.id == raw_id(LISTED_MODEL))
        assert result.refused_by is not None
        for name, raw in HOSTILE:
            with self.subTest(name):
                hostile = replace(result, refused_by=replace(result.refused_by, excerpt="x" + raw + "y"))
                d = _hostile_diff(raw, hostile)

                for section, headings in ((decide_md.new_findings_section, decide_md.NEW_FINDING_HEADINGS),
                                          (decide_md.standing_findings_section, decide_md.FINDING_HEADINGS)):
                    lines = section(d, [hostile], pair.inputs)
                    body = text(lines)
                    self.assert_inert(body, raw)
                    rows = table(lines)
                    self.assertEqual(len(rows), 1)
                    self.assertEqual(len(rows[0]), len(headings))

    def test_hostile_excerpt_from_evidence_inert(self) -> None:
        for name, raw in HOSTILE:
            with self.subTest(name):
                with tempfile.TemporaryDirectory() as tmp:
                    row = json.dumps({"excerpt": "x" + raw + "y", "provider_kind": "openai-compat", "status": 403})
                    base, _, _ = _run(tmp, "baseline", [cell(LISTED_MODEL)])
                    now, results, inputs = _run(tmp, "current", [refused(LISTED_MODEL, row)])
                    d = compare.compare_cells(now, base, frozenset())

                    lines = decide_md.new_findings_section(d, results, inputs)

                    error = results[0].refused_by
                    self.assertEqual(None if error is None else error.excerpt, "x" + raw + "y")
                    self.assert_inert(text(lines), raw)
                    self.assertEqual(len(table(lines)), 1)


if __name__ == "__main__":
    unittest.main()
