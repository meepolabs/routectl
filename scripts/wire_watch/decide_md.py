"""Render the report sections an operator decides a release from.

Stdlib only. Pure: each function takes computed values (lane_verdict
output) and returns mdtext lines for report.md; nothing here reads a file
or decides a verdict. Container-sourced text (lane labels, cell ids) goes
through mdtext.esc; constants through lit. Harness versions, the Hermes
commit, presented client versions, the run commit and the date render as
code spans through mdtext.code, which accepts only ledger VERSION_RE /
COMMIT_RE values (and DATE_RE for the date).

The harness x lane table shows, per (family, lane) row: the family's
harness pin (Hermes with its commit), the client version routectl
presents upstream for that family (compiled_clients; Claude and Codex
only, else `-`), the lane, its verdict, covered N of M, the run commit
and the date the report was generated.

Public API
  lane_verdict_section(verdicts)   `## Lane verdict`; verdicts None means
                                   the planned matrix was unavailable
  harness_lane_section(rows, inputs, identity, generated)
                                   `## Tested harness x lane`; rows None, or
                                   no harness, compiled clients or identity,
                                   renders the section as unavailable
  UNAVAILABLE, HARNESS_UNAVAILABLE, DATE_RE
"""

from __future__ import annotations

import os
import sys
import re
from typing import List, Optional, Sequence

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from lane_verdict import HarnessLaneRow, LaneVerdict, Verdicts  # noqa: E402
from ledger import COMMIT_RE, VERSION_RE, CompiledClients, HarnessPins, RunIdentity, RunInputs  # noqa: E402
from mdtext import Md, cat, code, esc, join, lit, num  # noqa: E402

UNAVAILABLE = "Unavailable: the planned matrix could not be expanded, so no lane has a verdict"
HARNESS_UNAVAILABLE = ("Unavailable: the planned matrix or the run's recorded harness versions and "
                       "identity are missing, so no harness has a row")
VERDICT_HEADINGS = ("Lane", "Verdict", "Covered", "Outcomes", "New findings")
HARNESS_HEADINGS = ("Harness", "Version", "Presented client", "Lane", "Verdict", "Covered", "Commit", "Date")
DATE_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
# The generated stamp is `YYYY-MM-DDTHH:MM:SSZ`; the table shows its date.
DATE_CHARS = 10
PRESENTED_FAMILIES = ("claude", "codex")
NONE_SHOWN = "-"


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


def _version(family: str, harness: HarnessPins) -> Md:
    pin = code(getattr(harness, family), VERSION_RE)
    if family != "hermes":
        return pin
    return cat(pin, lit(" (commit "), code(harness.hermes_commit, COMMIT_RE), lit(")"))


def _presented(family: str, compiled: CompiledClients) -> Md:
    if family not in PRESENTED_FAMILIES:
        return lit(NONE_SHOWN)
    return code(getattr(compiled, family), VERSION_RE)


def _harness_row(row: HarnessLaneRow, harness: HarnessPins, compiled: CompiledClients,
                 commit: Md, date: Md) -> Md:
    v = row.verdict
    covered = cat(num(v.covered), lit(" of "), num(v.planned))
    return _row([lit(row.family), _version(row.family, harness), _presented(row.family, compiled),
                 esc(v.lane), lit(v.state.value), covered, commit, date])


def harness_lane_section(rows: Optional[Sequence[HarnessLaneRow]], inputs: Optional[RunInputs],
                         identity: Optional[RunIdentity], generated: str) -> List[Md]:
    lines = [lit("## Tested harness x lane"), lit("")]
    harness = None if inputs is None else inputs.harness
    compiled = None if inputs is None else inputs.compiled_clients
    if rows is None or harness is None or compiled is None or identity is None:
        return lines + [lit(HARNESS_UNAVAILABLE), lit("")]
    lines += [
        lit("Each row is the lane verdict over the planned cells of that harness's drivers on the lane"),
        lit("Version is the harness pin the capture image built; presented client is the version "
            "routectl presents upstream for that harness"),
        lit(""),
        _row([lit(h) for h in HARNESS_HEADINGS]),
        _row([lit("---")] * len(HARNESS_HEADINGS)),
    ]
    commit = code(identity.commit, COMMIT_RE)
    date = code(generated[:DATE_CHARS], DATE_RE)
    lines += [_harness_row(row, harness, compiled, commit, date) for row in rows]
    return lines + [lit("")]
