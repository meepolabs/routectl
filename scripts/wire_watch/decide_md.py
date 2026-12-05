"""Render the report sections an operator decides a release from.

Stdlib only. Pure: each function takes computed values (lane_verdict
output) and returns mdtext lines for report.md; nothing here reads a file
or decides a verdict. Container-sourced text (lane labels, cell ids) goes
through mdtext.esc; constants through lit.

Public API
  lane_verdict_section(verdicts)   `## Lane verdict`; verdicts None means
                                   the planned matrix was unavailable
  UNAVAILABLE
"""

from __future__ import annotations

import os
import sys
from typing import List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from lane_verdict import LaneVerdict, Verdicts  # noqa: E402
from mdtext import Md, cat, esc, join, lit, num  # noqa: E402

UNAVAILABLE = "Unavailable: the planned matrix could not be expanded, so no lane has a verdict"
VERDICT_HEADINGS = ("Lane", "Verdict", "Covered", "Outcomes", "New findings")


def _row(cells: Sequence[Md]) -> Md:
    return cat(lit("| "), join(cells, lit(" | ")), lit(" |"))


def _verdict_row(v: LaneVerdict) -> Md:
    outcomes = join([cat(lit(o), lit(" "), num(n)) for o, n in v.outcomes])
    covered = cat(num(v.covered), lit(" of "), num(v.planned))
    return _row([esc(v.lane), lit(v.state.value), covered, outcomes, num(v.new_findings)])


def _outside(ids: Sequence[str]) -> List[Md]:
    if not ids:
        return []
    return [cat(lit("Cells outside the planned matrix (never coverage): "), num(len(ids))), lit(""),
            *[cat(lit("- "), esc(i)) for i in ids], lit("")]


def lane_verdict_section(verdicts: Optional[Verdicts]) -> List[Md]:
    lines = [lit("## Lane verdict"), lit("")]
    if verdicts is None:
        return lines + [lit(UNAVAILABLE), lit("")]
    lines += [
        lit("Rows are every cell the on-disk matrix plans for the lane; only PASS or FINDING covers a row"),
        lit("clean: every row covered, no new finding; new-findings: every row covered, some finding new; "
            "partial: some rows covered; not-tested: none"),
        lit("Run health (COMPLETE / INCOMPLETE) is separate from these verdicts"),
        lit(""),
        _row([lit(h) for h in VERDICT_HEADINGS]),
        _row([lit("---")] * len(VERDICT_HEADINGS)),
    ]
    lines += [_verdict_row(v) for v in verdicts.lanes]
    return lines + [lit("")] + _outside(verdicts.outside)
