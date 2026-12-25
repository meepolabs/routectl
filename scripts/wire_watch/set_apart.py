"""The findings a report shows apart from new and standing ones.

Stdlib only, pure. A set-apart finding stays in its cell's record and
outcome (the cell is still a FINDING); it is never a comparison key, so it
never makes a cell newly broken or counts as a new finding in a lane
verdict, which counts it in its own column when the baseline cell did not
hold it. Two classes, each as narrow as the evidence allows:

  tool sort      On a lane whose config presents the Claude Code identity
                 with tool normalization on (matrix.tool_sort_lanes), the
                 egress renames every tool and sorts the tools array by
                 the new name for a client that is not Claude Code. The
                 daemon's comparer aligns array entries only when they are
                 equal, so it pairs different tools by index and reports
                 their members as missing, added or changed. A finding is
                 in this class when it is a `missing`, `added` or
                 `changed` loss on the request leg of an `<ingress>->
                 anthropic-api` wire lane, at a path strictly inside one
                 tool (`/tools/<i>/...`), in a cell on such a lane whose
                 driver is not a Claude Code driver (a Claude Code client
                 is never sorted). Any other path, leg, class, lane or
                 driver stays an ordinary finding. What it gives up: a
                 real change inside a tool on such a cell reads the same
                 and is shown here, not as new. The evidence cannot tell
                 the two apart: the landed fixture holds one request
                 while the rows cover every turn, and a cell the capture
                 rig refused lands none.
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
  TOOL_SORT, OVERFLOW       the class labels
  classifier(tool_sort_lanes)
                            compare.Apart: (record, finding) -> label or None
"""

from __future__ import annotations

import os
import re
import sys
from typing import FrozenSet, Optional

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import classify  # noqa: E402
import compare  # noqa: E402
import lane_verdict  # noqa: E402
from cells_record import FindingRecord, Record  # noqa: E402

TOOL_SORT = "tool sort"
OVERFLOW = "overflow beside detailed rows"
TOOL_SORT_EGRESS = "anthropic-api"
TOOL_SORT_CLASSES = frozenset({"missing", "added", "changed"})
TOOL_MEMBER_RE = re.compile(r"/tools/(?:0|[1-9][0-9]*)/.+")
CLAUDE_FAMILY = "claude"
DRIVER_SUFFIX = ".sh"


def _egress(lane_label: str) -> str:
    return lane_label.split("->", 1)[1] if "->" in lane_label else ""


def _sorted_client(record: Record, tool_sort_lanes: FrozenSet[str]) -> bool:
    lane, _ = compare.cell_model(record.id)
    driver = record.id.split(".", 1)[0] + DRIVER_SUFFIX
    try:
        return lane in tool_sort_lanes and lane_verdict.family(driver) != CLAUDE_FAMILY
    except lane_verdict.UnmappedDriver:
        return False


def _is_tool_sort(record: Record, f: FindingRecord, tool_sort_lanes: FrozenSet[str]) -> bool:
    return (f.leg == "request" and f.path_class in TOOL_SORT_CLASSES and f.path is not None
            and TOOL_MEMBER_RE.fullmatch(f.path) is not None and _egress(f.lane) == TOOL_SORT_EGRESS
            and _sorted_client(record, tool_sort_lanes))


def _is_overflow_beside_rows(record: Record, f: FindingRecord) -> bool:
    if f.leg != classify.LEG_UNKNOWN:
        return False
    return any(g.leg != classify.LEG_UNKNOWN and (g.lane, g.path_class) == (f.lane, f.path_class)
               for g in record.findings)


def classifier(tool_sort_lanes: FrozenSet[str]) -> compare.Apart:
    def apart(record: Record, f: FindingRecord) -> Optional[str]:
        if _is_tool_sort(record, f, tool_sort_lanes):
            return TOOL_SORT
        if _is_overflow_beside_rows(record, f):
            return OVERFLOW
        return None

    return apart
