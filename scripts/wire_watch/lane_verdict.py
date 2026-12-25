"""Per-lane verdict over the full planned matrix.

Stdlib only. The denominator is every cell matrix.expand plans from the
on-disk cells.tsv, models.tsv, lane configs and cases dir. A lane's rows
are the denominator cells on that lane; the run's results are matched to
them by exact cell id. A planned cell with no result in run.json counts as
`absent` (not run). A result whose id is not in the denominator is listed
apart as outside the planned matrix and never counts as coverage, so a
drifted case or lane config cannot make a lane look tested.

A row is covered only by a PASS or FINDING result whose session completed,
a recorded driver exit of 0, in which every wire check that started finished
and no request ended in network-error (classify.covers). A FINDING whose
driver failed or left no exit, or that has such a check or request, FAILED, NOT_RUN (token-budget included), TIMEOUT,
CAP_REACHED, INTERRUPTED, INCOMPLETE and absent never cover. The outcome
and new-finding counts are raw: they count a FINDING that does not cover.
States, first match wins:
  not-tested    no row covered
  partial       some row covered, some not
  new-findings  every row covered, at least one carries a new finding key
  clean         every row covered, no new finding key
Whether a FINDING row's key is new is the caller's predicate
(`has_new_key`), asked of FINDING rows only; with no baseline every FINDING
row is new (`no_baseline`). The verdict is never run health: a COMPLETE run
can hold a not-tested lane.

The harness x lane rows apply the same verdict to the planned cells of one
(harness family, lane). A driver maps to its family by name: claude-code*
-> claude, codex -> codex, hermes-* -> hermes, pi-* -> pi. Any other driver
is refused (UnmappedDriver), never dropped, so no harness can fall out of
the table unseen.

Public API
  denominator(paths, rows)               planned CellSpecs; raises
                                         DenominatorUnavailable
  verdicts(planned, results, has_new_key) Verdicts
  no_baseline(result)                    the predicate with no baseline
  family(driver)                         harness family; raises UnmappedDriver
  check_drivers(drivers)                 raises UnmappedDriver naming every
                                         driver with no family
  harness_lane_rows(planned, results, has_new_key)
                                         (HarnessLaneRow, ...)
  LaneState, LaneVerdict, Verdicts, HarnessLaneRow, DenominatorUnavailable,
  UnmappedDriver, ABSENT, FAMILIES
"""

from __future__ import annotations

import enum
import os
import re
import sys
from collections import Counter
from dataclasses import dataclass
from typing import Callable, Dict, Iterable, List, Mapping, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import matrix  # noqa: E402
from classify import CellResult, covers  # noqa: E402
from ledger import CellSpec, Outcome  # noqa: E402

ABSENT = "absent"
DRIVER_SUFFIX = ".sh"
# (family, pattern its driver stem fully matches), in table order.
FAMILIES: Tuple[Tuple[str, "re.Pattern[str]"], ...] = (
    ("claude", re.compile(r"claude-code[a-z0-9-]*")),
    ("codex", re.compile(r"codex")),
    ("hermes", re.compile(r"hermes-[a-z0-9-]+")),
    ("pi", re.compile(r"pi-[a-z0-9-]+")),
)


class DenominatorUnavailable(Exception):
    """The planned matrix could not be expanded; carries the error type."""


class UnmappedDriver(Exception):
    """A driver no harness family claims; carries the sorted driver names."""

    def __init__(self, drivers: Sequence[str]) -> None:
        super().__init__(", ".join(drivers))
        self.drivers = tuple(drivers)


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
class HarnessLaneRow:
    family: str
    # `lane` is the cell lane; covered, planned and new_findings count the
    # family's planned cells on it.
    verdict: LaneVerdict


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


def family(driver: str) -> str:
    stem = driver[: -len(DRIVER_SUFFIX)] if driver.endswith(DRIVER_SUFFIX) else ""
    for name, pattern in FAMILIES:
        if pattern.fullmatch(stem):
            return name
    raise UnmappedDriver((driver,))


def check_drivers(drivers: Iterable[str]) -> None:
    unmapped = set()
    for driver in set(drivers):
        try:
            family(driver)
        except UnmappedDriver:
            unmapped.add(driver)
    if unmapped:
        raise UnmappedDriver(sorted(unmapped))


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
    covered = sum(1 for r in mine if covers(r.outcome, r.driver_rc, r.markers))
    new = sum(1 for r in mine if r.outcome is Outcome.FINDING and has_new_key(r))
    return LaneVerdict(lane, _state(covered, len(ids), new), covered, len(ids), tuple(outcomes), new)


def _planned_results(planned: Sequence[CellSpec], results: Sequence[CellResult]) -> Dict[str, CellResult]:
    planned_ids = {spec.id for spec in planned}
    return {r.entry.spec.id: r for r in results if r.entry.spec.id in planned_ids}


def verdicts(planned: Sequence[CellSpec], results: Sequence[CellResult],
             has_new_key: Callable[[CellResult], bool]) -> Verdicts:
    """One LaneVerdict per lane of `planned`, in first-planned order."""
    lanes: Dict[str, List[str]] = {}
    for spec in planned:
        lanes.setdefault(spec.lane, []).append(spec.id)
    planned_ids = {spec.id for spec in planned}
    by_id = _planned_results(planned, results)
    outside = tuple(sorted(r.entry.spec.id for r in results if r.entry.spec.id not in planned_ids))
    return Verdicts(tuple(_lane_verdict(lane, ids, by_id, has_new_key) for lane, ids in lanes.items()), outside)


def harness_lane_rows(planned: Sequence[CellSpec], results: Sequence[CellResult],
                      has_new_key: Callable[[CellResult], bool]) -> Tuple[HarnessLaneRow, ...]:
    """One row per (family, lane) of `planned`: families in FAMILIES order,
    lanes in first-planned order. Raises UnmappedDriver before any row."""
    check_drivers(spec.driver for spec in planned)
    groups: Dict[Tuple[str, str], List[str]] = {}
    for spec in planned:
        groups.setdefault((family(spec.driver), spec.lane), []).append(spec.id)
    order = [name for name, _ in FAMILIES]
    keys = sorted(groups, key=lambda k: order.index(k[0]))
    by_id = _planned_results(planned, results)
    return tuple(HarnessLaneRow(fam, _lane_verdict(lane, groups[(fam, lane)], by_id, has_new_key))
                 for fam, lane in keys)
