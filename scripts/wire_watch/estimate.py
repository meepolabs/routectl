"""The plan run.py --plan prints: the recorded inputs, cells per lane, and
an estimate of use.

Stdlib only. Nothing here starts a cell or writes a file. render() takes
the ledger run.py's plan() built, and optionally an earlier run's ledger
(--estimate-from, schema 1, 2 or 3), and returns plain text for an operator
to read before a run starts.

Before the cell counts it prints what the run would record: the image,
the harness pins with their as_of, the compiled-vs-harness line per
client (harness_summary), "models refreshed: N of M lanes" and one
sources row per lane, NOT REFRESHED on a lane that is not refreshed
(sources_summary). The report renders the same values from the same two
modules; this text is plain, not markdown. After the cell totals it prints
the cell time limit the run would record ("Cell time limit: N s").

The estimate, per lane: the earlier run's per-cell average (lane_use, over
its cells that exited with usage) times the cells this plan holds for the
lane, rounded half up, for requests and each token field; estimated
billed tokens are the estimated input + output + cache read. Every planned
cell counts, including those preflight already marks NOT_RUN, so the
estimate errs high, never low. A lane the earlier run did not plan, or on
which no cell exited with usage, has no estimate. A request count the
earlier run did not record (schema 1) is unknown, never 0.

Paid lanes (rows in paid_lanes.tsv) also show their admission (required
or opt-in), their --token-budget and, with an estimate, the dollars
paid_lanes.dollars gives for the estimated input, output and cache-read
tokens (unavailable when a used dimension has no price), and a warning
when the estimated billed tokens exceed the budget. A free lane shows no budget and no dollar figure.

Each lane with cells the plan already marks NOT_RUN prints one line per
reason and detail, "not run: N <reason> (<detail>)", reasons in
ledger.NotRunReason order and details sorted within a reason, so a missing
key, a hold and a not-opted-in paid lane read here as in the report.

Public API
  EstimateSourceError          the --estimate-from file is unreadable or
                               refused
  load_source(path)            RunLedger from an earlier run.json
  round_half_up(value)         the nearest integer, .5 rounding up
  render(plan, source, paid, budgets)
                               the plan text, ending in a newline
"""

from __future__ import annotations

import math
import os
import sys
from collections import Counter
from fractions import Fraction
from typing import Dict, List, Mapping, Optional, Tuple

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import harness_summary  # noqa: E402
import ledger  # noqa: E402
import paid_lanes  # noqa: E402
import sources_summary  # noqa: E402
from lane_use import LaneUse, use_by_lane  # noqa: E402
from ledger import CellState, NotRunReason, RunInputs, RunLedger  # noqa: E402
from paid_lanes import PaidLane  # noqa: E402

DOLLAR_PLACES = 4
UNKNOWN = "unknown"
# (lane_use field, label) in print order.
ESTIMATE_FIELDS: Tuple[Tuple[str, str], ...] = (
    ("requests", "requests"),
    ("input_tokens", "input"),
    ("output_tokens", "output"),
    ("reasoning_tokens", "reasoning"),
    ("cache_read_billed", "cache read"),
)
BILLED_FIELDS = ("input_tokens", "output_tokens", "cache_read_billed")
REASON_ORDER = {reason.value: i for i, reason in enumerate(NotRunReason)}
# (reason, detail or None, cells) for one lane, in print order. The ledger
# gives every NOT_RUN cell a reason.
NotRunGroups = List[Tuple[Optional[str], Optional[str], int]]


class EstimateSourceError(Exception):
    pass


def load_source(path: str) -> RunLedger:
    try:
        return ledger.load(path)
    except ledger.LedgerError as exc:
        raise EstimateSourceError(f"--estimate-from {path!r} is refused: {exc}") from None
    except UnicodeDecodeError:
        raise EstimateSourceError(f"--estimate-from {path!r} is not UTF-8 text") from None
    except OSError as exc:
        raise EstimateSourceError(f"--estimate-from {path!r} cannot be read: {exc.strerror}") from None


def round_half_up(value: Fraction) -> int:
    return math.floor(value + Fraction(1, 2))


def _estimate(source: LaneUse, planned: int) -> Mapping[str, Optional[int]]:
    """{field: estimated count, or None when the source cannot say}, plus
    billed_tokens. Only called for a lane with a cell with usage, so every
    token average is known; requests may not be."""
    out: Dict[str, Optional[int]] = {}
    for name, _ in ESTIMATE_FIELDS:
        average = source.per_cell(name)
        out[name] = None if average is None else round_half_up(average * planned)
    out["billed_tokens"] = sum(out[name] or 0 for name in BILLED_FIELDS)
    return out


def _count(value: Optional[int]) -> str:
    return UNKNOWN if value is None else str(value)


def _estimate_line(estimated: Mapping[str, Optional[int]]) -> str:
    parts = [f"{label} {_count(estimated[name])}" for name, label in ESTIMATE_FIELDS]
    parts.append(f"billed {estimated['billed_tokens']}")
    return "  estimate: " + ", ".join(parts)


def _dollars_text(estimated: Mapping[str, Optional[int]], row: PaidLane) -> str:
    value = paid_lanes.dollars(
        estimated["input_tokens"] or 0, estimated["output_tokens"] or 0, estimated["cache_read_billed"] or 0, row
    )
    return "unavailable" if value is None else f"{value:.{DOLLAR_PLACES}f}"


def _paid_lines(lane: str, estimated: Optional[Mapping[str, Optional[int]]], row: PaidLane,
                budgets: Mapping[str, int]) -> List[str]:
    budget = budgets.get(lane)
    budget_text = "none" if budget is None else f"{budget} billed tokens"
    paid = f"  paid: admission {row.admission}, budget {budget_text}"
    if estimated is None:
        return [paid]
    lines = [f"{paid}, estimated dollars (USD) {_dollars_text(estimated, row)}"]
    billed = estimated["billed_tokens"]
    if budget is not None and billed is not None and billed > budget:
        lines.append(
            f"  WARNING: estimated billed tokens {billed} exceed the budget {budget}; "
            "the lane stops launching once its use reaches the budget"
        )
    return lines


def _no_estimate_line(lane: str, source: Mapping[str, LaneUse]) -> str:
    if lane not in source:
        return "  no estimate: the earlier run planned no cell on this lane"
    return "  no estimate: no cell of this lane exited with usage in the earlier run"


def _not_run_line(reason: Optional[str], detail: Optional[str], cells: int) -> str:
    suffix = "" if detail is None else f" ({detail})"
    return f"  not run: {cells} {reason}{suffix}"


def _lane_lines(lane: str, planned: int, to_launch: int, not_run: NotRunGroups,
                source: Optional[Mapping[str, LaneUse]], paid: Mapping[str, PaidLane],
                budgets: Mapping[str, int]) -> List[str]:
    noun = "cell" if planned == 1 else "cells"
    kind = " (paid)" if lane in paid else ""
    lines = [f"lane {lane}{kind}: {planned} {noun} planned, {to_launch} to launch"]
    lines += [_not_run_line(reason, detail, cells) for reason, detail, cells in not_run]
    estimated = None
    if source is not None:
        use = source.get(lane)
        if use is not None and use.with_usage:
            estimated = _estimate(use, planned)
            lines.append(_estimate_line(estimated))
        else:
            lines.append(_no_estimate_line(lane, source))
    row = paid.get(lane)
    if row is not None:
        lines += _paid_lines(lane, estimated, row, budgets)
    return lines


def _lane_counts(plan: RunLedger) -> Mapping[str, Tuple[int, int]]:
    """{lane: (cells planned, cells still PENDING)}, sorted by lane."""
    counts = {}
    for entry in plan.entries:
        planned, pending = counts.get(entry.spec.lane, (0, 0))
        counts[entry.spec.lane] = (planned + 1, pending + (entry.state is CellState.PENDING))
    return dict(sorted(counts.items()))


def _not_run_groups(plan: RunLedger) -> Mapping[str, NotRunGroups]:
    """{lane: its NOT_RUN cells counted per (reason, detail)}, only lanes
    with at least one."""
    counts: Dict[str, Counter[Tuple[Optional[str], Optional[str]]]] = {}
    for entry in plan.entries:
        if entry.state is CellState.NOT_RUN:
            counts.setdefault(entry.spec.lane, Counter())[(entry.reason, entry.detail)] += 1
    return {
        lane: [(reason, detail, n) for (reason, detail), n in sorted(found.items(), key=_group_order)]
        for lane, found in counts.items()
    }


def _group_order(item: Tuple[Tuple[Optional[str], Optional[str]], int]) -> Tuple[int, str]:
    (reason, detail), _ = item
    return REASON_ORDER.get(reason or "", len(REASON_ORDER)), detail or ""


def _header(plan: RunLedger, counts: Mapping[str, Tuple[int, int]], source: Optional[RunLedger]) -> List[str]:
    to_launch = sum(pending for _, pending in counts.values())
    lines = [f"Plan: {len(plan.entries)} cells planned, {to_launch} to launch, on {len(counts)} lanes"]
    if plan.cell_timeout_s is not None:
        lines.append(f"Cell time limit: {plan.cell_timeout_s} s")
    if source is None:
        lines.append("No estimate: pass --estimate-from <run.json> of an earlier run")
    else:
        lines.append(
            f"Estimate from an earlier run (schema {source.schema_version}): its per-cell average over "
            "cells that exited with usage, times the cells planned here, rounded half up"
        )
        if source.schema_version < 2:
            lines.append("That run did not record requests: request estimates are unknown")
    return lines


def _names(nicknames: Tuple[str, ...]) -> str:
    return ", ".join(nicknames) if nicknames else "-"


def _sources_line(lane: sources_summary.LaneSources) -> str:
    state = lane.state if lane.refreshed else f"{lane.state} {sources_summary.NOT_REFRESHED}"
    return (f"sources {lane.lane}: {state}; as of {lane.as_of}; {lane.source}; window {lane.window}; "
            f"primary {_names(lane.primaries)}; extras {_names(lane.extras)}; listed {lane.listed}")


def _inputs_lines(inputs: RunInputs) -> List[str]:
    """The image, harness pins, compiled-vs-harness lines and per-lane model
    sources the run would record, as the report shows them."""
    harness = inputs.harness
    pins = ", ".join(f"{label} {value}" for label, value in harness_summary.pins(harness))
    lines = [f"Image: {inputs.image}", f"Harness pins (as of {harness.as_of}): {pins}"]
    lines += [f"routectl presents {p.label} {p.compiled} / harness {p.harness} ({p.gap})"
              for p in harness_summary.presents(inputs.compiled_clients, harness)]
    summary = sources_summary.summarize(inputs.models, inputs.model_sources)
    lines += ["", sources_summary.refreshed_line(summary)]
    return lines + [_sources_line(lane) for lane in summary.lanes] + [""]


def render(plan: RunLedger, source: Optional[RunLedger], paid: Mapping[str, PaidLane],
           budgets: Mapping[str, int]) -> str:
    counts = _lane_counts(plan)
    not_run = _not_run_groups(plan)
    source_use = None if source is None else use_by_lane(source)
    lines = _inputs_lines(plan.inputs) + _header(plan, counts, source)
    for lane, (planned, pending) in counts.items():
        lines.append("")
        lines += _lane_lines(lane, planned, pending, not_run.get(lane, []), source_use, paid, budgets)
    return "\n".join(lines) + "\n"
