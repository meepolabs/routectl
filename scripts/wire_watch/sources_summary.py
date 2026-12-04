"""Per-lane model sources: what report.py and run.py --plan both show.

Stdlib only. summarize() folds the models and model_sources rows a run
recorded (ledger.RunInputs.models / model_sources) into one LaneSources
per model_sources row, in that row order: the lane's state, as_of,
source and window verbatim, its primary and extra nicknames in file
order, and how many listed rows it has. A lane counts as refreshed only
when its state is exactly `refreshed`; any other state (`hand`, or a
value outside the vocabulary) is not refreshed and is shown NOT
REFRESHED, so a bad state can never raise the refreshed count.

Both callers render these rows and refreshed_line() as they are; neither
computes its own count.

Public API
  NOT_REFRESHED              the marker a lane that is not refreshed shows
  LaneSources                one lane's row
  SourcesSummary             the rows plus refreshed and total lane counts
  summarize(models, sources) SourcesSummary
  refreshed_line(summary)    "models refreshed: N of M lanes"
"""

from __future__ import annotations

import os
import sys
from dataclasses import dataclass
from typing import Sequence, Tuple

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, _HERE)
sys.path.insert(0, os.path.join(_HERE, "..", "drivers", "config"))

from lane_configs import EXTRA_TIER, LISTED_TIER, PRIMARY_TIER, REFRESHED_STATE  # noqa: E402
from ledger import ModelRow, ModelSourceRow  # noqa: E402

NOT_REFRESHED = "NOT REFRESHED"


@dataclass(frozen=True)
class LaneSources:
    lane: str
    state: str
    as_of: str
    source: str
    window: str
    primaries: Tuple[str, ...]
    extras: Tuple[str, ...]
    listed: int

    @property
    def refreshed(self) -> bool:
        return self.state == REFRESHED_STATE


@dataclass(frozen=True)
class SourcesSummary:
    lanes: Tuple[LaneSources, ...]

    @property
    def refreshed(self) -> int:
        return sum(1 for lane in self.lanes if lane.refreshed)

    @property
    def total(self) -> int:
        return len(self.lanes)


def _nicknames(rows: Sequence[ModelRow], tier: str) -> Tuple[str, ...]:
    return tuple(row.nickname for row in rows if row.tier == tier)


def summarize(models: Sequence[ModelRow], sources: Sequence[ModelSourceRow]) -> SourcesSummary:
    lanes = []
    for src in sources:
        mine = [row for row in models if row.lane == src.lane]
        lanes.append(LaneSources(
            lane=src.lane, state=src.state, as_of=src.as_of, source=src.source, window=src.window,
            primaries=_nicknames(mine, PRIMARY_TIER), extras=_nicknames(mine, EXTRA_TIER),
            listed=sum(1 for row in mine if row.tier == LISTED_TIER),
        ))
    return SourcesSummary(tuple(lanes))


def refreshed_line(summary: SourcesSummary) -> str:
    return f"models refreshed: {summary.refreshed} of {summary.total} lanes"
