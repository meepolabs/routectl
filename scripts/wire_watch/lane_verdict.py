"""Per-lane verdict over the full planned matrix.

Stdlib only. The denominator is every cell matrix.expand plans from the
on-disk cells.tsv, models.tsv, lane configs and cases dir. A lane's rows
are the denominator cells on that lane; the run's results are matched to
them by exact cell id. A planned cell with no result in run.json counts as
`absent` (not run). A result whose id is not in the denominator is listed
apart as outside the planned matrix and never counts as coverage, so a
drifted case or lane config cannot make a lane look tested.

A row is covered only by a PASS or FINDING result. FAILED, NOT_RUN
(token-budget included), TIMEOUT, CAP_REACHED, INTERRUPTED, INCOMPLETE and
absent never cover. States, first match wins:
  not-tested    no row covered
  partial       some row covered, some not
  new-findings  every row covered, at least one carries a new finding key
  clean         every row covered, no new finding key
Whether a FINDING row's key is new is the caller's predicate
(`has_new_key`); with no baseline every FINDING row is new (`no_baseline`).
The verdict is never run health: a COMPLETE run can hold a not-tested lane.

Public API
  denominator(paths, rows)               planned CellSpecs; raises
                                         DenominatorUnavailable
  verdicts(planned, results, has_new_key) Verdicts
  no_baseline(result)                    the predicate with no baseline
  LaneState, LaneVerdict, Verdicts, DenominatorUnavailable, COVERING, ABSENT
"""

from __future__ import annotations

import enum
import os
import sys
from collections import Counter
from dataclasses import dataclass
from typing import Callable, Dict, List, Mapping, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import matrix  # noqa: E402
from classify import CellResult  # noqa: E402
from ledger import CellSpec, Outcome  # noqa: E402

COVERING = frozenset({Outcome.PASS, Outcome.FINDING})
ABSENT = "absent"


class DenominatorUnavailable(Exception):
    """The planned matrix could not be expanded; carries the error type."""


class LaneState(str, enum.Enum):
    CLEAN = "clean"
    NEW_FINDINGS = "new-findings"
    PARTIAL = "partial"
    NOT_TESTED = "not-tested"


@dataclass(frozen=True)
class LaneVerdict:
    lane: str
    state: LaneState
    covered: int
    planned: int
    # (outcome value or ABSENT, count), Outcome order then ABSENT; zeros left out.
    outcomes: Tuple[Tuple[str, int], ...]
    # Rows whose result carries a finding key the baseline lacks.
    new_findings: int


@dataclass(frozen=True)
class Verdicts:
    lanes: Tuple[LaneVerdict, ...]
    # Ledger cell ids not in the denominator, sorted.
    outside: Tuple[str, ...]


def denominator(paths: matrix.Paths, rows: Sequence[matrix.CellRow]) -> Tuple[CellSpec, ...]:
    """matrix.expand over `rows`. No rows (cells.tsv did not load) is
    unavailable too, never an empty matrix."""
    if not rows:
        raise DenominatorUnavailable("no cells.tsv rows")
    try:
        return matrix.expand(paths, rows)
    except (matrix.MatrixError, matrix.lane_configs.ParseError, OSError, UnicodeDecodeError) as exc:
        raise DenominatorUnavailable(exc.__class__.__name__) from None


def no_baseline(result: CellResult) -> bool:
    return result.outcome is Outcome.FINDING


def _state(covered: int, planned: int, new_findings: int) -> LaneState:
    if covered == 0:
        return LaneState.NOT_TESTED
    if covered < planned:
        return LaneState.PARTIAL
    return LaneState.NEW_FINDINGS if new_findings else LaneState.CLEAN


def _lane_verdict(lane: str, ids: Sequence[str], by_id: Mapping[str, CellResult],
                  has_new_key: Callable[[CellResult], bool]) -> LaneVerdict:
    mine = [by_id[i] for i in ids if i in by_id]
    tally = Counter(r.outcome for r in mine)
    outcomes = [(o.value, tally[o]) for o in Outcome if tally[o]]
    absent = len(ids) - len(mine)
    if absent:
        outcomes.append((ABSENT, absent))
    covered = sum(1 for r in mine if r.outcome in COVERING)
    new = sum(1 for r in mine if r.outcome in COVERING and has_new_key(r))
    return LaneVerdict(lane, _state(covered, len(ids), new), covered, len(ids), tuple(outcomes), new)


def verdicts(planned: Sequence[CellSpec], results: Sequence[CellResult],
             has_new_key: Callable[[CellResult], bool]) -> Verdicts:
    """One LaneVerdict per lane of `planned`, in first-planned order."""
    lanes: Dict[str, List[str]] = {}
    for spec in planned:
        lanes.setdefault(spec.lane, []).append(spec.id)
    planned_ids = {spec.id for spec in planned}
    by_id = {r.entry.spec.id: r for r in results if r.entry.spec.id in planned_ids}
    outside = tuple(sorted(r.entry.spec.id for r in results if r.entry.spec.id not in planned_ids))
    return Verdicts(tuple(_lane_verdict(lane, ids, by_id, has_new_key) for lane, ids in lanes.items()), outside)
