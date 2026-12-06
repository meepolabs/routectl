"""Paid lanes: load paid_lanes.tsv and price billed tokens in dollars.

Stdlib only. A lane with a row in paid_lanes.tsv is paid; every other lane
is free. Each row says how the lane is admitted to a run (`required`: the
run refuses to start without a --token-budget for it; `opt-in`: without
one it is planned but never launched) and prices input, output and
cache-read tokens per million; a price written `-` is unknown, and a cell
that used that dimension has no dollar figure (None), never 0.

Public API
  DEFAULT_PATH                    the committed paid_lanes.tsv
  REQUIRED, OPT_IN, ADMISSIONS    the admission values
  PaidLane                        one validated row; a None price is `-`
  PaidLanesError                  refusal; .failures names each bad row
  load(path, cells_tsv)           {lane: PaidLane}, or PaidLanesError
  lanes_admitted(paid, admission) the lanes of `paid` with that admission
  dollars(input_tokens, output_tokens, cache_read_billed, row)
                                  sum(tokens * price / 1e6) over the three
                                  billed dimensions, or None
"""

from __future__ import annotations

import datetime
import math
import os
import re
import sys
from dataclasses import dataclass
from typing import Dict, FrozenSet, List, Mapping, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import matrix  # noqa: E402

DEFAULT_PATH = os.path.join(HERE, "paid_lanes.tsv")
COLUMNS = [
    "lane",
    "admission",
    "input_usd_per_mtok",
    "output_usd_per_mtok",
    "cache_read_usd_per_mtok",
    "source",
    "as_of",
]
PRICE_COLUMNS = COLUMNS[2:5]
REQUIRED = "required"
OPT_IN = "opt-in"
ADMISSIONS = (REQUIRED, OPT_IN)
UNPRICED = "-"
# A plain decimal: no sign, exponent, nan or inf. A long enough digit run
# still parses to inf, so the parsed value is checked too.
PRICE_RE = re.compile(r"^[0-9]+(?:\.[0-9]+)?$")
AS_OF_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
TOKENS_PER_MTOK = 1_000_000


class PaidLanesError(Exception):
    def __init__(self, failures: Sequence[str]) -> None:
        super().__init__("\n".join(failures))
        self.failures = tuple(failures)


@dataclass(frozen=True)
class PaidLane:
    lane: str
    admission: str
    input_usd_per_mtok: Optional[float]
    output_usd_per_mtok: Optional[float]
    cache_read_usd_per_mtok: Optional[float]
    source: str
    as_of: str


def _price(value: str) -> Tuple[Optional[float], Optional[str]]:
    if value == UNPRICED:
        return None, None
    if not PRICE_RE.match(value):
        return None, f"not a non-negative decimal or `{UNPRICED}`"
    price = float(value)
    if not math.isfinite(price):
        return None, "not finite"
    return price, None


def _as_of_problem(value: str) -> Optional[str]:
    if not AS_OF_RE.match(value):
        return "not YYYY-MM-DD"
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return "not a calendar date"
    return None


def _row_failures(raw: Dict[str, str], lanes: FrozenSet[str]) -> Tuple[List[str], Dict[str, Optional[float]]]:
    problems: List[str] = []
    if raw["lane"] not in lanes:
        problems.append(f"lane {raw['lane']!r} is not a cells.tsv lane")
    if raw["admission"] not in ADMISSIONS:
        problems.append(f"admission {raw['admission']!r} is not one of {', '.join(ADMISSIONS)}")
    prices: Dict[str, Optional[float]] = {}
    for column in PRICE_COLUMNS:
        prices[column], problem = _price(raw[column])
        if problem:
            problems.append(f"{column} {raw[column]!r}: {problem}")
    if not raw["source"].strip():
        problems.append("source is empty")
    as_of = _as_of_problem(raw["as_of"])
    if as_of:
        problems.append(f"as_of {raw['as_of']!r}: {as_of}")
    return problems, prices


def load(path: str, cells_tsv: str) -> Dict[str, PaidLane]:
    """{lane: PaidLane} for every row. Raises PaidLanesError naming every
    bad row, or the header or column count that stopped the read."""
    try:
        lanes = matrix.cell_lanes(cells_tsv)
        rows = matrix.read_tsv(path, COLUMNS)
    except matrix.MatrixError as exc:
        raise PaidLanesError(exc.failures) from None
    failures: List[str] = []
    seen: Dict[str, int] = {}
    paid: Dict[str, PaidLane] = {}
    for number, raw in rows:
        problems, prices = _row_failures(raw, lanes)
        if raw["lane"] in seen:
            problems.append(f"duplicates line {seen[raw['lane']]} (same lane)")
        seen.setdefault(raw["lane"], number)
        failures.extend(f"{path}:{number}: {p}" for p in problems)
        if not problems:
            paid[raw["lane"]] = PaidLane(
                lane=raw["lane"],
                admission=raw["admission"],
                input_usd_per_mtok=prices["input_usd_per_mtok"],
                output_usd_per_mtok=prices["output_usd_per_mtok"],
                cache_read_usd_per_mtok=prices["cache_read_usd_per_mtok"],
                source=raw["source"],
                as_of=raw["as_of"],
            )
    if failures:
        raise PaidLanesError(failures)
    return paid


def lanes_admitted(paid: Mapping[str, PaidLane], admission: str) -> FrozenSet[str]:
    return frozenset(lane for lane, row in paid.items() if row.admission == admission)


def dollars(input_tokens: int, output_tokens: int, cache_read_billed: int, row: PaidLane) -> Optional[float]:
    """Dollars for one cell's billed tokens, or None when a dimension with
    tokens has no price. Reasoning is not an argument: on the openai-compat,
    Anthropic and Bedrock lanes it is already counted inside output_tokens."""
    total = 0.0
    for tokens, price in (
        (input_tokens, row.input_usd_per_mtok),
        (output_tokens, row.output_usd_per_mtok),
        (cache_read_billed, row.cache_read_usd_per_mtok),
    ):
        if tokens == 0:
            continue
        if price is None:
            return None
        total += tokens * price / TOKENS_PER_MTOK
    return total
