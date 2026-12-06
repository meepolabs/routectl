"""Token budgets for paid lanes: the run flags and the launch admission.

Stdlib only. A paid lane (a paid_lanes.tsv row) runs only under a budget
the operator gives for this run, `--token-budget LANE=TOKENS`. A
`required` lane planned without one refuses the run; an `opt-in` lane
without one is planned but every cell of it is NOT_RUN(token-budget) with
detail `not-opted-in` and none launches, so the budget is the opt-in. The
budget
is a stop-launching threshold, not a ceiling: a paid lane runs one cell at
a time, and before each of its launches the lane's billed use so far
(lane_use, never a sum of its own) is compared with the budget. At or over
it, the lane's unstarted cells are NOT_RUN(token-budget) with detail
`budget-reached`; when a started cell of the lane ended with no usage
record (it exited without one, timed out, reached its size cap or was
interrupted), the lane's use is unknown and they are stopped with detail
`lane-use-unknown`. So a
lane overshoots its budget by at most the one cell that crossed it.

Public API
  BUDGET_REACHED, LANE_USE_UNKNOWN, NOT_OPTED_IN
                                     the NOT_RUN(token-budget) details
  BudgetError                        a refused flag or budget set
  parse_flags(values)                {lane: tokens} from LANE=TOKENS
                                     strings; BudgetError on a malformed
                                     one, TOKENS <= 0, or a repeated lane
  check(planned_lanes, required, paid, budgets)
                                     BudgetError when a planned required
                                     lane has no budget or a budget names a
                                     lane that is not paid
  mark_not_opted_in(ledger, opt_in, budgets)
                                     the ledger with every PENDING cell of
                                     an opt-in lane without a budget
                                     NOT_RUN(token-budget, not-opted-in)
  Admission(budgets)                 launch decisions over checked budgets:
    .held(lane, running_lanes)       a paid lane with a cell in flight
    .stop_detail(ledger, lane)       the detail to stop the lane with, or
                                     None while it may launch
"""

from __future__ import annotations

import os
import re
import sys
from dataclasses import dataclass
from typing import AbstractSet, Dict, Iterable, List, Mapping, Optional, Sequence

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from lane_use import lane_use  # noqa: E402
from ledger import LANE_RE, CellState, NotRunReason, RunLedger  # noqa: E402

BUDGET_REACHED = "budget-reached"
LANE_USE_UNKNOWN = "lane-use-unknown"
NOT_OPTED_IN = "not-opted-in"
TOKENS_RE = re.compile(r"^[0-9]+$")


class BudgetError(Exception):
    pass


def _parse_one(value: str) -> tuple:
    lane, sep, tokens = value.partition("=")
    if not sep or not LANE_RE.fullmatch(lane) or not TOKENS_RE.fullmatch(tokens):
        raise BudgetError(f"--token-budget {value!r} is not LANE=TOKENS")
    count = int(tokens)
    if count <= 0:
        raise BudgetError(f"--token-budget {value!r}: TOKENS must be a positive integer")
    return lane, count


def parse_flags(values: Sequence[str]) -> Dict[str, int]:
    budgets: Dict[str, int] = {}
    for value in values:
        lane, count = _parse_one(value)
        if lane in budgets:
            raise BudgetError(f"--token-budget names lane {lane!r} twice")
        budgets[lane] = count
    return budgets


def check(planned_lanes: Iterable[str], required: AbstractSet[str], paid: AbstractSet[str],
          budgets: Mapping[str, int]) -> None:
    problems: List[str] = []
    for lane in sorted(set(planned_lanes) & required):
        if lane not in budgets:
            problems.append(f"paid lane {lane!r} is required and planned without a --token-budget")
    for lane in sorted(budgets):
        if lane not in paid:
            problems.append(f"--token-budget names lane {lane!r}, which is not paid")
    if problems:
        raise BudgetError("; ".join(problems))


def mark_not_opted_in(led: RunLedger, opt_in: AbstractSet[str], budgets: Mapping[str, int]) -> RunLedger:
    out = led
    for entry in led.entries:
        lane = entry.spec.lane
        if entry.state is CellState.PENDING and lane in opt_in and lane not in budgets:
            out = out.transition(entry.spec.id, CellState.NOT_RUN, reason=NotRunReason.TOKEN_BUDGET.value,
                                 detail=NOT_OPTED_IN)
    return out


@dataclass(frozen=True)
class Admission:
    """Over budgets that passed check() and a ledger mark_not_opted_in
    has marked: every paid lane with a cell left to launch has a budget,
    so a lane with a budget is exactly such a paid lane."""

    budgets: Mapping[str, int]

    def held(self, lane: str, running_lanes: AbstractSet[str]) -> bool:
        return lane in self.budgets and lane in running_lanes

    def stop_detail(self, led: RunLedger, lane: str) -> Optional[str]:
        budget = self.budgets.get(lane)
        if budget is None:
            return None
        use = lane_use(led, lane)
        if use.without_usage:
            return LANE_USE_UNKNOWN
        if use.billed_tokens >= budget:
            return BUDGET_REACHED
        return None
