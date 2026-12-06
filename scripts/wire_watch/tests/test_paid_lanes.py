"""paid_lanes.py: the paid_lanes.tsv loader and the dollar function.

Loads run against the committed cells.tsv, so a lane check is against the
real lane names; a planted table lives in a throwaway directory.
"""

import os
import sys
import tempfile
import unittest
from typing import List

HERE = os.path.dirname(os.path.abspath(__file__))
WIRE_WATCH = os.path.dirname(HERE)
sys.path.insert(0, WIRE_WATCH)

import matrix  # noqa: E402
import paid_lanes  # noqa: E402

CELLS_TSV = os.path.join(WIRE_WATCH, "cells.tsv")
HEADER = "\t".join(paid_lanes.COLUMNS)
REAL_LANE = "openai-compat.ollama"
OTHER_LANE = "anthropic-api"
GOOD = "\t".join([REAL_LANE, "required", "0.28", "1.1", "0.028", "https://example.com/pricing", "2026-12-01"])


def row(**fields: str) -> str:
    values = dict(zip(paid_lanes.COLUMNS, GOOD.split("\t")))
    values.update(fields)
    return "\t".join(values[c] for c in paid_lanes.COLUMNS)


def priced(input_usd: str, output_usd: str, cache_read_usd: str) -> paid_lanes.PaidLane:
    loaded = PaidLanesLoadTests.load_lines(
        [HEADER, row(input_usd_per_mtok=input_usd, output_usd_per_mtok=output_usd,
                     cache_read_usd_per_mtok=cache_read_usd)]
    )
    return loaded[REAL_LANE]


class PaidLanesLoadTests(unittest.TestCase):
    @staticmethod
    def load_lines(lines: List[str]) -> dict:
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "paid_lanes.tsv")
            with open(path, "w", encoding="utf-8") as handle:
                handle.write("# planted\n" + "".join(line + "\n" for line in lines))
            return paid_lanes.load(path, CELLS_TSV)

    def test_the_committed_table_holds_the_deepseek_lanes_required_and_the_other_paid_lanes_opt_in(self) -> None:
        loaded = paid_lanes.load(paid_lanes.DEFAULT_PATH, CELLS_TSV)

        self.assertEqual(
            {lane: row.admission for lane, row in loaded.items()},
            {
                "openai-compat.deepseek": paid_lanes.REQUIRED,
                "anthropic-api.deepseek": paid_lanes.REQUIRED,
                "openai-compat.opencode": paid_lanes.OPT_IN,
                "openai-compat.openrouter-paid": paid_lanes.OPT_IN,
            },
        )
        for lane, row in loaded.items():
            with self.subTest(lane):
                self.assertTrue(row.source.startswith("https://"), row.source)
                self.assertNotIn(None, (row.input_usd_per_mtok, row.output_usd_per_mtok, row.cache_read_usd_per_mtok))

    def test_a_row_on_a_real_lane_loads_with_its_prices(self) -> None:
        self.assertIn(REAL_LANE, matrix.cell_lanes(CELLS_TSV))

        loaded = self.load_lines([HEADER, GOOD])

        self.assertEqual(
            loaded,
            {
                REAL_LANE: paid_lanes.PaidLane(
                    lane=REAL_LANE,
                    admission="required",
                    input_usd_per_mtok=0.28,
                    output_usd_per_mtok=1.1,
                    cache_read_usd_per_mtok=0.028,
                    source="https://example.com/pricing",
                    as_of="2026-12-01",
                )
            },
        )

    def test_each_admission_loads_and_lanes_admitted_splits_by_it(self) -> None:
        loaded = self.load_lines([HEADER, GOOD, row(lane=OTHER_LANE, admission="opt-in")])

        self.assertEqual(loaded[REAL_LANE].admission, paid_lanes.REQUIRED)
        self.assertEqual(loaded[OTHER_LANE].admission, paid_lanes.OPT_IN)
        self.assertEqual(paid_lanes.lanes_admitted(loaded, paid_lanes.REQUIRED), {REAL_LANE})
        self.assertEqual(paid_lanes.lanes_admitted(loaded, paid_lanes.OPT_IN), {OTHER_LANE})

    def test_a_dash_price_loads_as_none(self) -> None:
        loaded = self.load_lines([HEADER, row(cache_read_usd_per_mtok="-")])

        self.assertIsNone(loaded[REAL_LANE].cache_read_usd_per_mtok)

    def test_bad_rows_are_refused_naming_the_row(self) -> None:
        cases = [
            ("unknown lane", row(lane="no-such-lane"), "not a cells.tsv lane"),
            ("unknown admission", row(admission="optional"), "admission 'optional' is not one of required, opt-in"),
            ("empty admission", row(admission=""), "admission '' is not one of"),
            ("admission in another case", row(admission="Required"), "admission 'Required'"),
            ("negative price", row(input_usd_per_mtok="-1"), "input_usd_per_mtok"),
            ("nan price", row(output_usd_per_mtok="nan"), "output_usd_per_mtok"),
            ("inf price", row(output_usd_per_mtok="inf"), "output_usd_per_mtok"),
            ("overflowing price", row(cache_read_usd_per_mtok="9" * 400), "not finite"),
            ("empty price", row(input_usd_per_mtok=""), "input_usd_per_mtok"),
            ("as_of not a date shape", row(as_of="2026/12/01"), "not YYYY-MM-DD"),
            ("as_of not a calendar date", row(as_of="2026-02-30"), "not a calendar date"),
            ("empty source", row(source=" "), "source is empty"),
        ]
        for name, bad, expected in cases:
            with self.subTest(name):
                with self.assertRaises(paid_lanes.PaidLanesError) as caught:
                    self.load_lines([HEADER, row(lane=OTHER_LANE), bad])
                self.assertEqual(len(caught.exception.failures), 1)
                self.assertRegex(caught.exception.failures[0], r"paid_lanes\.tsv:4: ")
                self.assertIn(expected, caught.exception.failures[0])

    def test_a_duplicate_lane_is_refused_naming_both_lines(self) -> None:
        with self.assertRaises(paid_lanes.PaidLanesError) as caught:
            self.load_lines([HEADER, GOOD, GOOD])

        self.assertEqual(len(caught.exception.failures), 1)
        self.assertRegex(caught.exception.failures[0], r"paid_lanes\.tsv:4: duplicates line 3")

    def test_a_malformed_table_is_refused(self) -> None:
        cases = [
            ("wrong column count", [HEADER, GOOD + "\textra"], "expected 7 columns"),
            ("wrong header", [HEADER.replace("as_of", "date"), GOOD], "header must be"),
            ("no admission column", [HEADER.replace("\tadmission", ""), GOOD.replace("\trequired", "")],
             "header must be"),
            ("no header", [], "no header row"),
        ]
        for name, lines, expected in cases:
            with self.subTest(name):
                with self.assertRaises(paid_lanes.PaidLanesError) as caught:
                    self.load_lines(lines)
                self.assertIn(expected, caught.exception.failures[0])


class DollarsTests(unittest.TestCase):
    def test_dollars_sum_each_billed_dimension_at_its_price(self) -> None:
        lane = priced("2", "8", "0.5")

        # 1.5M input * $2 + 0.25M output * $8 + 4M cache reads * $0.5 = 3 + 2 + 2
        self.assertEqual(paid_lanes.dollars(1_500_000, 250_000, 4_000_000, lane), 7.0)

    def test_each_dimension_takes_its_own_price(self) -> None:
        lane = priced("1", "10", "100")
        cases = [
            ("input", (1_000_000, 0, 0), 1.0),
            ("output", (0, 1_000_000, 0), 10.0),
            ("cache_read", (0, 0, 1_000_000), 100.0),
        ]
        for name, tokens, expected in cases:
            with self.subTest(name):
                self.assertEqual(paid_lanes.dollars(*tokens, lane), expected)

    def test_reasoning_is_never_an_input(self) -> None:
        # Reasoning tokens are already inside output_tokens on openai-compat,
        # Anthropic and Bedrock lanes (crates/routectl-usage/src/cost.rs Rates
        # doc; crates/routectl-cli/src/handlers/usage_capture.rs stores
        # completion_tokens as output_tokens), so pricing them again would
        # bill them twice.
        with self.assertRaises(TypeError):
            paid_lanes.dollars(0, 0, 0, priced("1", "1", "1"), reasoning_tokens=1)  # type: ignore[call-arg]

    def test_an_unpriced_dimension_with_tokens_gives_none(self) -> None:
        cases = [
            ("input", priced("-", "1", "1"), (1, 0, 0)),
            ("output", priced("1", "-", "1"), (0, 1, 0)),
            ("cache_read", priced("1", "1", "-"), (0, 0, 1)),
        ]
        for name, lane, tokens in cases:
            with self.subTest(name):
                self.assertIsNone(paid_lanes.dollars(*tokens, lane))

    def test_an_unpriced_dimension_without_tokens_still_prices_the_rest(self) -> None:
        lane = priced("2", "8", "-")

        self.assertEqual(paid_lanes.dollars(1_000_000, 1_000_000, 0, lane), 10.0)


if __name__ == "__main__":
    unittest.main()
