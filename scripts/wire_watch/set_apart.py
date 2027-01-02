"""The findings a report shows apart from new and standing ones.

Stdlib only, pure. A set-apart finding stays in its cell's record and
outcome (the cell is still a FINDING); it is never a comparison key, so it
never makes a cell newly broken or counts as a new finding in a lane
verdict, which counts it in its own column when the baseline cell did not
hold it. One class, as narrow as the evidence allows:

  overflow beside detailed rows
                 An overflow finding (leg unknown, no path: losses the
                 daemon's finding ring dropped) whose (wire lane,
                 path_class) also has a retained loss row in the same
                 cell. Its losses are real, but their paths are gone;
                 the retained rows of that class are what the comparison
                 keys on. An overflow on a class with no retained row
                 stays a new finding. What it gives up: a cell that starts
                 overflowing on a class it already reports does not read
                 newly broken on the overflow alone.

Public API
  OVERFLOW                  the class label
  classifier(record, finding)
                            a compare.Apart: the label, or None
"""

from __future__ import annotations

import os
import sys
from typing import Optional

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import classify  # noqa: E402
from cells_record import FindingRecord, Record  # noqa: E402

OVERFLOW = "overflow beside detailed rows"


def _is_overflow_beside_rows(record: Record, f: FindingRecord) -> bool:
    if f.leg != classify.LEG_UNKNOWN:
        return False
    return any(g.leg != classify.LEG_UNKNOWN and (g.lane, g.path_class) == (f.lane, f.path_class)
               for g in record.findings)


def classifier(record: Record, f: FindingRecord) -> Optional[str]:
    return OVERFLOW if _is_overflow_beside_rows(record, f) else None
