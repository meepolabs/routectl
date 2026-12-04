"""Per-lane use: what a run's cells used, summed per lane.

Stdlib only. This is the one place a ledger's request and token counts
are summed; the budget gate, the plan's estimate and the report all read
it, so there is no second sum to drift.

A cell is counted when it EXITED with usage (its `tokens` is set). A cell
that started and ended without usage is counted apart, never as zero use:
one that EXITED but whose usage snapshot could not be read, or one that
timed out, reached its size cap or was interrupted, whatever it spent
before it stopped (ledger.ran). A cell that never started counts in
neither. A count that is unknown stays None, never 0: `requests` is
None for every lane of a ledger loaded from schema 1, which did not record
it.

Billed tokens are input + output + cache_read_billed. Reasoning is never
added: on every lane the rig prices, it is already inside the output count.

Public API
  LaneUse                      one lane's counts and sums (frozen)
  LaneUse.billed_tokens        input + output + cache_read_billed
  LaneUse.per_cell(name)       exact per-cell average of a summed field
                               (AVERAGE_FIELDS), over the cells with
                               usage; None with no such cell or an
                               unknown sum
  use_by_lane(ledger)          {lane: LaneUse}, every lane the ledger
                               plans, sorted by lane
  lane_use(ledger, lane)       one lane's LaneUse (all zero when the
                               ledger plans no cell on it)
"""

from __future__ import annotations

import os
import sys
from dataclasses import dataclass
from fractions import Fraction
from types import MappingProxyType
from typing import Dict, List, Mapping, Optional, Tuple

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from ledger import Entry, RunLedger, ran  # noqa: E402

AVERAGE_FIELDS: Tuple[str, ...] = (
    "requests",
    "input_tokens",
    "output_tokens",
    "reasoning_tokens",
    "cache_read_billed",
    "billed_tokens",
)


@dataclass(frozen=True)
class LaneUse:
    lane: str
    planned: int
    with_usage: int
    without_usage: int
    requests: Optional[int]
    input_tokens: int
    output_tokens: int
    reasoning_tokens: int
    cache_read_billed: int

    @property
    def billed_tokens(self) -> int:
        return self.input_tokens + self.output_tokens + self.cache_read_billed

    def per_cell(self, name: str) -> Optional[Fraction]:
        if name not in AVERAGE_FIELDS:
            raise ValueError(f"no per-cell average for {name!r}; want one of {list(AVERAGE_FIELDS)}")
        total = getattr(self, name)
        if total is None or self.with_usage == 0:
            return None
        return Fraction(total, self.with_usage)


def _sum_lane(lane: str, entries: List[Entry], requests_recorded: bool) -> LaneUse:
    with_usage = without_usage = 0
    requests: Optional[int] = 0 if requests_recorded else None
    input_tokens = output_tokens = reasoning_tokens = cache_read_billed = 0
    for entry in entries:
        if not ran(entry):
            continue
        tokens = entry.tokens
        if tokens is None:
            without_usage += 1
            continue
        with_usage += 1
        requests = None if requests is None or tokens.requests is None else requests + tokens.requests
        input_tokens += tokens.input_tokens
        output_tokens += tokens.output_tokens
        reasoning_tokens += tokens.reasoning_tokens
        cache_read_billed += tokens.cache_read_billed
    return LaneUse(
        lane=lane,
        planned=len(entries),
        with_usage=with_usage,
        without_usage=without_usage,
        requests=requests,
        input_tokens=input_tokens,
        output_tokens=output_tokens,
        reasoning_tokens=reasoning_tokens,
        cache_read_billed=cache_read_billed,
    )


def _requests_recorded(ledger: RunLedger) -> bool:
    return ledger.schema_version >= 2


def use_by_lane(ledger: RunLedger) -> Mapping[str, LaneUse]:
    by_lane: Dict[str, List[Entry]] = {}
    for entry in ledger.entries:
        by_lane.setdefault(entry.spec.lane, []).append(entry)
    recorded = _requests_recorded(ledger)
    return MappingProxyType({lane: _sum_lane(lane, by_lane[lane], recorded) for lane in sorted(by_lane)})


def lane_use(ledger: RunLedger, lane: str) -> LaneUse:
    entries = [entry for entry in ledger.entries if entry.spec.lane == lane]
    return _sum_lane(lane, entries, _requests_recorded(ledger))
