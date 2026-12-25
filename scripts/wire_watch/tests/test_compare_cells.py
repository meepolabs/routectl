"""compare.py: the cells half (finding keys and per-cell changes).

One baseline run and one current run, each built once through
report_cells.build_run (ledger.RunLedger and the real cell_evidence.py
writer), classified by report.build, written by cells_record.text and read
back by cells_record.load. Every cell sits on the same driver and lane, so
two cells with the same finding differ only by cell id. Health snapshots
are the recorded ones with rows edited; none is hand-typed.
"""

from __future__ import annotations

import hashlib
import os
import sys
import tempfile
import unittest
from typing import Dict, FrozenSet, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import report_cells as rc  # noqa: E402
from report_cells import CellPlan  # noqa: E402
from test_classify_facts import refusal_row, refusals, rejection_row  # noqa: E402
from test_report import LEARNED_ROW, PERMISSION_403  # noqa: E402

import cells_record  # noqa: E402
import compare  # noqa: E402
import report  # noqa: E402
from cells_record import Record  # noqa: E402
from compare import CellsDiff, FindingKey  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402

GENERATED = "2026-10-12T18:00:00Z"
DRIVER, INGRESS, LANE = "codex.sh", "openai-responses", "openai-responses"
WIRE_LANE = "responses->openai-responses"
LOSS_PATH = "/input"


def _loss_health(path: str = LOSS_PATH, rejected: bool = False) -> str:
    """request-leg-plant (one `changed` request loss and a loss check) with
    the loss at `path`, plus an unrepaired rejection when asked."""
    def edit(data: dict) -> None:
        wc = data["wire_check"]
        wc["loss_findings"] = [dict(wc["loss_findings"][0], path=path)]
        if rejected:
            wc["unrepaired_rejections"] = [rejection_row("client_unchanged")]

    return rc.edited_health("request-leg-plant", edit)


def _learned_health() -> str:
    def edit(data: dict) -> None:
        data["learned_negatives"] = [dict(LEARNED_ROW)]

    return rc.edited_health("clean-control", edit)


def cell(model: str, health: Optional[str] = None, **kw: object) -> CellPlan:
    """A cell on the one driver and lane; health None = the clean control."""
    return CellPlan(driver=DRIVER, ingress=INGRESS, lane=LANE, model=model,
                    health=health if health is not None else rc.recorded("clean-control"), **kw)  # type: ignore[arg-type]


def not_run(model: str) -> CellPlan:
    return cell(model, state=CellState.NOT_RUN, reason="credential", detail="missing")


LOSS = _loss_health()
REFUSAL = refusals(refusal_row("tool-pairing"))

# (model, baseline plan or None, current plan or None)
PAIRS: Tuple[Tuple[str, Optional[CellPlan], Optional[CellPlan]], ...] = (
    ("hidden-x", cell("hidden-x", LOSS), cell("hidden-x", LOSS)),
    ("hidden-y", cell("hidden-y"), cell("hidden-y", LOSS)),
    ("pass-to-finding", cell("pass-to-finding"), cell("pass-to-finding", LOSS)),
    ("finding-to-pass", cell("finding-to-pass", LOSS), cell("finding-to-pass")),
    ("standing", cell("standing", LOSS), cell("standing", LOSS)),
    ("covered-to-failed", cell("covered-to-failed"), cell("covered-to-failed", driver_rc=1)),
    ("covered-to-not-run", cell("covered-to-not-run"), not_run("covered-to-not-run")),
    ("unrun-to-failed", not_run("unrun-to-failed"), cell("unrun-to-failed", driver_rc=1)),
    ("unrun-to-timeout", not_run("unrun-to-timeout"), cell("unrun-to-timeout", state=CellState.TIMEOUT)),
    ("unrun-to-pass", not_run("unrun-to-pass"), cell("unrun-to-pass")),
    ("unrun-twice", not_run("unrun-twice"), not_run("unrun-twice")),
    ("unrun-to-finding", not_run("unrun-to-finding"), cell("unrun-to-finding", LOSS, driver_rc=1)),
    ("failed-twice", cell("failed-twice", driver_rc=1), cell("failed-twice", driver_rc=1)),
    ("failed-to-unrun", cell("failed-to-unrun", driver_rc=1), not_run("failed-to-unrun")),
    ("new-failed", None, cell("new-failed", driver_rc=1)),
    ("cell-new", None, cell("cell-new")),
    ("cell-gone", cell("cell-gone"), None),
    ("index-other", cell("index-other", _loss_health("/tools/17/x")), cell("index-other", _loss_health("/tools/18/x"))),
    ("index-field", cell("index-field", _loss_health("/tools/17/x")), cell("index-field", _loss_health("/tools/17/y"))),
    ("src-loss", cell("src-loss"), cell("src-loss", _loss_health(rejected=True))),
    ("src-refusal", None, cell("src-refusal", REFUSAL)),
    ("src-learned", cell("src-learned"), cell("src-learned", _learned_health())),
    ("src-driver", cell("src-driver"), cell("src-driver", driver_rc=1)),
    ("src-ingress", cell("src-ingress"), cell("src-ingress", trace_ingress="anthropic")),
    ("src-permission", cell("src-permission"),
     cell("src-permission", errors=(rc.error_line("openai-compat", 403, PERMISSION_403),))),
    ("src-timeout", cell("src-timeout"), cell("src-timeout", state=CellState.TIMEOUT, health=None)),
    ("src-cap", cell("src-cap"), cell("src-cap", state=CellState.CAP_REACHED, reason="deadline")),
    ("src-interrupted", cell("src-interrupted"), cell("src-interrupted", state=CellState.INTERRUPTED)),
    ("src-incomplete", cell("src-incomplete"), cell("src-incomplete", health_status="http 500")),
)


def cell_id(model: str) -> str:
    return next(p.cell_id for _, b, c in PAIRS for p in (b, c) if p is not None and p.model == model)


def _records(tmp: str, name: str, plans: Sequence[CellPlan]) -> Tuple[Record, ...]:
    run_dir = os.path.join(tmp, name)
    rc.build_run(run_dir, plans)
    built = report.build(run_dir, rc.PATHS, report.context(rc.PATHS, None), GENERATED)
    with open(os.path.join(run_dir, report.RUN_JSON), "rb") as handle:
        digest = hashlib.sha256(handle.read()).hexdigest()
    header = cells_record.Header(complete=built.complete, partial=True, run_json_sha256=digest)
    text = cells_record.text(header, cells_record.records(built.results))
    return cells_record.load(text).records


class _Pair:
    """The run pair shared by every test here: build_run spawns the
    evidence writer per cell, so each run is built once."""

    _tmp: "tempfile.TemporaryDirectory[str]"
    baseline: Tuple[Record, ...]
    current: Tuple[Record, ...]

    @classmethod
    def get(cls) -> "type[_Pair]":
        if not hasattr(cls, "current"):
            cls._tmp = tempfile.TemporaryDirectory()
            cls.baseline = _records(cls._tmp.name, "baseline", [b for _, b, _ in PAIRS if b is not None])
            cls.current = _records(cls._tmp.name, "current", [c for _, _, c in PAIRS if c is not None])
        return cls


def tearDownModule() -> None:
    if hasattr(_Pair, "_tmp"):
        _Pair._tmp.cleanup()


def diff(baseline_less: FrozenSet[Tuple[str, str]] = frozenset(), with_baseline: bool = True) -> CellsDiff:
    pair = _Pair.get()
    return compare.compare_cells(pair.current, pair.baseline if with_baseline else None, baseline_less)


def record(model: str, side: str = "current") -> Record:
    records = _Pair.get().current if side == "current" else _Pair.get().baseline
    return next(r for r in records if r.id == cell_id(model))


def loss_key(model: str, path: str = LOSS_PATH) -> FindingKey:
    return FindingKey(cell=cell_id(model), lane=WIRE_LANE, leg="request", path_class="changed", path=path)


def keys_of(d: CellsDiff, model: str) -> compare.CellKeys:
    return next(k for k in d.cells if k.cell == cell_id(model))


def lists_holding(d: CellsDiff, model: str) -> FrozenSet[str]:
    cid = cell_id(model)
    lists = {
        "newly_broken": [b.cell for b in d.newly_broken],
        "newly_fixed": [f.cell for f in d.newly_fixed],
        "cells_new": list(d.cells_new),
        "cells_gone": list(d.cells_gone),
    }
    return frozenset(name for name, ids in lists.items() if cid in ids)


class PerCellKeyTests(unittest.TestCase):
    def test_per_cell_key_catches_hidden_cell(self) -> None:
        x, y = record("hidden-x"), record("hidden-y")
        self.assertNotEqual(x.id, y.id)
        self.assertEqual({(k.lane, k.leg, k.path_class, k.path, k.marker) for k in compare.finding_keys(x)},
                         {(k.lane, k.leg, k.path_class, k.path, k.marker) for k in compare.finding_keys(y)})

        d = diff()

        broken = [b for b in d.newly_broken if b.cell == y.id]
        self.assertEqual(len(broken), 1)
        self.assertEqual(broken[0].was, Outcome.PASS)
        self.assertEqual(keys_of(d, "hidden-y").new_keys, compare.finding_keys(y))
        self.assertEqual(keys_of(d, "hidden-y").standing, ())
        self.assertIn(loss_key("hidden-y"), keys_of(d, "hidden-y").new_keys)
        self.assertNotIn(x.id, [b.cell for b in d.newly_broken])
        self.assertEqual(keys_of(d, "hidden-x").standing_keys, compare.finding_keys(x))
        self.assertEqual(keys_of(d, "hidden-x").new, ())


class TransitionTests(unittest.TestCase):
    def test_transition_lists(self) -> None:
        d = diff()
        rows: List[Tuple[str, FrozenSet[str]]] = [
            ("pass-to-finding", frozenset({"newly_broken"})),
            ("finding-to-pass", frozenset({"newly_fixed"})),
            ("standing", frozenset()),
            ("covered-to-failed", frozenset({"newly_broken"})),
            ("covered-to-not-run", frozenset()),
            ("cell-new", frozenset({"cells_new"})),
            ("cell-gone", frozenset({"cells_gone"})),
        ]
        for model, lists in rows:
            with self.subTest(model):
                self.assertEqual(lists_holding(d, model), lists)

        self.assertEqual(d.not_run_now, (
            compare.NotRunCell(cell_id("covered-to-not-run"), Outcome.PASS, "credential"),))
        self.assertEqual(record("covered-to-not-run").outcome, Outcome.NOT_RUN)
        failed = next(b for b in d.newly_broken if b.cell == cell_id("covered-to-failed"))
        self.assertEqual((failed.outcome, failed.reason, failed.was, failed.new), (Outcome.FAILED, "driver",
                                                                                     Outcome.PASS, ()))
        self.assertEqual(keys_of(d, "standing").new, ())
        self.assertEqual(keys_of(d, "standing").standing_keys, compare.finding_keys(record("standing")))
        fixed = next(f for f in d.newly_fixed if f.cell == cell_id("finding-to-pass"))
        self.assertEqual(fixed.was, Outcome.FINDING)


class FailingTests(unittest.TestCase):
    def failing(self, d: CellsDiff) -> Dict[str, compare.FailingCell]:
        return {f.cell: f for f in d.failing}

    def test_a_cell_the_baseline_did_not_cover_that_fails_now_is_listed(self) -> None:
        got = self.failing(diff())

        not_run_then = dict(was=Outcome.NOT_RUN, was_reason="credential")
        self.assertEqual(got, {f.cell: f for f in (
            compare.FailingCell(cell_id("unrun-to-failed"), outcome=Outcome.FAILED, reason="driver",
                                source=compare.SOURCE_HARNESS, **not_run_then),
            compare.FailingCell(cell_id("unrun-to-timeout"), outcome=Outcome.TIMEOUT, reason=None,
                                source=compare.SOURCE_RIG, **not_run_then),
            compare.FailingCell(cell_id("failed-twice"), Outcome.FAILED, "driver", Outcome.FAILED, "driver",
                                compare.SOURCE_HARNESS),
            compare.FailingCell(cell_id("new-failed"), None, None, Outcome.FAILED, "driver", compare.SOURCE_HARNESS),
        )})

    def test_a_failing_cell_is_listed_once(self) -> None:
        d = diff()

        broken = {b.cell for b in d.newly_broken}
        self.assertLessEqual({cell_id("covered-to-failed"), cell_id("unrun-to-finding")}, broken)
        self.assertEqual(broken & set(self.failing(d)), set())

    def test_an_uncovered_finding_with_no_new_key_is_listed(self) -> None:
        pair = _Pair.get()

        d = compare.compare_cells(pair.current, pair.baseline, frozenset(), lambda record, finding: "apart")

        self.assertNotIn(cell_id("unrun-to-finding"), [b.cell for b in d.newly_broken])
        found = self.failing(d)[cell_id("unrun-to-finding")]
        self.assertEqual((found.outcome, found.source), (Outcome.FINDING, compare.SOURCE_SESSION))

    def test_a_failing_cell_whose_model_changed_has_no_baseline(self) -> None:
        d = diff(frozenset({(LANE, "covered-to-failed"), (LANE, "covered-to-not-run")}))

        found = self.failing(d)[cell_id("covered-to-failed")]
        self.assertEqual((found.was, found.no_baseline), (None, True))
        self.assertFalse(self.failing(d)[cell_id("new-failed")].no_baseline)
        self.assertEqual(d.not_run_now, ())


class IndexNormalizationTests(unittest.TestCase):
    def test_index_normalization(self) -> None:
        d = diff()

        other = keys_of(d, "index-other")
        field = keys_of(d, "index-field")

        self.assertEqual(other.new_keys, frozenset())
        self.assertIn(loss_key("index-other", "/tools/N/x"), other.standing_keys)
        self.assertEqual([i.finding.path for i in other.standing if i.finding is not None], ["/tools/18/x"])
        self.assertNotIn(cell_id("index-other"), [b.cell for b in d.newly_broken])
        self.assertEqual(field.new_keys, frozenset({loss_key("index-field", "/tools/N/y")}))
        self.assertIn(cell_id("index-field"), [b.cell for b in d.newly_broken])


class MarkerKeyTests(unittest.TestCase):
    def test_marker_key(self) -> None:
        refused = record("src-refusal")
        self.assertEqual((refused.outcome, refused.findings), (Outcome.FINDING, ()))

        d = diff(with_baseline=False)

        marker = FindingKey(cell=refused.id, marker="local-refusal:tool-pairing")
        self.assertEqual(compare.finding_keys(refused), frozenset({marker}))
        broken = next(b for b in d.newly_broken if b.cell == refused.id)
        self.assertEqual([(i.key, i.source) for i in broken.new],
                         [(marker, "routectl refused locally (tool-pairing)")])

    def test_no_baseline_all_new(self) -> None:
        current = _Pair.get().current
        every = frozenset(k for r in current for k in compare.finding_keys(r))
        self.assertGreater(len(every), 8)

        d = diff(with_baseline=False)

        self.assertEqual(frozenset(k for c in d.cells for k in c.new_keys), every)
        self.assertEqual([c.standing for c in d.cells], [()] * len(d.cells))
        self.assertEqual({b.cell for b in d.newly_broken},
                         {r.id for r in current if compare.finding_keys(r)})
        self.assertEqual((d.newly_fixed, d.cells_new, d.cells_gone, d.not_run_now, d.failing),
                         ((), (), (), (), ()))


class BaselineLessTests(unittest.TestCase):
    def test_model_changed_cells_baseline_less(self) -> None:
        changed = frozenset({(LANE, "standing"), (LANE, "finding-to-pass")})

        d = diff(changed)

        standing = keys_of(d, "standing")
        self.assertEqual((standing.new_keys, standing.standing), (compare.finding_keys(record("standing")), ()))
        self.assertIn(cell_id("standing"), [b.cell for b in d.newly_broken])
        self.assertNotIn(cell_id("finding-to-pass"), [f.cell for f in d.newly_fixed])
        self.assertEqual(keys_of(d, "hidden-x").new, ())
        self.assertEqual(lists_holding(diff(), "standing"), frozenset())

    def test_cell_model_reads_lane_and_nickname(self) -> None:
        rows = [
            ("dotted-lane", "hermes-chat.openai-compat.ollama.base-url.qwen-3.plain-turn-01",
             ("openai-compat.ollama", "qwen-3")),
            ("plain-lane", cell_id("standing"), (LANE, "standing")),
        ]
        for name, cid, expected in rows:
            with self.subTest(name):
                self.assertEqual(compare.cell_model(cid), expected)
        with self.assertRaises(compare.CompareError):
            compare.cell_model("codex.openai-responses.nomode.m.plain-turn-01")


class SourceTests(unittest.TestCase):
    def test_new_item_sources(self) -> None:
        d = diff()
        broken = {b.cell: b for b in d.newly_broken}

        def item_source(model: str, pick: "callable") -> List[str]:  # type: ignore[valid-type]
            return [i.source for i in broken[cell_id(model)].new if pick(i)]

        rows: List[Tuple[str, List[str], List[str]]] = [
            ("finding-loss", item_source("src-loss", lambda i: i.key.path_class == "changed"),
             ["routectl: undeclared change"]),
            ("finding-rejected", item_source("src-loss", lambda i: i.key.path_class == "unrepaired"),
             ["upstream rejected (client_unchanged)"]),
            ("local-refusal", item_source("src-refusal", lambda i: True),
             ["routectl refused locally (tool-pairing)"]),
            ("learned-verdict", item_source("src-learned", lambda i: i.key.learned is not None), ["unknown"]),
        ]
        rows += [
            (model, [broken[cell_id(model)].lost_coverage or "none"], [source])
            for model, source in (
                ("src-driver", "harness failed"), ("src-ingress", "harness failed"), ("src-permission", "unknown"),
                ("src-timeout", "rig"), ("src-cap", "rig"), ("src-interrupted", "rig"), ("src-incomplete", "rig"),
            )
        ]
        for name, got, expected in rows:
            with self.subTest(name):
                self.assertEqual(got, expected)

    def test_outcomes_behind_the_source_rows(self) -> None:
        rows: Dict[str, Tuple[Outcome, Optional[str]]] = {
            "src-driver": (Outcome.FAILED, "driver"), "src-ingress": (Outcome.FAILED, "ingress"),
            "src-permission": (Outcome.FAILED, "permission"), "src-timeout": (Outcome.TIMEOUT, None),
            "src-cap": (Outcome.CAP_REACHED, "deadline"), "src-interrupted": (Outcome.INTERRUPTED, None),
        }
        for model, expected in rows.items():
            with self.subTest(model):
                self.assertEqual((record(model).outcome, record(model).reason), expected)
        self.assertEqual(record("src-incomplete").outcome, Outcome.INCOMPLETE)


class StrictInputTests(unittest.TestCase):
    def test_a_repeated_cell_id_is_refused(self) -> None:
        current = _Pair.get().current

        with self.assertRaisesRegex(compare.CompareError, "twice"):
            compare.compare_cells(current + current[:1], None, frozenset())


if __name__ == "__main__":
    unittest.main()
