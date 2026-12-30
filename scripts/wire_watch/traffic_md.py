"""Render what a run's evidence says about requests and attempts.

Stdlib only. Pure: each function takes classify.CellResults and returns
mdtext lines for report.md. Shown only: nothing here enters an outcome,
coverage, the run status, cells.jsonl or a comparison. Provider kinds,
provider names and model names are container-sourced and go through
mdtext.esc; `texts` gives them raw for the scrub check.

Public API
  counts_section(results)        `## Counts shown only`: one row per traffic
                                 count, always present, in its fixed order,
                                 over the cells whose session was not stopped
                                 and whose evidence can be read
  failed_attempts_section(results)
                                 `## Failed attempts`: one row per cell with
                                 an upstream answer that had an error status,
                                 a stopped cell with readable evidence included
  refused_replies_section(results)
                                 `## Refused replies`: one row per cell and
                                 reason, for a reply routectl refused, whether
                                 or not another target then answered
  answered_anyway_detail(result) the part of a refused cell's detail that says
                                 its session was answered, and by which target
  translated_detail(result)      the part of a PASS cell's detail that says
                                 what PASS does not prove
  texts(traffic)                 the container text the first two sections show
"""

from __future__ import annotations

import os
import sys
from typing import List, Optional, Sequence, Tuple

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import ledger  # noqa: E402
from classify import CellResult, Requests  # noqa: E402
from evidence import RefusedReply  # noqa: E402
from ledger import CellState, Outcome  # noqa: E402
from mdtext import Md, cat, esc, join, lit, num  # noqa: E402
from traffic import OBSERVATION_COUNTS, TOTALS_COUNTS, Target, Traffic  # noqa: E402

NONE_SHOWN = "-"
NOT_LINKED = "the evidence does not link a failed attempt to its request"
COUNTS_HEADING = "Counts shown only"
COUNTS_HEADINGS = ("Count", "What it counts", "Total", "Cells above zero", "Lanes of those cells")
COUNTS_INTRO = (
    "Counts from each cell's usage snapshot that decide nothing: no outcome, coverage or run status changes with them",
    "missing_terminals counts every attempt of a request, so it can include an attempt that a fallback recovered",
    "The counts from wire_losses down include token-count requests; those above do not",
)
FAILED_HEADING = "Failed attempts"
FAILED_HEADINGS = ("Cell", "Outcome", "Failed attempts", "Every request answered", "Answered by", "Field repairs")
FAILED_INTRO = (
    "Upstream answers with an error status, per cell. Shown only: no outcome or coverage changes with them",
    "The evidence holds the kind of the provider that failed, not its name, and not what routectl did next: a retry, "
    "another target or a repair of the request. The last column counts the field repairs of the whole cell",
    "A failure without an HTTP status (a connection that failed or was cut, a timeout) leaves no row here, so a cell "
    "that is not listed can still have had one",
    "A token-count request can leave a failed attempt here, but it is not among the requests counted as answered or "
    "failed",
    "A cell whose evidence cannot be read is not listed",
)
REFUSED_HEADING = "Refused replies"
REFUSED_HEADINGS = ("Cell", "Outcome", "Why routectl refused the reply", "Replies")
REFUSED_INTRO = (
    "Provider replies routectl could not accept, per cell and reason: the member at fault and what is wrong with it, "
    "never a value of the reply. Shown only: no outcome or coverage changes with them",
    "A refusal is listed whether or not another target then answered the request",
    "A cell whose evidence does not say is not listed",
)
# Past every escaped form of a reason the evidence writer lets through, so the
# end of the text, which says what is wrong, is never cut.
REFUSED_REASON_CAP = 4 * 256
TRANSLATED_PASS = "checked on a translated route, where PASS does not prove that the content is right"


def _row(cells: Sequence[Md]) -> Md:
    return cat(lit("| "), join(cells, lit(" | ")), lit(" |"))


def _table(headings: Sequence[str], rows: Sequence[Md]) -> List[Md]:
    return [_row([lit(h) for h in headings]), _row([lit("---")] * len(headings)), *rows, lit("")]


def _intro(heading: str, sentences: Sequence[str]) -> List[Md]:
    return [lit("## " + heading), lit(""), *[lit(s) for s in sentences], lit("")]


# --- counts -----------------------------------------------------------------

def _count_row(name: str, meaning: str, counted: Sequence[Tuple[CellResult, Traffic]]) -> Md:
    above = [(r.entry.spec.lane, n) for r, traffic in counted if (n := traffic.count(name)) > 0]
    lanes = [esc(lane) for lane in dict.fromkeys(lane for lane, _ in above)]
    return _row([lit(name), lit(meaning), num(sum(n for _, n in above)), num(len(above)),
                 join(lanes) if lanes else lit(NONE_SHOWN)])


def _left_out_kind(result: CellResult) -> str:
    entry = result.entry
    if ledger.bound_stopped(entry) and ledger.ran(entry):
        return "stopped"
    if ledger.ran(entry) or entry.state is CellState.RUNNING:
        return "no readable evidence"
    return "not run"


def _left_out(results: Sequence[CellResult]) -> List[Md]:
    """The cells no count includes. A cell that did not run is only counted:
    a run can leave out whole lanes, and the Cells table lists each one."""
    out = [(_left_out_kind(r), r.entry.spec.id) for r in results if r.traffic is None]
    lines = []
    for kind in ("stopped", "no readable evidence"):
        ids = [esc(cell) for k, cell in out if k == kind]
        lines.append(cat(lit(f"Left out, {kind}: "), num(len(ids)), *([lit(" ("), join(ids), lit(")")] if ids else [])))
    return lines + [cat(lit("Left out, not run: "), num(sum(1 for kind, _ in out if kind == "not run"))), lit("")]


def counts_section(results: Sequence[CellResult]) -> List[Md]:
    counted = [(r, r.traffic) for r in results if r.traffic is not None]
    rows = [_count_row(name, meaning, counted) for name, meaning in TOTALS_COUNTS + OBSERVATION_COUNTS]
    return _intro(COUNTS_HEADING, COUNTS_INTRO) + _left_out(results) + _table(COUNTS_HEADINGS, rows)


# --- attempts ---------------------------------------------------------------

def _target(target: Target) -> Md:
    if target.provider is None and target.model is None:
        name = lit("target not recorded")
    else:
        name = cat(lit("provider "), esc(target.provider or NONE_SHOWN), lit(" model "),
                   esc(target.model or NONE_SHOWN))
    return cat(name, lit(" ("), num(target.answered), lit(")"))


def _targets(traffic: Traffic) -> Md:
    return join([_target(t) for t in traffic.answered_by]) if traffic.answered_by else lit(NONE_SHOWN)


def _all_answered(requests: Requests) -> bool:
    return requests.ok > 0 and not (requests.errors or requests.disconnected or requests.cancelled
                                    or requests.not_sent)


def _answered(requests: Requests) -> Md:
    if _all_answered(requests):
        return cat(lit("yes: "), num(requests.ok), lit(" answered, 0 ended in an error"))
    ended = [cat(num(requests.ok), lit(" answered")),
             cat(num(sum(n for _, n in requests.errors)), lit(" ended in an error"))]
    ended += [cat(num(n), lit(what)) for n, what in ((requests.disconnected, " ended when the client disconnected"),
                                                     (requests.cancelled, " cancelled"),
                                                     (requests.not_sent, " not sent to a provider")) if n]
    return cat(lit("no: "), join(ended), lit("; " + NOT_LINKED))


def _evidence(result: CellResult) -> Tuple[Optional[Requests], Optional[Traffic]]:
    kept = result.uncounted
    if result.traffic is None and kept is not None:
        return kept.requests, kept.traffic
    return result.requests, result.traffic


def _failed_row(result: CellResult, requests: Requests, traffic: Traffic) -> Md:
    failures = [cat(num(f.status), lit(" "), esc(f.provider_kind), lit(" x "), num(f.count)) for f in traffic.failures]
    outcome = lit(result.outcome.value)
    if result.reason is not None:
        outcome = cat(outcome, lit("("), esc(result.reason), lit(")"))
    return _row([esc(result.entry.spec.id), outcome, join(failures), _answered(requests), _targets(traffic),
                 num(traffic.count("field_repairs"))])


def failed_attempts_section(results: Sequence[CellResult]) -> List[Md]:
    rows = []
    for result in results:
        requests, traffic = _evidence(result)
        if requests is not None and traffic is not None and traffic.failures:
            rows.append(_failed_row(result, requests, traffic))
    return _intro(FAILED_HEADING, FAILED_INTRO) + (_table(FAILED_HEADINGS, rows) if rows else [lit("- none"), lit("")])


# --- refused replies ---------------------------------------------------------

def _refused_row(result: CellResult, refused: RefusedReply) -> Md:
    reason = lit("further reasons, not listed") if refused.reason is None else esc(refused.reason, REFUSED_REASON_CAP)
    return _row([esc(result.entry.spec.id), lit(result.outcome.value), reason, num(refused.count)])


def refused_replies_section(results: Sequence[CellResult]) -> List[Md]:
    rows = [_refused_row(r, refused) for r in results for refused in r.refused_replies or ()]
    lines = _intro(REFUSED_HEADING, REFUSED_INTRO)
    return lines + (_table(REFUSED_HEADINGS, rows) if rows else [lit("- none"), lit("")])


# --- cell details -----------------------------------------------------------

def answered_anyway_detail(result: CellResult) -> List[Md]:
    requests, traffic = result.requests, result.traffic
    if result.refused_by is None or requests is None or traffic is None or requests.ok == 0:
        return []
    if _all_answered(requests):
        return [cat(lit("the session was answered anyway, by "), _targets(traffic))]
    return [cat(lit("some requests were answered, by "), _targets(traffic),
                lit("; " + NOT_LINKED + ", so whether the refused one was answered is not known"))]


def translated_detail(result: CellResult) -> List[Md]:
    return [lit(TRANSLATED_PASS)] if result.outcome is Outcome.PASS and result.translated else []


def texts(traffic: Optional[Traffic]) -> List[str]:
    if traffic is None:
        return []
    names = [name for t in traffic.answered_by for name in (t.provider, t.model) if name]
    return names + [f.provider_kind for f in traffic.failures]
