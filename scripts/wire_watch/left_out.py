"""Planned cells a run has no record of, and what an older run.json leaves
the report unable to say.

Stdlib only, pure. A cell the matrix plans and run.json does not hold was
either left out on purpose by run.py's --only globs, which run.json records
(ledger.RunInputs.only), or it is missing: then Wire Watch did not do its
job, and the run is INCOMPLETE. A held, over-budget or otherwise NOT_RUN
cell has a record, so it is neither. A run.json from before the globs were
recorded cannot tell the two apart, so nothing is called missing there and
the report header says so.

Public API
  missing_cells(led, planned)  ids of the planned cells run.json should hold
                               and does not, in planned order
  missing_reasons(led, planned)
                               one status reason per missing cell
  older_lines(led, kept)       the header lines for a run or a baseline
                               whose run.json records neither globs nor
                               file digests
  OLDER_RUN_LINE, OLDER_BASELINE_LINE
"""

from __future__ import annotations

import fnmatch
import os
import sys
from typing import List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from ledger import CellSpec, RunLedger  # noqa: E402
from mdtext import Md, cat, esc, lit  # noqa: E402

OLDER_RUN_LINE = ("This run's `run.json` has an earlier schema and does not record its `--only` globs or the digests "
                  "of its case files and lane configs: the report cannot tell a missing test from one left out on "
                  "purpose, or see an edited prompt or config")
OLDER_BASELINE_LINE = ("The baseline's `run.json` has an earlier schema and does not record its `--only` globs or the "
                       "digests of its case files and lane configs: the report cannot tell a test missing from the "
                       "baseline from one left out of it on purpose, or see a prompt or config edited since")


def missing_cells(led: RunLedger, planned: Sequence[CellSpec]) -> Tuple[str, ...]:
    only = led.inputs.only
    if only is None:
        return ()
    held = {entry.spec.id for entry in led.entries}
    return tuple(spec.id for spec in planned if spec.id not in held
                 and (not only or any(fnmatch.fnmatchcase(spec.id, glob) for glob in only)))


def missing_reasons(led: RunLedger, planned: Sequence[CellSpec]) -> List[Md]:
    """None for a run.json that holds no cell at all: that is one reason of
    its own, not one per planned cell."""
    if not led.entries:
        return []
    return [cat(lit("planned cell with no record in `run.json`: "), esc(cell)) for cell in missing_cells(led, planned)]


def older_lines(led: Optional[RunLedger], kept: Optional[RunLedger]) -> List[Md]:
    sides = ((led, OLDER_RUN_LINE), (kept, OLDER_BASELINE_LINE))
    lines = [lit(line) for side, line in sides if side is not None and side.inputs.only is None]
    return lines + [lit("")] if lines else []
