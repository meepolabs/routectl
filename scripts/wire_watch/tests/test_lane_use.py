"""lane_use.py: the per-lane cell counts and request and token sums."""

import os
import sys
import unittest
from fractions import Fraction
from typing import List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
SCHEMA1_SAMPLE = os.path.join(WIRE_WATCH, "testdata", "run-schema1.json")
sys.path.insert(0, WIRE_WATCH)

import ledger  # noqa: E402
import lane_use  # noqa: E402
from ledger import CellSpec, CellState, ModelTier, RunInputs, RunLedger, Tokens  # noqa: E402

INPUTS = RunInputs(cells_sha256="a" * 64, models_sha256="b" * 64, cases=("plain-turn-01",))


def tokens(input_tokens: int, output_tokens: int, reasoning: int, cache_read: int, requests: int) -> Tokens:
    return Tokens(
        input_tokens=input_tokens,
        output_tokens=output_tokens,
        reasoning_tokens=reasoning,
        cache_read_billed=cache_read,
        requests=requests,
    )


def spec(lane: str, n: int) -> CellSpec:
    return CellSpec(
        id=f"codex.{lane}.base-url.fixture.case-{n:02d}",
        driver="codex.sh",
        expected_ingress="openai-responses",
        lane=lane,
        connection_mode="base-url",
        providers=("openai",),
        key_file=None,
        model="fixture",
        tier=ModelTier.LANE_DEFAULT,
        case=f"case-{n:02d}",
    )


# (lane, final state, tokens) per cell; tokens only on an EXITED cell. A
# state with a suffix names how the cell got there (see _PATHS).
Cell = Tuple[str, str, Optional[Tokens]]
EXITED = CellState.EXITED.value
TIMEOUT = CellState.TIMEOUT.value
NOT_RUN = CellState.NOT_RUN.value
CAP_SIZE = "CAP_REACHED(size)"
CAP_DEADLINE = "CAP_REACHED(deadline)"
INTERRUPTED_RUNNING = "INTERRUPTED(running)"
INTERRUPTED_UNSTARTED = "INTERRUPTED(unstarted)"
DENSE: List[Cell] = [
    ("anthropic-api", EXITED, tokens(100, 20, 7, 300, 2)),
    ("anthropic-api", EXITED, None),
    ("anthropic-api", NOT_RUN, None),
    ("anthropic-api", EXITED, tokens(40, 9, 0, 0, 1)),
    ("anthropic-api", TIMEOUT, None),
    ("openai-compat.ollama", CAP_DEADLINE, None),
    ("openai-compat.ollama", EXITED, tokens(5, 3, 2, 1, 4)),
    ("openai-compat.ollama", EXITED, None),
    ("openai-compat.ollama", EXITED, None),
    ("openai-compat.ollama", INTERRUPTED_UNSTARTED, None),
    ("openai-responses", NOT_RUN, None),
    ("openai-responses", TIMEOUT, None),
    ("openai-responses", CAP_SIZE, None),
    ("openai-responses", EXITED, None),
    ("openai-responses", INTERRUPTED_RUNNING, None),
    ("bedrock-converse", EXITED, tokens(11, 13, 5, 17, 3)),
    ("bedrock-converse", EXITED, tokens(19, 23, 0, 29, 1)),
    ("bedrock-converse", NOT_RUN, None),
    ("bedrock-converse", EXITED, tokens(31, 37, 8, 41, 5)),
    ("bedrock-converse", CAP_DEADLINE, None),
]

# lane -> (planned, with_usage, without_usage, requests, input, output, reasoning, cache_read), by hand.
# without_usage counts every started cell that ended with no usage: EXITED
# without tokens, TIMEOUT, CAP_REACHED(size) and a started INTERRUPTED.
DENSE_EXPECTED = {
    "anthropic-api": (5, 2, 2, 3, 140, 29, 7, 300),
    "openai-compat.ollama": (5, 1, 2, 4, 5, 3, 2, 1),
    "openai-responses": (5, 0, 4, 0, 0, 0, 0, 0),
    "bedrock-converse": (5, 3, 0, 9, 61, 73, 13, 87),
}

_PATHS = {
    EXITED: [(CellState.RUNNING, {}), (CellState.EXITED, {"rc": 0})],
    TIMEOUT: [(CellState.RUNNING, {}), (CellState.TIMEOUT, {})],
    CAP_SIZE: [(CellState.RUNNING, {}), (CellState.CAP_REACHED, {"reason": "size"})],
    CAP_DEADLINE: [(CellState.CAP_REACHED, {"reason": "deadline"})],
    INTERRUPTED_RUNNING: [(CellState.RUNNING, {}), (CellState.INTERRUPTED, {"detail": "rc-130"})],
    INTERRUPTED_UNSTARTED: [(CellState.INTERRUPTED, {"detail": ledger.UNSTARTED})],
    NOT_RUN: [(CellState.NOT_RUN, {"reason": "token-budget", "detail": "budget-reached"})],
}


def build(cells: List[Cell]) -> RunLedger:
    specs = [spec(lane, n) for n, (lane, _, _) in enumerate(cells)]
    led = RunLedger.new(INPUTS, specs)
    for cell_spec, (_, state, used) in zip(specs, cells):
        for to, kwargs in _PATHS[state]:
            led = led.transition(cell_spec.id, to, **kwargs)
        if used is not None:
            led = led.with_tokens(cell_spec.id, used)
    return led


def as_row(use: lane_use.LaneUse) -> tuple:
    return (
        use.planned,
        use.with_usage,
        use.without_usage,
        use.requests,
        use.input_tokens,
        use.output_tokens,
        use.reasoning_tokens,
        use.cache_read_billed,
    )


class DenseLedgerTests(unittest.TestCase):
    def test_every_lane_counts_and_sums_equal_the_hand_totals(self) -> None:
        by_lane = lane_use.use_by_lane(build(DENSE))

        self.assertEqual(list(by_lane), sorted(DENSE_EXPECTED))
        for lane, expected in DENSE_EXPECTED.items():
            with self.subTest(lane):
                self.assertEqual(by_lane[lane].lane, lane)
                self.assertEqual(as_row(by_lane[lane]), expected)

    def test_one_lane_equals_its_row_of_the_whole_table(self) -> None:
        led = build(DENSE)
        by_lane = lane_use.use_by_lane(led)

        for lane in DENSE_EXPECTED:
            with self.subTest(lane):
                self.assertEqual(lane_use.lane_use(led, lane), by_lane[lane])

    def test_a_lane_the_ledger_does_not_plan_has_no_cells_and_no_use(self) -> None:
        use = lane_use.lane_use(build(DENSE), "gemini")

        self.assertEqual(as_row(use), (0, 0, 0, 0, 0, 0, 0, 0))
        self.assertIsNone(use.per_cell("billed_tokens"))

    def test_the_table_is_read_only(self) -> None:
        by_lane = lane_use.use_by_lane(build(DENSE))

        with self.assertRaises(TypeError):
            by_lane["gemini"] = by_lane["anthropic-api"]  # type: ignore[index]


class OneCellTests(unittest.TestCase):
    def test_each_end_state_alone_counts_as_with_without_or_neither(self) -> None:
        rows = [
            ("exited with usage", EXITED, tokens(1, 1, 0, 0, 1), (1, 0)),
            ("exited without usage", EXITED, None, (0, 1)),
            ("timed out", TIMEOUT, None, (0, 1)),
            ("stopped at its size cap", CAP_SIZE, None, (0, 1)),
            ("interrupted while running", INTERRUPTED_RUNNING, None, (0, 1)),
            ("interrupted before it started", INTERRUPTED_UNSTARTED, None, (0, 0)),
            ("capped by the deadline before it started", CAP_DEADLINE, None, (0, 0)),
            ("not run", NOT_RUN, None, (0, 0)),
        ]
        for name, state, used, expected in rows:
            with self.subTest(name):
                use = lane_use.lane_use(build([("anthropic-api", state, used)]), "anthropic-api")

                self.assertEqual((use.with_usage, use.without_usage), expected)


class Schema1Tests(unittest.TestCase):
    def test_requests_are_unknown_on_every_lane_and_tokens_sum_exactly(self) -> None:
        by_lane = lane_use.use_by_lane(ledger.load(SCHEMA1_SAMPLE))

        self.assertEqual(
            {lane: as_row(use) for lane, use in by_lane.items()},
            {
                "anthropic-api": (2, 1, 1, None, 17, 5, 3, 11),
                "bedrock-invoke": (1, 1, 0, None, 23, 7, 2, 0),
                "openai-compat.ollama": (1, 0, 0, None, 0, 0, 0, 0),
            },
        )
        self.assertIsNone(by_lane["anthropic-api"].per_cell("requests"))
        self.assertEqual(by_lane["anthropic-api"].per_cell("input_tokens"), Fraction(17))


class BilledTokensTests(unittest.TestCase):
    def test_billed_is_input_plus_output_plus_cache_read_without_reasoning(self) -> None:
        by_lane = lane_use.use_by_lane(build(DENSE))

        self.assertEqual(by_lane["anthropic-api"].billed_tokens, 140 + 29 + 300)
        self.assertEqual(by_lane["bedrock-converse"].billed_tokens, 61 + 73 + 87)
        self.assertEqual(by_lane["openai-responses"].billed_tokens, 0)


class PerCellTests(unittest.TestCase):
    def test_average_divides_by_cells_with_usage_exactly(self) -> None:
        by_lane = lane_use.use_by_lane(build(DENSE))
        rows = [
            ("anthropic-api", "requests", Fraction(3, 2)),
            ("anthropic-api", "input_tokens", Fraction(70)),
            ("anthropic-api", "output_tokens", Fraction(29, 2)),
            ("anthropic-api", "billed_tokens", Fraction(469, 2)),
            ("bedrock-converse", "reasoning_tokens", Fraction(13, 3)),
            ("bedrock-converse", "cache_read_billed", Fraction(29)),
            ("bedrock-converse", "billed_tokens", Fraction(221, 3)),
            ("openai-compat.ollama", "billed_tokens", Fraction(9)),
        ]
        for lane, name, expected in rows:
            with self.subTest(f"{lane} {name}"):
                self.assertEqual(by_lane[lane].per_cell(name), expected)

    def test_a_lane_with_no_usage_has_no_average(self) -> None:
        use = lane_use.use_by_lane(build(DENSE))["openai-responses"]

        for name in lane_use.AVERAGE_FIELDS:
            with self.subTest(name):
                self.assertIsNone(use.per_cell(name))

    def test_a_field_that_is_not_summed_is_refused(self) -> None:
        use = lane_use.use_by_lane(build(DENSE))["anthropic-api"]

        for name in ("planned", "with_usage", "lane"):
            with self.subTest(name):
                with self.assertRaises(ValueError):
                    use.per_cell(name)


if __name__ == "__main__":
    unittest.main()
