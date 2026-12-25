"""run.py --plan and --estimate-from: the plan is printed, nothing is created
and no cell starts.

Every run goes through test_run.Rig (a stub run_capture that records each
start, a stub routectl binary and its hash) in a throwaway directory. The
earlier runs an estimate reads are built through the ledger API, or are
the committed schema 1 sample.
"""

import contextlib
import dataclasses
import fnmatch
import io
import os
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from collections import Counter
from dataclasses import dataclass
from fractions import Fraction
from typing import Dict, List, Optional, Set, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
SCHEMA1_SAMPLE = os.path.join(WIRE_WATCH, "testdata", "run-schema1.json")
SCHEMA2_SAMPLE = os.path.join(WIRE_WATCH, "testdata", "run-schema2.json")
sys.path.insert(0, HERE)
sys.path.insert(0, WIRE_WATCH)

import estimate  # noqa: E402
import harness_summary  # noqa: E402
import inputs_fixture  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
import mdtext  # noqa: E402
import report  # noqa: E402
import run  # noqa: E402
import sources_summary  # noqa: E402
from ledger import CellSpec, CellState, ModelTier, RunLedger, Tokens  # noqa: E402
from test_matrix import copy_inputs  # noqa: E402
from test_run import (  # noqa: E402
    BEDROCK_PAIRING, KEYED_PAIRING, OTHER_SEAT_PAIRING, PLANTED_KEY, REPO, RIG_COMMIT, RUN_PY, SEAT_PAIRING, Rig, all_specs,
    ids_matching, sha256_of,
)

SEAT_LANE = "anthropic-api"
OTHER_LANE = "openai-responses"
PAID_LANE = "openai-compat.ollama"
PAID_HEADER = "lane\tadmission\tinput_usd_per_mtok\toutput_usd_per_mtok\tcache_read_usd_per_mtok\tsource\tas_of\n"
PRICES = (Fraction(1), Fraction(2), Fraction(1, 2))
INPUTS = inputs_fixture.run_inputs(cases=("case-00",))
ESTIMATED = ("requests", "input", "output", "reasoning", "cache read")
LANE_LINE = re.compile(r"^lane (\S+)( \(paid\))?: (\d+) cells? planned, (\d+) to launch$")


def tokens(i: int, o: int, r: int, c: int, requests: Optional[int]) -> Tokens:
    return Tokens(input_tokens=i, output_tokens=o, reasoning_tokens=r, cache_read_billed=c, requests=requests)


def source_spec(lane: str, n: int) -> CellSpec:
    return CellSpec(
        id=f"codex.{lane}.base-url.fixture.case-{n:02d}", driver="codex.sh", expected_ingress="openai-responses",
        lane=lane, connection_mode="base-url", providers=("openai",), key_file=None, model="fixture",
        tier=ModelTier.PRIMARY, case=f"case-{n:02d}",
    )


# The earlier run: per lane, its cells as tokens (EXITED with usage), "none"
# (EXITED without usage) or "skip" (NOT_RUN). Its cell counts per lane differ
# from the plan's, so an estimate scaled by the wrong count is caught.
SOURCE: List[Tuple[str, object]] = [
    *[(SEAT_LANE, t) for t in (
        tokens(1, 2, 0, 0, 1), tokens(1, 0, 3, 7, 1), tokens(0, 1, 0, 0, 2),
        tokens(2, 0, 0, 1, 1), tokens(1, 2, 1, 0, 0), tokens(0, 0, 1, 1, 0),
    )],
    (SEAT_LANE, "none"),
    (SEAT_LANE, "skip"),
    (OTHER_LANE, tokens(10, 3, 0, 4, 2)),
    (OTHER_LANE, tokens(11, 4, 1, 0, 3)),
    (PAID_LANE, tokens(1000, 300, 50, 200, 4)),
    (PAID_LANE, tokens(1201, 251, 0, 0, 3)),
    (PAID_LANE, "skip"),
]


def build_source() -> RunLedger:
    specs = [source_spec(lane, n) for n, (lane, _) in enumerate(SOURCE)]
    led = RunLedger.new(INPUTS, specs)
    for cell, (_, what) in zip(specs, SOURCE):
        if what == "skip":
            led = led.transition(cell.id, CellState.NOT_RUN, reason="driver", detail="missing")
            continue
        led = led.transition(cell.id, CellState.RUNNING).transition(cell.id, CellState.EXITED, rc=0)
        if isinstance(what, Tokens):
            led = led.with_tokens(cell.id, what)
    return led


def half_up(value: Fraction) -> int:
    whole, rest = divmod(value, 1)
    return int(whole) + (1 if rest >= Fraction(1, 2) else 0)


def expected_estimate(source: List[Tuple[str, object]], lane: str, planned: int) -> Dict[str, Optional[int]]:
    """By hand from the fixture: sum over cells with usage / their count *
    planned, rounded half up; requests unknown when any is None."""
    used = [t for ln, t in source if ln == lane and isinstance(t, Tokens)]
    sums = {
        "input": sum(t.input_tokens for t in used),
        "output": sum(t.output_tokens for t in used),
        "reasoning": sum(t.reasoning_tokens for t in used),
        "cache read": sum(t.cache_read_billed for t in used),
    }
    requests = None if any(t.requests is None for t in used) else sum(t.requests for t in used)
    out: Dict[str, Optional[int]] = {k: half_up(Fraction(v, len(used)) * planned) for k, v in sums.items()}
    out["requests"] = None if requests is None else half_up(Fraction(requests, len(used)) * planned)
    out["billed"] = out["input"] + out["output"] + out["cache read"]
    return out


def parse_plan(text: str) -> Dict[str, dict]:
    """{lane: {paid, planned, to_launch, lines}} from the plan text."""
    lanes: Dict[str, dict] = {}
    current: Optional[dict] = None
    for line in text.splitlines():
        match = LANE_LINE.match(line)
        if match:
            current = lanes[match.group(1)] = {
                "paid": bool(match.group(2)), "planned": int(match.group(3)), "to_launch": int(match.group(4)),
                "lines": [],
            }
        elif current is not None and line.startswith("  "):
            current["lines"].append(line.strip())
    return lanes


def estimate_of(block: dict) -> Optional[Dict[str, Optional[int]]]:
    found = [line for line in block["lines"] if line.startswith("estimate: ")]
    if not found:
        return None
    out: Dict[str, Optional[int]] = {}
    for part in found[0][len("estimate: "):].split(", "):
        name, _, value = part.rpartition(" ")
        out[name] = None if value == "unknown" else int(value)
    return out


def not_run_lines(block: dict) -> List[str]:
    return [line for line in block["lines"] if line.startswith("not run: ")]


def all_specs_for(pattern: str) -> List[CellSpec]:
    return [s for s in all_specs() if fnmatch.fnmatchcase(s.id, pattern)]


class PlanCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.rig = Rig(self._tmp.name)
        self.rig.key("ollama-api-key", PLANTED_KEY)
        self.source = os.path.join(self.rig.root, "earlier-run.json")
        ledger.write_atomic(self.source, build_source())

    def tearDown(self) -> None:
        self.rig.kill_leftovers()
        self._tmp.cleanup()

    def plan_argv(self, only: List[str], *flags: str, report: Optional[str] = None,
                  sha: Optional[str] = None) -> List[str]:
        argv = [
            sys.executable, RUN_PY, "--plan",
            "--commit", RIG_COMMIT, "--binary-sha256", sha or self.rig.binary_sha256,
            "--key-dir", self.rig.keys, "--run-capture", self.rig.stub,
        ]
        if report is not None:
            argv += ["--report-dir", report]
        for pattern in only:
            argv += ["--only", pattern]
        return argv + list(flags)

    def plan(self, only: List[str], *flags: str, **kwargs) -> "subprocess.CompletedProcess[str]":
        return subprocess.run(
            self.plan_argv(only, *flags, **kwargs), env=self.rig.env(), capture_output=True, text=True, timeout=120,
        )

    def paid_table(self, admission: str = "required") -> str:
        path = os.path.join(self.rig.root, "paid_lanes.tsv")
        prices = "\t".join(str(float(p)) for p in PRICES)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(PAID_HEADER + f"{PAID_LANE}\t{admission}\t{prices}\thttps://example.com/pricing\t2026-12-01\n")
        return path


class NothingCreatedTests(PlanCase):
    def test_a_plan_creates_no_report_dir_starts_no_cell_and_leaves_the_source_as_it_was(self) -> None:
        with open(self.source, "rb") as handle:
            before = handle.read()
        report = os.path.join(self.rig.root, "not-yet")

        done = self.plan([SEAT_PAIRING], "--estimate-from", self.source, report=report)

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn(f"lane {SEAT_LANE}: 9 cells planned", done.stdout)
        self.assertFalse(os.path.lexists(report))
        self.assertEqual(self.rig.records("start"), {})
        with open(self.source, "rb") as handle:
            self.assertEqual(handle.read(), before)

    def test_a_plan_needs_no_report_dir_and_a_run_still_does(self) -> None:
        planned = self.plan([SEAT_PAIRING])
        argv = [a for a in self.plan_argv([SEAT_PAIRING]) if a != "--plan"]
        ran = subprocess.run(argv, env=self.rig.env(), capture_output=True, text=True, timeout=120)

        self.assertEqual(planned.returncode, 0, planned.stderr)
        self.assertEqual(ran.returncode, run.EXIT_USAGE)
        self.assertIn("--report-dir", ran.stderr)
        self.assertEqual(self.rig.records("start"), {})


class CountTests(PlanCase):
    def test_per_lane_counts_follow_only_as_a_run_would(self) -> None:
        # The bedrock cells are NOT_RUN without an AWS profile: planned, not to launch.
        only = [
            SEAT_PAIRING, KEYED_PAIRING, BEDROCK_PAIRING,
            ids_matching(OTHER_SEAT_PAIRING)[0], ids_matching(OTHER_SEAT_PAIRING)[3],
        ]
        selected = [s for s in all_specs() if any(fnmatch.fnmatchcase(s.id, g) for g in only)]
        opts = run.parse_args(self.plan_argv(only)[2:], {})
        built = run.plan(opts)

        done = self.plan(only)

        self.assertEqual(done.returncode, 0, done.stderr)
        lanes = parse_plan(done.stdout)
        self.assertEqual({ln: b["planned"] for ln, b in lanes.items()}, dict(Counter(s.lane for s in selected)))
        pending = Counter(e.spec.lane for e in built.entries if e.state is CellState.PENDING)
        self.assertEqual({ln: b["to_launch"] for ln, b in lanes.items()}, {ln: pending.get(ln, 0) for ln in lanes})
        self.assertEqual(lanes[OTHER_LANE]["planned"], 2)
        self.assertEqual(lanes["bedrock-invoke"]["to_launch"], 0)
        self.assertGreater(lanes["bedrock-invoke"]["planned"], 0)

    def test_a_binary_whose_hash_differs_exits_5_and_prints_no_plan(self) -> None:
        other = os.path.join(self.rig.root, "other-routectl")
        with open(other, "wb") as handle:
            handle.write(b"#!/bin/sh\n# another build\nexit 0\n")

        done = self.plan([SEAT_PAIRING], sha=sha256_of(other))

        self.assertEqual(done.returncode, run.EXIT_BINARY, done.stderr)
        self.assertEqual(done.stdout, "")


class NotRunLineTests(PlanCase):
    def test_a_missing_key_reads_not_run_credential_missing_on_its_lane_only(self) -> None:
        os.remove(os.path.join(self.rig.keys, "ollama-api-key"))

        done = self.plan([SEAT_PAIRING, KEYED_PAIRING])

        self.assertEqual(done.returncode, 0, done.stderr)
        lanes = parse_plan(done.stdout)
        self.assertEqual(not_run_lines(lanes[PAID_LANE]), ["not run: 9 credential (missing)"])
        self.assertEqual(not_run_lines(lanes[SEAT_LANE]), [])

    def test_a_present_key_prints_no_not_run_line(self) -> None:
        done = self.plan([SEAT_PAIRING, KEYED_PAIRING])

        self.assertEqual(done.returncode, 0, done.stderr)
        lanes = parse_plan(done.stdout)
        self.assertEqual(lanes[PAID_LANE]["to_launch"], 9)
        self.assertEqual(not_run_lines(lanes[PAID_LANE]), [])


class EstimateTests(PlanCase):
    def test_a_schema_2_estimate_is_the_rounded_average_times_the_cells_planned(self) -> None:
        seat_cells = ids_matching(SEAT_PAIRING)[:3]
        other_cells = ids_matching(OTHER_SEAT_PAIRING)[:5]

        done = self.plan(seat_cells + other_cells, "--estimate-from", self.source)

        self.assertEqual(done.returncode, 0, done.stderr)
        lanes = parse_plan(done.stdout)
        self.assertEqual(estimate_of(lanes[SEAT_LANE]), expected_estimate(SOURCE, SEAT_LANE, 3))
        self.assertEqual(estimate_of(lanes[OTHER_LANE]), expected_estimate(SOURCE, OTHER_LANE, 5))
        # 6 cells with usage, input 5 over them, times 3 planned: 2.5 rounds up.
        self.assertEqual(estimate_of(lanes[SEAT_LANE])["input"], 3)

    def test_a_schema_1_estimate_has_exact_tokens_and_unknown_requests(self) -> None:
        sample = ledger.load(SCHEMA1_SAMPLE)
        used = [(e.spec.lane, e.tokens) for e in sample.entries if e.tokens is not None]

        done = self.plan([SEAT_PAIRING], "--estimate-from", SCHEMA1_SAMPLE)

        self.assertEqual(done.returncode, 0, done.stderr)
        got = estimate_of(parse_plan(done.stdout)[SEAT_LANE])
        self.assertEqual(got, expected_estimate(used, SEAT_LANE, 9))
        self.assertIsNone(got["requests"])
        self.assertGreater(got["input"], 0)
        self.assertIn("did not record requests", done.stdout)

    def test_an_estimate_from_the_recorded_schema_2_run_knows_its_requests(self) -> None:
        done = self.plan([ids_matching(OTHER_SEAT_PAIRING)[0]], "--estimate-from", SCHEMA2_SAMPLE)

        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(estimate_of(parse_plan(done.stdout)[OTHER_LANE]),
                         {"requests": 2, "input": 17, "output": 5, "reasoning": 2, "cache read": 3, "billed": 25})

    def test_a_lane_the_earlier_run_does_not_have_prints_no_estimate(self) -> None:
        done = self.plan([SEAT_PAIRING, "claude-code-print.anthropic-api.front-proxy.*"], "--estimate-from", self.source)

        self.assertEqual(done.returncode, 0, done.stderr)
        lanes = parse_plan(done.stdout)
        self.assertIsNotNone(estimate_of(lanes[SEAT_LANE]))
        missing = lanes["anthropic-api.front-proxy"]
        self.assertIsNone(estimate_of(missing))
        self.assertTrue(any(line.startswith("no estimate") for line in missing["lines"]), missing)

    def test_an_unreadable_or_refused_source_exits_2_with_no_plan(self) -> None:
        bad_json = os.path.join(self.rig.root, "bad.json")
        with open(bad_json, "w", encoding="utf-8") as handle:
            handle.write("{not json")
        other_schema = os.path.join(self.rig.root, "other-schema.json")
        with open(other_schema, "w", encoding="utf-8") as handle:
            handle.write('{"schema": "routectl-wire-watch-run/9", "cells": []}')
        rows = [
            ("missing", os.path.join(self.rig.root, "absent.json")),
            ("a directory", self.rig.root),
            ("not json", bad_json),
            ("another schema", other_schema),
        ]
        for name, path in rows:
            with self.subTest(name):
                done = self.plan([SEAT_PAIRING], "--estimate-from", path)

                self.assertEqual(done.returncode, run.EXIT_USAGE, done.stderr)
                self.assertEqual(done.stdout, "")
                self.assertIn("--estimate-from", done.stderr)


class PaidLaneTests(PlanCase):
    def paid_block(self, budget: int) -> Tuple[dict, "subprocess.CompletedProcess[str]"]:
        done = self.plan(
            [SEAT_PAIRING, KEYED_PAIRING], "--estimate-from", self.source, "--paid-lanes", self.paid_table(),
            "--token-budget", f"{PAID_LANE}={budget}",
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        return parse_plan(done.stdout), done

    def test_only_the_paid_lane_shows_its_budget_and_estimated_dollars(self) -> None:
        estimated = expected_estimate(SOURCE, PAID_LANE, 9)
        dollars = sum(
            Fraction(estimated[k]) * p / 1_000_000 for k, p in zip(("input", "output", "cache read"), PRICES)
        )

        lanes, _ = self.paid_block(10_000_000)

        paid = lanes[PAID_LANE]
        self.assertTrue(paid["paid"])
        self.assertEqual(estimate_of(paid), estimated)
        self.assertIn(f"paid: admission required, budget 10000000 billed tokens, estimated dollars (USD) {float(dollars):.4f}", paid["lines"])
        free = lanes[SEAT_LANE]
        self.assertFalse(free["paid"])
        self.assertFalse([line for line in free["lines"] if "dollar" in line or "budget" in line], free)

    def test_an_estimate_over_the_budget_warns_and_one_under_it_does_not(self) -> None:
        billed = expected_estimate(SOURCE, PAID_LANE, 9)["billed"]
        for budget, warns in ((billed - 1, True), (billed, False)):
            with self.subTest(budget=budget):
                lanes, _ = self.paid_block(budget)

                warnings = [line for line in lanes[PAID_LANE]["lines"] if line.startswith("WARNING")]
                self.assertEqual(bool(warnings), warns, lanes[PAID_LANE])

    def test_a_planned_required_lane_without_a_budget_is_refused(self) -> None:
        done = self.plan([KEYED_PAIRING], "--paid-lanes", self.paid_table())

        self.assertEqual(done.returncode, run.EXIT_USAGE, done.stderr)
        self.assertEqual(done.stdout, "")
        self.assertIn("is required and planned without a --token-budget", done.stderr)


class CellTimeLimitTests(PlanCase):
    def test_the_plan_prints_the_default_limit_and_an_override(self) -> None:
        rows = [("default", (), f"{run.DEFAULT_CELL_TIMEOUT_S}"), ("--cell-timeout 45", ("--cell-timeout", "45"), "45")]
        self.assertEqual(run.DEFAULT_CELL_TIMEOUT_S, 600)
        for name, flags, shown in rows:
            with self.subTest(name):
                done = self.plan([SEAT_PAIRING], *flags)

                self.assertEqual(done.returncode, 0, done.stderr)
                limits = [line for line in done.stdout.splitlines() if line.startswith("Cell time limit: ")]
                self.assertEqual(limits, [f"Cell time limit: {shown} s"])


# The lanes whose committed model_sources.tsv row is `refreshed`, by hand.
COMMITTED_REFRESHED_LANES = {
    "anthropic-api", "anthropic-api.front-proxy", "openai-responses",
    "openai-compat.ollama", "bedrock-invoke", "bedrock-converse", "bedrock-mantle",
}


class RecordedInputsTests(PlanCase):
    def test_the_plan_prints_the_committed_pins_image_compiled_lines_and_sources_before_the_counts(self) -> None:
        pins = matrix.harness_pins.read(REPO)
        compiled = matrix.compiled_clients.read(REPO)
        lanes = [row.lane for row in matrix.run_inputs(matrix.Paths.from_root(REPO)).model_sources]

        done = self.plan([SEAT_PAIRING], "--image", "routectl-capture:planned")

        self.assertEqual(done.returncode, 0, done.stderr)
        lines = done.stdout.splitlines()
        before = lines[: next(i for i, line in enumerate(lines) if line.startswith("Plan: "))]
        self.assertIn("Image: routectl-capture:planned", before)
        self.assertIn(
            f"Harness pins (as of {pins['as_of']}): claude {pins['claude']}, codex {pins['codex']}, "
            f"pi {pins['pi']}, hermes {pins['hermes']}, hermes commit {pins['hermes_commit']}", before,
        )
        for key, label in (("claude", "Claude Code"), ("codex", "Codex")):
            shown = [line for line in before if line.startswith(f"routectl presents {label} ")]
            self.assertEqual(len(shown), 1, before)
            self.assertTrue(shown[0].startswith(f"routectl presents {label} {compiled[key]} / harness {pins[key]} ("))
        rows = [line for line in before if line.startswith("sources ")]
        self.assertEqual(len(lanes), 14)
        self.assertEqual([row.split(":", 1)[0] for row in rows], [f"sources {lane}" for lane in lanes])
        refreshed = {row.lane for row in matrix.run_inputs(matrix.Paths.from_root(REPO)).model_sources
                     if row.state == "refreshed"}
        self.assertEqual(refreshed, COMMITTED_REFRESHED_LANES)
        for lane, row in zip(lanes, rows):
            marker = ": refreshed; " if lane in COMMITTED_REFRESHED_LANES else f": hand {sources_summary.NOT_REFRESHED}; "
            self.assertIn(marker, row)
        self.assertIn("models refreshed: 7 of 14 lanes", before)


TABLE_ANCHOR = "# A driver selects a candidate"


class WeldRefusalTests(PlanCase):
    """A plan built from a models.tsv or lane config that breaks the lane
    config weld is refused with the weld's reason and prints nothing."""

    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.rig.root, "repo")
        self.paths = copy_inputs(self.repo)

    def print_plan(self) -> Tuple[int, str, str]:
        opts = run.parse_args(self.plan_argv([SEAT_PAIRING])[2:], {})
        out = io.StringIO()
        with mock.patch.object(run, "REPO", self.repo), contextlib.redirect_stdout(out), \
                self.assertLogs(run.LOG, "INFO") as logs:
            run.LOG.info("event=plan-test")
            code = run.refusal_code(lambda: run.print_plan(opts, self.rig.env()))
        return code, out.getvalue(), "\n".join(logs.output)

    def set_tier(self, nickname: str, tier: str) -> None:
        with open(self.paths.models_tsv, encoding="utf-8") as handle:
            lines = handle.read().split("\n")
        hits = [i for i, line in enumerate(lines) if line.split("\t")[1:2] == [nickname]]
        self.assertEqual(len(hits), 1, nickname)
        fields = lines[hits[0]].split("\t")
        fields[3] = tier
        lines[hits[0]] = "\t".join(fields)
        with open(self.paths.models_tsv, "w", encoding="utf-8") as handle:
            handle.write("\n".join(lines))

    def edit_config(self, lane: str, old: str, new: str) -> None:
        path = os.path.join(self.paths.config_dir, lane + ".toml")
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        self.assertEqual(text.count(old), 1, old)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text.replace(old, new))

    def add_table(self, lane: str, nickname: str, upstream: str) -> None:
        block = f'[models.{nickname}]\nprovider = "bedrock"\nupstream = "{upstream}"\n\n'
        self.edit_config(lane, TABLE_ANCHOR, block + TABLE_ANCHOR)

    def assert_refused(self, reason: str) -> None:
        code, out, logged = self.print_plan()

        self.assertEqual(code, run.EXIT_USAGE, logged)
        self.assertEqual(out, "")
        self.assertIn(reason, logged)
        self.assertEqual(self.rig.records("start"), {})

    def test_the_committed_inputs_plan(self) -> None:
        code, out, logged = self.print_plan()

        self.assertEqual(code, run.EXIT_OK, logged)
        self.assertIn(f"lane {SEAT_LANE}: 9 cells planned", out)

    def test_an_upstream_that_differs_from_the_lane_config_is_refused(self) -> None:
        self.edit_config(SEAT_LANE, 'upstream = "claude-opus-5-5"', 'upstream = "claude-planted-9"')

        self.assert_refused("fixture-sonnet upstream 'claude-opus-5-5' != config 'claude-planted-9'")

    def test_a_seventh_extra_on_a_lane_is_refused(self) -> None:
        self.set_tier("invoke-claude-opus-5", "extra")
        self.add_table("bedrock-invoke", "invoke-claude-opus-5", "us.anthropic.claude-opus-5")

        self.assert_refused("lane bedrock-invoke: 7 extras, at most 6")

    def test_a_second_extra_of_a_family_while_another_has_none_is_refused(self) -> None:
        self.set_tier("converse-nova-2-lite", "listed")
        self.edit_config("bedrock-converse", '[models.converse-nova-2-lite]\nprovider = "bedrock"\n'
                         'upstream = "us.amazon.nova-2-lite-v1:0"\n\n', "")
        self.set_tier("converse-claude-opus-5-5", "extra")
        self.add_table("bedrock-converse", "converse-claude-opus-5-5", "us.anthropic.claude-opus-5-5")

        self.assert_refused("lane bedrock-converse: family claude holds 2 extras while")


class InProcessPlanCase(PlanCase):
    """The plan in-process over a copy of the inputs, so a committed hold
    can be planted in held_lanes.tsv and a driver removed."""

    def setUp(self) -> None:
        super().setUp()
        self.repo = os.path.join(self.rig.root, "repo")
        self.paths = copy_inputs(self.repo)

    def commit_hold(self, lane: str, detail: str) -> None:
        with open(self.paths.held_lanes_tsv, "a", encoding="utf-8") as handle:
            handle.write(f"{lane}\t{detail}\tplanted for the test\n")

    def planned(self, only: List[str], *flags: str) -> Tuple[int, Optional[RunLedger], str, str]:
        """(exit code, the plan's ledger or None, printed plan, log) for a
        --plan built from the copy, as print_plan builds it."""
        opts = run.parse_args(self.plan_argv(only, *flags)[2:], {})
        out = io.StringIO()
        built: List[RunLedger] = []
        real_plan = run.plan

        def keep(o: run.Options) -> RunLedger:
            built.append(real_plan(o))
            return built[-1]

        with mock.patch.object(run, "REPO", self.repo), mock.patch.object(run, "plan", keep), \
                contextlib.redirect_stdout(out), self.assertLogs(run.LOG, "INFO") as logs:
            run.LOG.info("event=plan-test")
            code = run.refusal_code(lambda: run.print_plan(opts, self.rig.env()))
        return code, (built[0] if built else None), out.getvalue(), "\n".join(logs.output)


GEMINI_PAIRING = "*.gemini-cloud-code.*"


class OnlyPlanTests(InProcessPlanCase):
    def test_a_full_plan_and_an_only_plan_that_keeps_every_cell_differ_in_only(self) -> None:
        budgets = [f"--token-budget={lane}=1000000" for lane in sorted(run.paid_lanes.lanes_admitted(
            run.paid_lanes.load(os.path.join(os.path.dirname(self.paths.cells_tsv), "paid_lanes.tsv"),
                                self.paths.cells_tsv), run.paid_lanes.REQUIRED))]
        full_code, full, _, log = self.planned([], *budgets)
        only_code, some, _, _ = self.planned(["*"], *budgets)

        self.assertEqual((full_code, only_code), (0, 0), log)
        assert full is not None and some is not None
        self.assertEqual((full.inputs.only, some.inputs.only), ((), ("*",)))
        self.assertEqual(dataclasses.replace(some, inputs=dataclasses.replace(some.inputs, only=())), full)

    def test_a_held_cells_files_are_recorded(self) -> None:
        self.commit_hold(SEAT_LANE, "account-on-hold")

        code, led, _, log = self.planned([SEAT_PAIRING])

        self.assertEqual(code, 0, log)
        assert led is not None
        self.assertEqual({e.state for e in led.entries}, {CellState.NOT_RUN})
        self.assertEqual(set(led.inputs.lane_configs), {SEAT_LANE + ".toml"})
        self.assertEqual(set(led.inputs.case_files), {e.spec.case + ".json" for e in led.entries})


class CommittedHoldPlanTests(PlanCase):
    def test_every_gemini_cell_plans_held_with_no_key_no_aws_args_and_a_flag_hold(self) -> None:
        rows = [("committed row alone", ()), ("with a flag hold", ("--hold", "gemini-cloud-code=smoke-failed"))]
        for name, flags in rows:
            with self.subTest(name):
                done = self.plan([GEMINI_PAIRING], *flags)

                self.assertEqual(done.returncode, 0, done.stderr)
                lane = parse_plan(done.stdout)["gemini-cloud-code"]
                self.assertEqual((lane["planned"], lane["to_launch"]), (81, 0))
                self.assertEqual(not_run_lines(lane), ["not run: 81 held (account-on-hold)"])


class HoldPlanTests(InProcessPlanCase):
    def test_a_committed_hold_marks_the_lane_held_in_the_plan_with_no_key(self) -> None:
        os.remove(os.path.join(self.rig.keys, "ollama-api-key"))
        self.commit_hold(PAID_LANE, "account-on-hold")
        only = [SEAT_PAIRING, KEYED_PAIRING]

        code, led, out, logged = self.planned(only)

        self.assertEqual(code, run.EXIT_OK, logged)
        assert led is not None
        held = {(e.state, e.reason, e.detail) for e in led.entries if e.spec.lane == PAID_LANE}
        self.assertEqual(held, {(CellState.NOT_RUN, "held", "account-on-hold")})
        lanes = parse_plan(out)
        self.assertEqual((lanes[PAID_LANE]["planned"], lanes[PAID_LANE]["to_launch"]), (9, 0))
        self.assertEqual(not_run_lines(lanes[PAID_LANE]), ["not run: 9 held (account-on-hold)"])
        self.assertEqual((lanes[SEAT_LANE]["planned"], lanes[SEAT_LANE]["to_launch"]), (9, 9))
        self.assertEqual(not_run_lines(lanes[SEAT_LANE]), [])

    def test_a_lane_held_by_flag_reads_its_detail_token(self) -> None:
        code, _, out, logged = self.planned([KEYED_PAIRING], "--hold", f"{PAID_LANE}=smoke-failed")

        self.assertEqual(code, run.EXIT_OK, logged)
        self.assertEqual(not_run_lines(parse_plan(out)[PAID_LANE]), ["not run: 9 held (smoke-failed)"])

    def test_a_lane_with_two_reasons_prints_one_line_each_in_reason_order(self) -> None:
        # codex cells lose their driver; the other two drivers' cells reach the missing key.
        os.remove(os.path.join(self.rig.keys, "ollama-api-key"))
        os.remove(os.path.join(self.paths.drivers_dir, "codex.sh"))

        code, _, out, logged = self.planned([f"*.{PAID_LANE}.*"])

        self.assertEqual(code, run.EXIT_OK, logged)
        lane = parse_plan(out)[PAID_LANE]
        self.assertEqual((lane["planned"], lane["to_launch"]), (27, 0))
        self.assertEqual(not_run_lines(lane), ["not run: 9 driver (missing)", "not run: 18 credential (missing)"])

    def test_a_flag_cannot_change_or_lift_a_committed_hold(self) -> None:
        self.commit_hold(PAID_LANE, "account-on-hold")

        code, led, _, logged = self.planned([KEYED_PAIRING], "--hold", f"{PAID_LANE}=smoke-failed")

        self.assertEqual(code, run.EXIT_OK, logged)
        assert led is not None
        self.assertEqual({(e.reason, e.detail) for e in led.entries}, {("held", "account-on-hold")})

    def test_a_held_paid_lane_needs_no_budget_and_an_unheld_one_still_does(self) -> None:
        paid = self.paid_table()
        rows = [
            ("held by flag", ["--hold", f"{PAID_LANE}=smoke-failed"], run.EXIT_OK),
            ("unheld", [], run.EXIT_USAGE),
        ]
        for name, flags, want in rows:
            with self.subTest(name):
                code, _, out, logged = self.planned([SEAT_PAIRING, KEYED_PAIRING], "--paid-lanes", paid, *flags)

                self.assertEqual(code, want, logged)
                if want == run.EXIT_USAGE:
                    self.assertIn("without a --token-budget", logged)
                    self.assertEqual(out, "")
                else:
                    self.assertEqual(parse_plan(out)[PAID_LANE]["to_launch"], 0)

    def test_a_budget_for_a_held_paid_lane_is_still_accepted(self) -> None:
        code, _, _, logged = self.planned(
            [KEYED_PAIRING], "--paid-lanes", self.paid_table(), "--hold", f"{PAID_LANE}=smoke-failed",
            "--token-budget", f"{PAID_LANE}=1000",
        )

        self.assertEqual(code, run.EXIT_OK, logged)

    def test_a_hold_on_a_lane_cells_tsv_does_not_name_is_refused(self) -> None:
        code, _, out, logged = self.planned([SEAT_PAIRING], "--hold", "no-such-lane=smoke-failed")

        self.assertEqual(code, run.EXIT_USAGE, logged)
        self.assertEqual(out, "")
        self.assertIn("no-such-lane", logged)

    def test_a_refused_committed_row_refuses_the_plan_naming_its_line(self) -> None:
        self.commit_hold(PAID_LANE, "Not_A_Token")

        code, _, out, logged = self.planned([SEAT_PAIRING])

        self.assertEqual(code, run.EXIT_USAGE, logged)
        self.assertEqual(out, "")
        self.assertIn(f"{self.paths.held_lanes_tsv}:", logged)


class AdmissionPlanTests(InProcessPlanCase):
    def paid_states(self, led: Optional[RunLedger]) -> Set[Tuple[CellState, Optional[str], Optional[str]]]:
        assert led is not None
        return {(e.state, e.reason, e.detail) for e in led.entries if e.spec.lane == PAID_LANE}

    def test_an_opt_in_lane_without_a_budget_is_planned_not_opted_in_and_shows_its_admission(self) -> None:
        code, led, out, logged = self.planned(
            [SEAT_PAIRING, KEYED_PAIRING], "--paid-lanes", self.paid_table("opt-in"),
        )

        self.assertEqual(code, run.EXIT_OK, logged)
        self.assertEqual(self.paid_states(led), {(CellState.NOT_RUN, "token-budget", "not-opted-in")})
        lanes = parse_plan(out)
        self.assertEqual((lanes[PAID_LANE]["planned"], lanes[PAID_LANE]["to_launch"]), (9, 0))
        self.assertIn("paid: admission opt-in, budget none", lanes[PAID_LANE]["lines"])
        self.assertEqual(not_run_lines(lanes[PAID_LANE]), ["not run: 9 token-budget (not-opted-in)"])
        self.assertEqual((lanes[SEAT_LANE]["planned"], lanes[SEAT_LANE]["to_launch"]), (9, 9))
        self.assertEqual(not_run_lines(lanes[SEAT_LANE]), [])

    def test_an_opt_in_lane_with_a_budget_is_planned_to_launch(self) -> None:
        code, led, out, logged = self.planned(
            [KEYED_PAIRING], "--paid-lanes", self.paid_table("opt-in"), "--token-budget", f"{PAID_LANE}=1000",
        )

        self.assertEqual(code, run.EXIT_OK, logged)
        self.assertEqual(self.paid_states(led), {(CellState.PENDING, None, None)})
        lanes = parse_plan(out)
        self.assertEqual(lanes[PAID_LANE]["to_launch"], 9)
        self.assertIn("paid: admission opt-in, budget 1000 billed tokens", lanes[PAID_LANE]["lines"])

    def test_the_committed_opencode_lane_is_not_opted_in_by_default(self) -> None:
        lane = "openai-compat.opencode"
        self.rig.key("opencode-api-key", PLANTED_KEY)

        code, led, out, logged = self.planned([f"*.{lane}.*"])

        self.assertEqual(code, run.EXIT_OK, logged)
        assert led is not None
        states = [(e.state, e.reason, e.detail) for e in led.entries]
        self.assertEqual(set(states), {(CellState.NOT_RUN, "token-budget", "not-opted-in")})
        block = parse_plan(out)[lane]
        self.assertEqual((block["planned"], block["to_launch"]), (len(states), 0))
        self.assertIn("paid: admission opt-in, budget none", block["lines"])

    def test_the_committed_openrouter_lanes_without_their_key_or_budget_launch_nothing(self) -> None:
        rows = [
            ("openai-compat.openrouter", ("credential", "missing"), []),
            ("openai-compat.openrouter-paid", ("token-budget", "not-opted-in"), ["paid: admission opt-in, budget none"]),
        ]
        for lane, (reason, detail), shown in rows:
            with self.subTest(lane):
                code, led, out, logged = self.planned([f"*.{lane}.*"])

                self.assertEqual(code, run.EXIT_OK, logged)
                assert led is not None
                states = [(e.state, e.reason, e.detail) for e in led.entries]
                self.assertEqual(set(states), {(CellState.NOT_RUN, reason, detail)})
                block = parse_plan(out)[lane]
                self.assertEqual((block["planned"], block["to_launch"]), (len(states), 0))
                self.assertEqual(not_run_lines(block), [f"not run: {len(states)} {reason} ({detail})"])
                for line in shown:
                    self.assertIn(line, block["lines"])

    def test_the_committed_openrouter_lanes_launch_with_their_key_and_a_paid_budget(self) -> None:
        self.rig.key("openrouter-api-key", PLANTED_KEY)
        lanes = ("openai-compat.openrouter", "openai-compat.openrouter-paid")

        code, _, out, logged = self.planned(
            [f"*.{lane}.*" for lane in lanes], "--token-budget", "openai-compat.openrouter-paid=1000",
        )

        self.assertEqual(code, run.EXIT_OK, logged)
        blocks = parse_plan(out)
        for lane in lanes:
            with self.subTest(lane):
                self.assertGreater(blocks[lane]["planned"], 0)
                self.assertEqual(blocks[lane]["to_launch"], blocks[lane]["planned"])

    def test_a_required_lane_shows_its_admission(self) -> None:
        code, _, out, logged = self.planned(
            [KEYED_PAIRING], "--paid-lanes", self.paid_table(), "--token-budget", f"{PAID_LANE}=1000",
        )

        self.assertEqual(code, run.EXIT_OK, logged)
        self.assertIn("paid: admission required, budget 1000 billed tokens", parse_plan(out)[PAID_LANE]["lines"])

    def test_held_beats_not_opted_in_beats_driver_beats_credential(self) -> None:
        # One lane carries every condition; each row lifts the one above it.
        os.remove(os.path.join(self.rig.keys, "ollama-api-key"))
        driver = os.path.join(self.paths.drivers_dir, all_specs_for(KEYED_PAIRING)[0].driver)
        aside = driver + ".aside"
        os.rename(driver, aside)
        table = self.paid_table("opt-in")
        budget_flag = ("--token-budget", f"{PAID_LANE}=1000")
        rows = [
            ("held", ("--hold", f"{PAID_LANE}=smoke-failed"), False, ("held", "smoke-failed")),
            ("not opted in", (), False, ("token-budget", "not-opted-in")),
            ("driver missing", budget_flag, False, ("driver", "missing")),
            ("key missing", budget_flag, True, ("credential", "missing")),
        ]
        for name, flags, driver_back, (reason, detail) in rows:
            with self.subTest(name):
                if driver_back:
                    os.rename(aside, driver)

                code, led, _, logged = self.planned([KEYED_PAIRING], "--paid-lanes", table, *flags)

                self.assertEqual(code, run.EXIT_OK, logged)
                self.assertEqual(self.paid_states(led), {(CellState.NOT_RUN, reason, detail)})


@dataclass(frozen=True)
class FlaggedLane(sources_summary.LaneSources):
    """A lane whose refreshed flag is set apart from its state string, so a
    renderer that re-derives the flag from the state shows a different
    count and different markers than one that reads the flag."""

    flag: bool = False

    @property
    def refreshed(self) -> bool:
        return self.flag


FAKE_SOURCES = sources_summary.SourcesSummary((
    FlaggedLane("lane-a", "refreshed", "2026-12-02", "vendor list", "w1", ("p1",), ("x1", "x2"), 3, flag=False),
    FlaggedLane("lane-b", "hand", "2026-10-01", "by hand", "w2", ("p2",), (), 0, flag=True),
    FlaggedLane("lane-c", "hand", "2026-12-03", "by hand", "w3", ("p3",), (), 1, flag=True),
))
FAKE_PRESENTED = (
    harness_summary.Presented("Claude Code", "9.9.9", "1.1.1", "gapword-a"),
    harness_summary.Presented("Codex", "8.8.8", "2.2.2", "gapword-b"),
)


class SharedDefinitionTests(unittest.TestCase):
    """The plan and the report show the count, the per-lane state and the
    compiled-vs-harness gap that sources_summary and harness_summary return,
    so a value those functions never produce shows in both or in neither."""

    def setUp(self) -> None:
        self.inputs = inputs_fixture.run_inputs(image="routectl-capture:shared")

    def plan_text(self) -> str:
        return estimate.render(RunLedger.new(self.inputs, ()), None, {}, {})

    def report_text(self) -> str:
        return mdtext.lines_text(report._recorded_inputs(self.inputs) + report.sources_table(self.inputs))

    def test_both_render_the_refreshed_count_and_lane_states_summarize_returns(self) -> None:
        with mock.patch.object(sources_summary, "summarize", return_value=FAKE_SOURCES) as summarize:
            plan, rendered = self.plan_text(), self.report_text()

        self.assertEqual(summarize.call_count, 2)
        for text in (plan, rendered):
            self.assertIn("models refreshed: 2 of 3 lanes", text)
            self.assertEqual(text.count(sources_summary.NOT_REFRESHED), 1)
        self.assertIn(f"sources lane-a: refreshed {sources_summary.NOT_REFRESHED}; as of 2026-12-02; vendor list; "
                      "window w1; primary p1; extras x1, x2; listed 3", plan)
        self.assertIn("sources lane-b: hand; ", plan)

    def test_both_render_the_gap_presents_returns(self) -> None:
        with mock.patch.object(harness_summary, "presents", return_value=FAKE_PRESENTED) as presents:
            plan, rendered = self.plan_text(), self.report_text()

        self.assertEqual(presents.call_count, 2)
        self.assertIn("routectl presents Claude Code 9.9.9 / harness 1.1.1 (gapword-a)", plan)
        self.assertIn("routectl presents Codex 8.8.8 / harness 2.2.2 (gapword-b)", plan)
        for word in ("(gapword-a)", "(gapword-b)"):
            self.assertIn(word, rendered)


if __name__ == "__main__":
    unittest.main()
