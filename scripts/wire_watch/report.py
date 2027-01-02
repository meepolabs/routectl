#!/usr/bin/env python3
"""Turn a wire-watch run into report.md, cells.jsonl and a run.json copy.

Stdlib only. Reads the run dir run.py wrote -- <report-dir>/run.json
(through ledger) and each cell's <report-dir>/cells/<cell-id>/ (evidence,
landed fixture legs) -- gives every cell exactly one final outcome
(classify.py), and publishes a new dated directory
<report-dir>/report-<UTC stamp>/ holding:

  report.md       header COMPLETE or INCOMPLETE with every reason, and
                  the commit, binary sha256, seat label, cell time
                  limit (run.json cell_timeout_s), image, harness
                  pins (with their as_of) and the compiled-vs-harness
                  client lines the run recorded (harness_summary), and
                  the baseline by stamp and commit, and what an older
                  run.json of either cannot say (left_out); then what changed
                  against the baseline and one row per new finding
                  (compare, rendered by decide_md); the per-lane
                  verdict; per lane, how many PASS or FINDING cells had
                  a non-zero rig exit (the capture rig refused the
                  fixture, so the case's wire shape was not verified;
                  shown only); the harness x lane table with exact
                  versions, commit and date (lane_verdict); the
                  standing findings; the findings set apart
                  (set_apart: kept in the cell's outcome, never new);
                  the findings kept from stopped or refused sessions
                  (classify uncounted: shown, never coverage or new);
                  the failed attempts and who answered, why routectl refused
                  a reply, and the counts that decide nothing (traffic_md);
                  the per-lane model sources table and "models refreshed:
                  N of M lanes" (sources_summary); the use per lane
                  (lane_use; paid lanes from the root's paid_lanes.tsv
                  add budget, billed use, overshoot and dollars); one row
                  per cell with its outcome, tokens and which of the four
                  wire legs were captured
  cells.jsonl     one record per cell (cells_record): the header says
                  whether the report is COMPLETE, whether the run's cell
                  ids differ from the planned matrix (`partial`, also
                  true when the matrix does not expand) and the sha256 of
                  the run.json copy; then each cell's outcome, reason,
                  driver exit, findings, markers and learned verdicts
  run.json        the exact bytes read from <report-dir>/run.json, read
                  once: the ledger, the copy and the header digest all
                  come from those bytes. A run.json that cannot be
                  read, or that the ledger refuses (malformed, schema 1,
                  a null identity, image or cell_timeout_s), publishes
                  report.md alone

cells/<cell-id>.runner.log is never opened: it is the runner's raw
output and may hold the cell's key. Only the ledger and the files under
cells/<cell-id>/ are read.

Every container-sourced string reaches report.md through mdtext.esc, and
mdtext.lines_text refuses a line that did not come from mdtext, so the
document has one canonical shape. cells.jsonl values are the raw
strings, JSON-escaped; a reader that renders them as Markdown must pass
them through mdtext.esc itself.

Only a schema 2 or 3 run.json with an identity, an image and a cell_timeout_s
is rendered: a schema 1 file, or one whose identity, image or
cell_timeout_s is null, is refused like an
unreadable one, and so is one that is not ASCII (the ledger writer
emits only ASCII, and the copy is staged byte for byte). Everything the header and sources table show comes from
run.json `inputs`; only the cells.tsv and models.tsv digests are checked
against disk. The compiled-vs-harness gap is shown, never part of the
status. The run is COMPLETE only when run.json, cells.tsv and
paid_lanes.tsv load, run.json was expanded from the cells.tsv and
models.tsv on disk, the planned matrix expands (lane_verdict.denominator
over the on-disk cells.tsv, models.tsv, lane configs and cases), every
planned cell the run's --only globs did not leave out has a record in
run.json (left_out; each one without is named, except under a table that
changed, which is the one reason then, and in a run.json from before the
globs were recorded), run.json
records no run_stop (shown as the reason), and no cell is INCOMPLETE,
TIMEOUT, CAP_REACHED, INTERRUPTED or non-terminal. FAILED and NOT_RUN
cells (NOT_RUN(token-budget) included) do not make a run incomplete, and
neither does a FINDING whose driver failed, whose wire check did not finish,
whose reply was cut off or in which no request was answered; they leave
their row uncovered in the lane verdict (classify.covers), which is never run
health: the run's status says whether Wire Watch itself worked, and a COMPLETE
run can hold a not-tested lane. When the planned matrix does not expand the
verdict section says so and shows no lane.

--baseline names a kept report dir (a published dir plus the triage
step's triage.md) and is loaded by baseline.load before anything is
classified or staged; a refused one exits 2 naming its token and nothing
is published. An accepted one is compared cell by cell
(compare.diff_inputs, compare.compare_cells), and the lane verdict and
harness x lane rows both count each cell's new, standing and set-apart
findings from that one comparison. Without --baseline every finding that is not
set apart is new. No block or pass is computed.

Every driver a cells.tsv row or a run.json entry names must belong to a
harness family (lane_verdict.family); one that does not is refused with
exit 2 and nothing is published, so no harness drops out of the table.

The report is staged under a temp name and checked with
scripts/scrub-fixture.sh --check, together with a scratch copy of every
container-sourced string it shows, and of the text a refused run.json is
refused with, in raw form (escaping can split a key-shaped string past the
check's patterns); the scratch copy is removed
and only a clean check renames the report into place, so a reader never
sees a half-made report or one carrying a key-shaped string.

Usage
  report.py --report-dir R [--key-dir K] [--root REPO] [--baseline DIR]
    --key-dir lets a Bedrock 403 be told apart as an expired short-term
    key (refusal.py); without it a Bedrock 403 is NOT_RUN(model-access).
    A --key-dir the key reader would refuse (matrix.key_dir_problem) is a
    usage error.

A refused input is logged by a fixed word (a reason token or an error class).
A driver with no harness family is logged by its name, a refused --key-dir
with its reason.

Exit: 0 COMPLETE, 1 INCOMPLETE (report published), 2 usage, a driver
with no harness family, a refused baseline or runs that cannot be
compared (nothing published), 3 the report could not be published
(stdout then carries nothing).
"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import subprocess
import sys
import tempfile
from collections import Counter
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Dict, List, Mapping, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import baseline as baseline_mod  # noqa: E402
import cells_record  # noqa: E402
import classify  # noqa: E402
import compare  # noqa: E402
import decide_md  # noqa: E402
import harness_summary  # noqa: E402
import lane_use  # noqa: E402
import lane_verdict  # noqa: E402
import left_out  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
import mdtext  # noqa: E402
import paid_lanes  # noqa: E402
import refusal  # noqa: E402
import set_apart  # noqa: E402
import sources_summary  # noqa: E402
import traffic_md  # noqa: E402
from classify import CellResult, Context  # noqa: E402
from lane_use import LaneUse  # noqa: E402
from lane_verdict import FindingCounts, Verdicts  # noqa: E402
from ledger import CellSpec, Outcome, RunIdentity, RunInputs, RunLedger  # noqa: E402
from paid_lanes import PaidLane  # noqa: E402
from mdtext import Md, cat, esc, join, lit, num  # noqa: E402

LOG = logging.getLogger("wire_watch.report")

RUN_JSON = "run.json"
PAID_LANES_TSV = os.path.basename(paid_lanes.DEFAULT_PATH)
# The per-cell directory run.py gives each cell: <run-dir>/cells/<cell-id>.
CELLS_DIR = "cells"
REPORT_MD = "report.md"
CELLS_JSONL = "cells.jsonl"
RAW_TEXTS = ".container-texts.jsonl"
RULES_TSV = cells_record.RULES_TSV
SCRUB = os.path.join(HERE, "..", "scrub-fixture.sh")
SCRUB_TIMEOUT_SECONDS = 60
REPORT_PREFIX = "report-"
EXCERPT_CAP = 160
INCOMPLETE_OUTCOMES = frozenset({Outcome.INCOMPLETE, Outcome.TIMEOUT, Outcome.CAP_REACHED, Outcome.INTERRUPTED})
LEG_NAMES = ("client request", "upstream request", "upstream response", "client response")
DEFAULT_SEAT = "default"
DOLLAR_PLACES = 4
EXIT_COMPLETE, EXIT_INCOMPLETE, EXIT_USAGE, EXIT_PUBLISH = 0, 1, 2, 3


@dataclass(frozen=True)
class Run:
    led: Optional[RunLedger]
    rows: Tuple[matrix.CellRow, ...]
    problems: Tuple[Md, ...]
    # None when paid_lanes.tsv did not load: which lanes are paid is unknown.
    paid: Optional[Mapping[str, PaidLane]] = None
    # The planned matrix; None when it could not be expanded.
    planned: Optional[Tuple[CellSpec, ...]] = None
    # The run.json bytes as read, ASCII-decoded; None when unreadable.
    run_json: Optional[str] = None
    # Refusal texts shown among `problems` that can quote the refused file,
    # unescaped.
    quoted: Tuple[str, ...] = ()


# --- inputs ----------------------------------------------------------------

def _unrenderable(led: RunLedger) -> Optional[Md]:
    if led.schema_version < 2:
        return cat(lit("`run.json` refused: schema "), num(led.schema_version),
                   lit(" records no identity (commit, binary sha256)"))
    if led.identity is None:
        return lit("`run.json` refused: identity is null, so nothing records which binary ran")
    if led.inputs.image is None:
        return lit("`run.json` refused: image is null, so nothing records which capture image ran")
    if led.cell_timeout_s is None:
        return lit("`run.json` refused: `cell_timeout_s` is null, so nothing records the cell time limit")
    return None


def _read_run_json(run_dir: str, problems: List[Md]) -> Optional[str]:
    try:
        with open(os.path.join(run_dir, RUN_JSON), "rb") as handle:
            return handle.read().decode("ascii")
    except (OSError, UnicodeDecodeError) as exc:
        problems.append(cat(lit("`run.json` unreadable: "), esc(exc.__class__.__name__)))
        return None


def _load_ledger(text: Optional[str], problems: List[Md], quoted: List[str]) -> Optional[RunLedger]:
    if text is None:
        return None
    try:
        led = ledger.RunLedger.from_json(text)
    except ledger.LedgerError as exc:
        problems.append(cat(lit("`run.json` refused: "), esc(str(exc))))
        quoted.append(str(exc))
        return None
    refused = _unrenderable(led)
    if refused is not None:
        problems.append(refused)
        return None
    return led


def _load_paid(paths: matrix.Paths, problems: List[Md]) -> Optional[Mapping[str, PaidLane]]:
    path = os.path.join(os.path.dirname(paths.cells_tsv), PAID_LANES_TSV)
    try:
        return paid_lanes.load(path, paths.cells_tsv)
    except paid_lanes.PaidLanesError as exc:
        problems.append(cat(lit("`paid_lanes.tsv` refused: "), num(len(exc.failures)), lit(" problem(s)")))
    except (OSError, UnicodeDecodeError) as exc:
        problems.append(cat(lit("`paid_lanes.tsv` unreadable: "), esc(exc.__class__.__name__)))
    return None


def _digest_drift(path: str, recorded: str, name: str) -> Optional[Md]:
    try:
        current: Optional[str] = matrix.file_sha256(path)
    except OSError:
        current = None
    if current == recorded:
        return None
    return cat(lit("`run.json` was expanded from a different `"), lit(name), lit("` than the one on disk"))


def load_run(run_dir: str, paths: matrix.Paths) -> Run:
    problems: List[Md] = []
    quoted: List[str] = []
    rows: Tuple[matrix.CellRow, ...] = ()
    drifts: List[Md] = []
    run_json = _read_run_json(run_dir, problems)
    led = _load_ledger(run_json, problems, quoted)
    try:
        rows = matrix.load_rows(paths)
    except matrix.MatrixError as exc:
        problems.append(cat(lit("`cells.tsv` refused: "), num(len(exc.failures)), lit(" bad row(s)")))
    except (OSError, matrix.lane_configs.ParseError) as exc:
        problems.append(cat(lit("`cells.tsv` unreadable: "), esc(exc.__class__.__name__)))
    if led is not None:
        checks = [(paths.models_tsv, led.inputs.models_sha256, "models.tsv")]
        if rows:
            checks.insert(0, (paths.cells_tsv, led.inputs.cells_sha256, "cells.tsv"))
        for path, recorded, name in checks:
            drift = _digest_drift(path, recorded, name)
            if drift is not None:
                drifts.append(drift)
    problems += drifts
    paid = _load_paid(paths, problems)
    planned = _load_planned(paths, rows, problems)
    if led is not None and planned is not None and not drifts:
        problems += left_out.missing_reasons(led, planned)
    return Run(led=led, rows=rows, problems=tuple(problems), paid=paid, planned=planned, run_json=run_json,
               quoted=tuple(quoted))


def _load_planned(paths: matrix.Paths, rows: Tuple[matrix.CellRow, ...],
                  problems: List[Md]) -> Optional[Tuple[CellSpec, ...]]:
    try:
        return lane_verdict.denominator(paths, rows)
    except lane_verdict.DenominatorUnavailable as exc:
        # No rows: the cells.tsv problem is already listed.
        if rows:
            problems.append(cat(lit("planned matrix unavailable: "), esc(str(exc))))
        return None


class KeyDirRefused(Exception):
    """--key-dir is a directory the key reader refuses; carries its detail."""

    def __init__(self, detail: str) -> None:
        super().__init__(detail)
        self.detail = detail


def context(paths: matrix.Paths, key_dir: Optional[str]) -> Context:
    lanes = frozenset(matrix.bedrock_lanes(paths))
    rules = refusal.load_rules(RULES_TSV)
    if key_dir is None:
        return Context(rules=rules, bedrock_lanes=lanes)
    problem = matrix.key_dir_problem(key_dir)
    if problem is not None:
        raise KeyDirRefused(problem)
    return Context(rules=rules, bedrock_lanes=lanes, key_dir=key_dir, key_expiry=refusal.key_expiry)


def classify_run(led: RunLedger, run_dir: str, ctx: Context) -> Tuple[CellResult, ...]:
    cells = os.path.join(run_dir, CELLS_DIR)
    return tuple(classify.classify(e, os.path.join(cells, e.spec.id), ctx) for e in led.entries)


# --- aggregation -----------------------------------------------------------

def run_problems(run: Run, results: Sequence[CellResult]) -> List[Md]:
    why = list(run.problems)
    if run.led is not None and not run.led.entries:
        why.append(lit("`run.json` holds no cells"))
    if run.led is not None and run.led.run_stop is not None:
        why.append(cat(lit("run stopped: "), lit(run.led.run_stop.value)))
    counts = Counter(r.outcome for r in results if r.outcome in INCOMPLETE_OUTCOMES)
    for outcome in sorted(counts, key=lambda o: o.value):
        why.append(cat(num(counts[outcome]), lit(" cell(s) "), lit(outcome.value)))
    return why


def lane_verdicts(run: Run, results: Sequence[CellResult], cmp: Comparison) -> Optional[Verdicts]:
    if run.planned is None:
        return None
    return lane_verdict.verdicts(run.planned, results, cmp.counts)


def harness_rows(run: Run, results: Sequence[CellResult],
                 cmp: Comparison) -> Optional[Tuple[lane_verdict.HarnessLaneRow, ...]]:
    if run.planned is None:
        return None
    return lane_verdict.harness_lane_rows(run.planned, results, cmp.counts)


def check_drivers(run: Run) -> None:
    """Raise lane_verdict.UnmappedDriver for any cells.tsv or run.json
    driver with no harness family."""
    entries = () if run.led is None else run.led.entries
    lane_verdict.check_drivers([r.driver for r in run.rows] + [e.spec.driver for e in entries])


@dataclass(frozen=True)
class Comparison:
    """The run against its baseline; baseline and inputs None = no
    baseline, every finding new."""

    baseline: Optional[baseline_mod.Baseline]
    inputs: Optional[compare.InputsDiff]
    cells: compare.CellsDiff
    # Per cell id, for the cells with a finding.
    findings: Mapping[str, FindingCounts]

    def counts(self, result: CellResult) -> FindingCounts:
        return self.findings.get(result.entry.spec.id, FindingCounts())


def load_baseline(run: Run, directory: str) -> baseline_mod.Baseline:
    """The named baseline, checked against this run; raises
    baseline.BaselineRefused. An unreadable run shares no cell with it."""
    run_json = b"" if run.run_json is None else run.run_json.encode("ascii")
    ids = () if run.led is None else tuple(e.spec.id for e in run.led.entries)
    return baseline_mod.load(directory, current=baseline_mod.Current(run_json=run_json, ids=ids))


def compare_run(led: Optional[RunLedger], kept: Optional[baseline_mod.Baseline],
                results: Sequence[CellResult], apart: Optional[compare.Apart] = None) -> Comparison:
    """Raises compare.CompareError on inputs or cells it cannot compare."""
    current = cells_record.records(results)
    inputs = None if kept is None or led is None else compare.diff_inputs(kept.ledger.inputs, led.inputs)
    if kept is None or inputs is None:
        cells = compare.compare_cells(current, None, frozenset(), apart)
    else:
        cells = compare.compare_cells(current, kept.records, inputs.baseline_less, apart)
    findings = {k.cell: FindingCounts(new=len(k.new), standing=len(k.standing), apart_unheld=len(k.apart_unheld))
                for k in cells.cells}
    return Comparison(None if inputs is None else kept, inputs, cells, findings)


# --- report.md -------------------------------------------------------------

def _row(cells: Sequence[Md]) -> Md:
    return cat(lit("| "), join(cells, lit(" | ")), lit(" |"))


def _rule(width: int) -> Md:
    return _row([lit("---")] * width)


def _identity(identity: Optional[RunIdentity]) -> List[Md]:
    if identity is None:
        return []
    seat = DEFAULT_SEAT if identity.seat_label is None else identity.seat_label
    return [
        cat(lit("Commit: "), esc(identity.commit)),
        cat(lit("Binary sha256: "), esc(identity.binary_sha256)),
        cat(lit("Seat label: "), esc(seat)),
        lit(""),
    ]


def _cell_timeout(seconds: Optional[float]) -> List[Md]:
    if seconds is None:
        return []
    return [cat(lit("Cell time limit: "), lit(str(seconds)), lit(" s")), lit("")]


def _presents(line: harness_summary.Presented) -> Md:
    return cat(lit("routectl presents "), lit(line.label), lit(" "), esc(line.compiled), lit(" / harness "),
               esc(line.harness), lit(" (" + line.gap + ")"))


def _recorded_inputs(inputs: Optional[RunInputs]) -> List[Md]:
    """The image, harness pins and compiled-vs-harness lines run.json
    recorded. Informational only: nothing here enters the status."""
    if inputs is None or inputs.image is None or inputs.harness is None or inputs.compiled_clients is None:
        return []
    harness = inputs.harness
    pins = join([cat(lit(label + " "), esc(value)) for label, value in harness_summary.pins(harness)])
    lines = [
        cat(lit("Image: "), esc(inputs.image)),
        cat(lit("Harness pins (as of "), esc(harness.as_of), lit("): "), pins),
    ]
    lines += [_presents(line) for line in harness_summary.presents(inputs.compiled_clients, harness)]
    return lines + [lit("")]


BASELINE_V1_LINE = ("The baseline does not record whether a wire check ended incomplete, so whether it covered a "
                    "FINDING cell with driver exit 0 is not known")
BASELINE_EARLIER_LINE = ("The baseline did not record request errors, requests never sent to a provider, a session in "
                         "which no request was answered, a wire check beside a finding that stopped at its size "
                         "limit, or which verdict was learned; a finding of these kinds that it could not hold is "
                         "marked so, never as a regression")


def _baseline_line(kept: Optional[baseline_mod.Baseline]) -> List[Md]:
    """Named by stamp and commit, never by path, with what its schema lacks."""
    if kept is None:
        return [lit("Baseline: none (every finding not set apart is new)"), lit("")]
    lines = [cat(lit("Baseline: " + REPORT_PREFIX), esc(kept.stamp), lit(" (commit "), esc(kept.commit), lit(")"))]
    if kept.header.schema == cells_record.SCHEMA_V1:
        lines.append(lit(BASELINE_V1_LINE))
    if kept.header.schema != cells_record.SCHEMA:
        lines.append(lit(BASELINE_EARLIER_LINE))
    return lines + [lit("")]


def _header(complete: bool, why: Sequence[Md], generated: str, led: Optional[RunLedger],
            kept: Optional[baseline_mod.Baseline]) -> List[Md]:
    lines = [lit("# Wire watch report"), lit(""), cat(lit("Generated: "), lit(generated)), lit("")]
    if led is not None:
        lines += _identity(led.identity) + _cell_timeout(led.cell_timeout_s) + _recorded_inputs(led.inputs)
    lines += _baseline_line(kept) + left_out.older_lines(led, None if kept is None else kept.ledger)
    lines.append(lit("Status: COMPLETE") if complete else lit("Status: INCOMPLETE"))
    lines.append(lit(""))
    lines += [cat(lit("- "), reason) for reason in why]
    return lines + ([lit("")] if why else [])


def _summary(results: Sequence[CellResult]) -> List[Md]:
    tally = Counter(r.outcome.value for r in results)
    parts = [cat(lit(o.value), lit(" "), num(tally.get(o.value, 0))) for o in Outcome]
    return [cat(lit("Cells: "), num(len(results)), lit(" ("), join(parts), lit(")")), lit("")]


SOURCES_HEADINGS = ("Lane", "State", "As of", "Source", "Window", "Primary", "Extras", "Listed")


def _sources_row(lane: sources_summary.LaneSources) -> Md:
    state = esc(lane.state)
    if not lane.refreshed:
        state = cat(state, lit(" "), lit(sources_summary.NOT_REFRESHED))
    primary = join([esc(n) for n in lane.primaries]) if lane.primaries else lit("-")
    extras = join([esc(n) for n in lane.extras]) if lane.extras else lit("-")
    return _row([esc(lane.lane), state, esc(lane.as_of), esc(lane.source), esc(lane.window),
                 primary, extras, num(lane.listed)])


def sources_table(inputs: Optional[RunInputs]) -> List[Md]:
    if inputs is None or inputs.models is None or inputs.model_sources is None:
        return []
    summary = sources_summary.summarize(inputs.models, inputs.model_sources)
    lines = [lit("## Model sources"), lit(""), lit(sources_summary.refreshed_line(summary)), lit("")]
    lines += [_row([lit(h) for h in SOURCES_HEADINGS]), _rule(len(SOURCES_HEADINGS))]
    lines += [_sources_row(lane) for lane in summary.lanes]
    return lines + [lit("")]


USE_HEADINGS = (
    "Lane", "Cells planned", "Exited with usage", "Ran without usage", "Requests",
    "Input", "Output", "Reasoning", "Cache read", "Budget", "Billed use", "Overshoot", "Dollars (USD)",
)


def _dollars(use: LaneUse, row: PaidLane) -> Md:
    value = paid_lanes.dollars(use.input_tokens, use.output_tokens, use.cache_read_billed, row)
    if value is None:
        return lit("unavailable")
    return lit(f"`{value:.{DOLLAR_PLACES}f}`")


def _paid_cells(use: LaneUse, budgets: Mapping[str, int], paid: Optional[Mapping[str, PaidLane]]) -> List[Md]:
    if paid is None:
        return [lit("unknown")] * 4
    row = paid.get(use.lane)
    if row is None:
        return [lit("-")] * 4
    billed = use.billed_tokens
    budget = budgets.get(use.lane)
    if budget is None:
        return [lit("none"), num(billed), lit("-"), _dollars(use, row)]
    return [num(budget), num(billed), num(max(0, billed - budget)), _dollars(use, row)]


def _use_row(use: LaneUse, budgets: Mapping[str, int], paid: Optional[Mapping[str, PaidLane]]) -> Md:
    requests = lit("unknown") if use.requests is None else num(use.requests)
    counts = [num(n) for n in (use.planned, use.with_usage, use.without_usage)]
    tokens = [num(n) for n in (use.input_tokens, use.output_tokens, use.reasoning_tokens, use.cache_read_billed)]
    return _row([esc(use.lane), *counts, requests, *tokens, *_paid_cells(use, budgets, paid)])


def use_table(uses: Mapping[str, LaneUse], budgets: Mapping[str, int],
              paid: Optional[Mapping[str, PaidLane]]) -> List[Md]:
    lines = [lit("## Use per lane"), lit("")]
    lines.append(lit("Requests and tokens are summed over the cells that exited with usage; "
                     "a request count the run did not record reads unknown, never 0"))
    lines.append(lit("Budget, billed use (input + output + cache read), overshoot and dollars "
                     "are shown for paid lanes only"))
    lines.append(lit("A budget is a stop-launching threshold, not a ceiling: once a paid lane's "
                     "billed use reaches it no further cell starts, but the cell in flight runs "
                     "to its end, so use can pass it; overshoot is max(0, use - budget)"))
    if paid is None:
        lines.append(lit("Which lanes are paid is unknown: `paid_lanes.tsv` did not load"))
    lines += [lit(""), _row([lit(h) for h in USE_HEADINGS]), _rule(len(USE_HEADINGS))]
    lines += [_use_row(use, budgets, paid) for use in uses.values()]
    return lines + [lit("")]


def _tokens(result: CellResult) -> Md:
    tokens = result.entry.tokens
    if tokens is None:
        return lit("-")
    return join([num(v) for v in (tokens.input_tokens, tokens.output_tokens,
                                  tokens.reasoning_tokens, tokens.cache_read_billed)], lit(" / "))


def _legs(result: CellResult) -> Md:
    return join([lit("yes" if got else "no") for got in result.legs], lit(" / "))


def _outcome(result: CellResult) -> Md:
    if result.reason is None:
        return lit(result.outcome.value)
    return cat(lit(result.outcome.value), lit("("), esc(result.reason), lit(")"))


def _detail(result: CellResult) -> Md:
    parts: List[Md] = []
    if result.refused_by is not None:
        error = result.refused_by
        parts.append(cat(lit("upstream "), num(error.status), lit(" "), esc(error.provider_kind),
                         lit(" - "), esc(error.excerpt, EXCERPT_CAP)))
    if result.detail:
        parts.append(esc(result.detail))
    parts += traffic_md.answered_anyway_detail(result)
    parts += decide_md.requests_detail(result.requests, result.markers)
    if result.outcome is Outcome.FINDING and not classify.completed(result.driver_rc):
        exit_code = lit("no driver exit recorded") if result.driver_rc is None else cat(
            lit("driver exit "), num(result.driver_rc))
        parts.append(cat(exit_code, lit(", so the session did not complete and the cell is not covered")))
    parts += decide_md.uncovered_detail(result.markers)
    if result.outcome is Outcome.FAILED and result.reason == "ingress":
        traced = join([esc(t) for t in result.ingress_kinds]) if result.ingress_kinds else lit("none")
        parts.append(cat(lit("traced ingress: "), traced))
    parts += traffic_md.translated_detail(result)
    return join(parts, lit("; ")) if parts else lit("-")


def _cells_table(results: Sequence[CellResult]) -> List[Md]:
    lines = [lit("## Cells"), lit("")]
    lines.append(cat(lit("Tokens are input / output / reasoning / billed cache read; legs are "),
                     join([lit(n) for n in LEG_NAMES], lit(" / ")),
                     lit("; no means that leg's body was not captured")))
    lines += [lit(""), _row([lit(h) for h in ("Cell", "Outcome", "Tokens", "Legs captured", "Detail")]), _rule(5)]
    for r in results:
        lines.append(_row([esc(r.entry.spec.id), _outcome(r), _tokens(r), _legs(r), _detail(r)]))
    return lines + [lit("")]


def render(complete: bool, why: Sequence[Md], generated: str, run: Run, cmp: Comparison,
           results: Sequence[CellResult]) -> str:
    led = run.led
    inputs = None if led is None else led.inputs
    lines = _header(complete, why, generated, led, cmp.baseline) + _summary(results)
    lines += decide_md.changes_section(cmp.inputs, cmp.cells)
    lines += decide_md.new_findings_section(cmp.cells, results, inputs)
    lines += decide_md.lane_verdict_section(lane_verdicts(run, results, cmp))
    lines += decide_md.rig_refused_section(results)
    lines += decide_md.harness_lane_section(harness_rows(run, results, cmp), inputs,
                                            None if led is None else led.identity, generated)
    lines += decide_md.standing_findings_section(cmp.cells, results, inputs)
    lines += decide_md.set_apart_section(cmp.cells, results, inputs)
    lines += decide_md.uncounted_section(results, inputs)
    lines += traffic_md.failed_attempts_section(results) + traffic_md.refused_replies_section(results)
    lines += traffic_md.counts_section(results)
    lines += sources_table(inputs)
    if led is not None:
        lines += use_table(lane_use.use_by_lane(led), led.token_budgets, run.paid)
    lines += _cells_table(results)
    return mdtext.lines_text(lines)


def learned_texts(learned: Sequence[classify.LearnedVerdict]) -> List[str]:
    return [text for v in learned for text in (v.capability, v.value or "", v.verdict) if text]


def container_texts(results: Sequence[CellResult]) -> List[str]:
    """Every container-sourced string the report shows, unescaped. The
    escaper can split a key-shaped string (`sk\\-...`) so that the scrub
    check would no longer see it in report.md; checking the raw strings
    too closes that gap."""
    texts: List[str] = []
    for r in results:
        texts += [r.reason or "", r.detail or "", *r.ingress_kinds, *learned_texts(r.learned),
                  *traffic_md.texts(r.traffic), *[x.reason or "" for x in r.refused_replies or ()]]
        findings = r.findings
        if r.uncounted is not None:
            findings += r.uncounted.findings
            texts += [r.uncounted.unreadable or "", r.uncounted.detail or "", *learned_texts(r.uncounted.learned),
                      *traffic_md.texts(r.uncounted.traffic)]
        texts += [f.path or "" for f in findings] + [f.lane for f in findings]
        if r.refused_by is not None:
            texts += [r.refused_by.provider_kind, r.refused_by.excerpt]
    return [t for t in texts if t]


def recorded_texts(led: Optional[RunLedger]) -> List[str]:
    """The run.json input strings the report shows, unescaped, for the
    same scrub check container_texts feeds."""
    if led is None:
        return []
    inputs = led.inputs
    texts = [inputs.image or ""]
    for record in (inputs.harness, inputs.compiled_clients):
        if record is not None:
            texts += [str(v) for v in vars(record).values()]
    for row in (inputs.model_sources or ()) + (inputs.models or ()):
        texts += [str(v) for v in vars(row).values()]
    return [t for t in texts if t]


# --- cells.jsonl -----------------------------------------------------------

def jsonl_lines(values: Sequence[object]) -> str:
    """One ASCII JSON document per line, for the scrub check's raw texts."""
    return "".join(json.dumps(v, ensure_ascii=True, sort_keys=True) + "\n" for v in values)


def is_partial(run: Run) -> bool:
    """The ledger's cell ids are not exactly the planned matrix's; an
    unexpanded matrix or an unread ledger cannot show they are."""
    if run.led is None or run.planned is None:
        return True
    return {e.spec.id for e in run.led.entries} != {s.id for s in run.planned}


def published_files(run: Run, complete: bool, results: Sequence[CellResult], report_md: str) -> Dict[str, str]:
    if run.led is None or run.run_json is None:
        return {REPORT_MD: report_md}
    digest = hashlib.sha256(run.run_json.encode("ascii")).hexdigest()
    header = cells_record.Header(complete=complete, partial=is_partial(run), run_json_sha256=digest)
    return {REPORT_MD: report_md, CELLS_JSONL: cells_record.text(header, cells_record.records(results)),
            RUN_JSON: run.run_json}


# --- publishing ------------------------------------------------------------

def _put(directory: str, name: str, text: str) -> None:
    fd = os.open(os.path.join(directory, name), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    try:
        view = memoryview(text.encode("ascii"))
        while view:
            view = view[os.write(fd, view):]
        os.fsync(fd)
    finally:
        os.close(fd)


class Unpublishable(Exception):
    """The staged report could not be written or failed the scrub check."""


def _scrub_clean(directory: str) -> bool:
    try:
        done = subprocess.run(["bash", SCRUB, "--check", directory], stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=SCRUB_TIMEOUT_SECONDS, check=False)
    except (OSError, subprocess.SubprocessError):
        return False
    return done.returncode == 0


def _discard(staging: str, names: Sequence[str]) -> None:
    for name in names:
        try:
            os.unlink(os.path.join(staging, name))
        except OSError:
            pass
    try:
        os.rmdir(staging)
    except OSError:
        pass


def publish(report_dir: str, stamp: str, files: Dict[str, str], raw_texts: Sequence[str] = ()) -> str:
    """Stage `files` with the raw container texts beside them, scrub-check
    the lot, drop the raw texts, and rename the staged dir into place."""
    final = os.path.join(report_dir, REPORT_PREFIX + stamp)
    if os.path.lexists(final):
        raise Unpublishable("a report with this stamp already exists")
    try:
        staging = tempfile.mkdtemp(prefix=".report-", dir=report_dir)
    except OSError as exc:
        raise Unpublishable(f"cannot stage: {exc.__class__.__name__}") from None
    try:
        for name, text in files.items():
            _put(staging, name, text)
        _put(staging, RAW_TEXTS, jsonl_lines(raw_texts))
        clean = _scrub_clean(staging)
        os.unlink(os.path.join(staging, RAW_TEXTS))
        if not clean:
            raise Unpublishable("the scrub check refused the report")
        os.chmod(staging, 0o755)
        os.rename(staging, final)
    except OSError as exc:
        _discard(staging, [*files, RAW_TEXTS])
        raise Unpublishable(f"cannot publish: {exc.__class__.__name__}") from None
    except BaseException:
        _discard(staging, [*files, RAW_TEXTS])
        raise
    return final


# --- entry point -----------------------------------------------------------

@dataclass(frozen=True)
class Built:
    complete: bool
    files: Dict[str, str]
    raw_texts: Tuple[str, ...]
    results: Tuple[CellResult, ...]


def build(run_dir: str, paths: matrix.Paths, ctx: Context, generated: str,
          baseline_dir: Optional[str] = None) -> Built:
    """Raises lane_verdict.UnmappedDriver or baseline.BaselineRefused
    before classifying anything, and compare.CompareError after."""
    run = load_run(run_dir, paths)
    check_drivers(run)
    kept = None if baseline_dir is None else load_baseline(run, baseline_dir)
    results = classify_run(run.led, run_dir, ctx) if run.led is not None else ()
    why = run_problems(run, results)
    cmp = compare_run(run.led, kept, results, set_apart.classifier)
    text = render(not why, why, generated, run, cmp, results)
    files = published_files(run, not why, results, text)
    raw = container_texts(results) + recorded_texts(run.led) + list(run.quoted)
    if kept is not None:
        raw += recorded_texts(kept.ledger) + [t for r in kept.records for t in learned_texts(r.learned)]
    return Built(not why, files, tuple(raw), tuple(results))


def _parse(argv: Sequence[str]) -> Dict[str, str]:
    allowed = ("--report-dir", "--key-dir", "--root", "--baseline")
    opts: Dict[str, str] = {}
    rest = list(argv)
    while rest:
        if rest[0] not in allowed or len(rest) < 2 or rest[0][2:] in opts:
            raise ValueError(f"unknown, repeated or incomplete option {rest[0]!r}")
        opts[rest[0][2:]] = rest[1]
        rest = rest[2:]
    if "report-dir" not in opts:
        raise ValueError("--report-dir is required")
    return opts


def main(argv: Sequence[str]) -> int:
    logging.basicConfig(level=logging.INFO, stream=sys.stderr, format="%(name)s: %(message)s")
    try:
        opts = _parse(argv)
    except ValueError as exc:
        LOG.error("event=usage error=%s", exc)
        return EXIT_USAGE
    paths = matrix.Paths.from_root(opts.get("root", os.path.join(HERE, "..", "..")))
    try:
        ctx = context(paths, opts.get("key-dir"))
    except KeyDirRefused as refused:
        LOG.error("event=key-dir-refused detail=%s", refused.detail)
        return EXIT_USAGE
    except (OSError, UnicodeDecodeError, refusal.RefusalError, matrix.MatrixError,
            matrix.lane_configs.ParseError) as exc:
        LOG.error("event=inputs-refused error=%s", exc.__class__.__name__)
        return EXIT_USAGE
    now = datetime.now(timezone.utc)
    try:
        built = build(opts["report-dir"], paths, ctx, now.strftime("%Y-%m-%dT%H:%M:%SZ"), opts.get("baseline"))
        final = publish(opts["report-dir"], now.strftime("%Y%m%dT%H%M%SZ"), built.files, built.raw_texts)
    except lane_verdict.UnmappedDriver as exc:
        LOG.error("event=unmapped-driver drivers=%s", ",".join(exc.drivers))
        return EXIT_USAGE
    except baseline_mod.BaselineRefused as refused:
        LOG.error("event=baseline-refused reason=%s", refused.token)
        return EXIT_USAGE
    except compare.CompareError as exc:
        LOG.error("event=compare-refused reason=%s", exc.reason)
        return EXIT_USAGE
    except Unpublishable as exc:
        LOG.error("event=publish-refused error=%s", exc)
        return EXIT_PUBLISH
    except Exception as exc:  # noqa: BLE001 -- exit 1 means "published INCOMPLETE"; nothing was published
        LOG.error("event=report-failed error_type=%s", exc.__class__.__name__)
        return EXIT_PUBLISH
    LOG.info("event=report-published status=%s", "COMPLETE" if built.complete else "INCOMPLETE")
    print(final)
    return EXIT_COMPLETE if built.complete else EXIT_INCOMPLETE


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
