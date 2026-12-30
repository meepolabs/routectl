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
only, else `-`), the lane, its verdict, covered N of M, the finding
counts, the run commit and the date the report was generated. Both verdict
tables count findings, not cells, in the same three columns.

The comparison sections render compare.py output and decide nothing:
  `## Changes`          one `###` list each: newly broken cells, newly
                        fixed cells, new cells, gone cells,
                        baseline-covered cells now NOT_RUN with the reason,
                        failing cells the baseline did not cover, models
                        new, gone and changed (tier or upstream), harness
                        versions changed, compiled-client versions
                        changed, case files and lane configs edited; an
                        empty list is `- none`, and the last two read
                        NOT_KNOWN when a run recorded no file digests. One
                        line counts the cells now NOT_RUN, and any left out
                        because the baseline's coverage of them is not
                        known.
                        With no baseline (inputs_diff None) only newly
                        broken is listed and every other list reads
                        NOT_COMPARED.
  `## New findings`     one row per new finding: each new raw finding or
                        marker of a newly broken cell, and each cell that
                        lost coverage or is not covered now against a
                        baseline whose coverage is not known, with its
                        compare.Change against the
                        baseline. Taken from CellsDiff.newly_broken only,
                        so a standing key never reaches it.
  `## Standing findings`
                        one row per standing item (CellsDiff.cells
                        standing), the keys the baseline already held.
  `## Findings set apart`
                        the findings compare set apart (set_apart.py),
                        never new: per cell, one row for its tool-sort
                        findings (their count) and one per overflow beside
                        detailed rows, each with the cell's detail (`<n>
                        of <m> losses detailed ...`).
  `## Findings kept from stopped or refused sessions`
                        classify's uncounted findings: one row per finding
                        or marker of a session that was stopped, refused
                        upstream or in the wrong client format, and one
                        row per such cell whose evidence cannot be read.
                        From the results, never from a comparison.
A row shows cell, lane, harness family with its pin, model (nickname, and
the recorded upstream when inputs list it), case, outcome, wire lane /
leg / path_class / raw path (or the marker, or the learned verdict), source
(with the baseline's own cause where that changed) and what the client
saw: `exit <driver_rc>` (or NO_EXIT) plus `upstream <status> <kind> -
<excerpt>` when the cell carries refused_by. A source outside the closed
set compare.py and cells_record name is escaped, never rewritten; model
upstreams render as code spans when they match MODEL_ID_RE, else escaped.

Public API
  lane_verdict_section(verdicts)   `## Lane verdict`; verdicts None means
                                   the planned matrix was unavailable
  rig_refused_section(results)     `## Wire shape not verified`: per lane,
                                   PASS or FINDING cells and how many of
                                   them carry a non-zero rig_rc; a count by
                                   outcome, not coverage
  rig_refused_by_lane(results)     those counts
  harness_lane_section(rows, inputs, identity, generated)
                                   `## Tested harness x lane`; rows None, or
                                   no harness, compiled clients or identity,
                                   renders the section as unavailable
  changes_section(inputs_diff, cells)
                                   `## Changes`; inputs_diff None = no baseline
  new_findings_section(cells, results, inputs)
  standing_findings_section(cells, results, inputs)
  set_apart_section(cells, results, inputs)
                                   results: the current run's CellResults,
                                   one per cell id the diff names, else
                                   ValueError; inputs: the current run's
  uncounted_section(results, inputs)
  requests_detail(requests, markers), uncovered_detail(markers)
                                   the parts of a cell's detail that count
                                   its requests and say why it is not covered
  UNAVAILABLE, HARNESS_UNAVAILABLE, RIG_REFUSED_HEADING, DATE_RE, NONE_LISTED, NOT_COMPARED,
  NOT_KNOWN, NO_EXIT, EXCERPT_CAP, SOURCES, MODEL_ID_RE
"""

from __future__ import annotations

import os
import sys
import re
from dataclasses import replace
from typing import Dict, FrozenSet, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import compare  # noqa: E402
import set_apart  # noqa: E402
from cells_record import SOURCE_LOSS, SOURCE_REJECTED, finding_records  # noqa: E402
from classify import (LEARNED_MAX_CHARS, MARKER_LOCAL_REFUSAL, MARKER_REQUEST_ERROR, PROVENANCES,  # noqa: E402
                      REFUSAL_REASONS, REQUEST_ERROR_CLASSES, UNCOVERING_MARKERS, UNFINISHED_CHECKS, CellResult,
                      LearnedVerdict, Requests, Uncounted)
from compare import (BrokenCell, CellsDiff, Change, FailingCell, InputsDiff, Item, ModelChange,  # noqa: E402
                     VersionChange)
from lane_verdict import HarnessLaneRow, LaneVerdict, Verdicts, family  # noqa: E402
from ledger import (COMMIT_RE, VERSION_RE, CompiledClients, HarnessPins, ModelRow, Outcome,  # noqa: E402
                    RunIdentity, RunInputs)
from mdtext import Md, cat, code, esc, join, lit, num  # noqa: E402

UNAVAILABLE = "Unavailable: the planned matrix could not be expanded, so no lane has a verdict"
HARNESS_UNAVAILABLE = ("Unavailable: the planned matrix or the run's recorded harness versions and "
                       "identity are missing, so no harness has a row")
COUNT_HEADINGS = ("New (findings)", "Standing (findings)", "Set apart, not in the baseline (findings)")
VERDICT_HEADINGS = ("Lane", "Verdict", "Covered (cells)", "Outcomes (cells)") + COUNT_HEADINGS
COUNTS_LEGEND = (
    "New, standing and set apart count findings, not cells, over every cell of the row, covered or not; a marker "
    "and a learned verdict are one finding each. New: the same baseline cell did not hold it. Standing: it did. Set "
    "apart, not in the baseline: listed under Findings set apart, never counted new, and not held by the same baseline "
    "cell. With no baseline none was held. A set-apart finding that cell did hold is in none of the three, so "
    "no-new-findings can stand beside three zeros"
)
ACCEPTED_LEGEND = "No state means that a finding was accepted: the report does not read triage.md"
RIG_REFUSED_HEADING = "Wire shape not verified"
# The outcomes the shape counts are taken over: not a coverage rule.
SHAPE_OUTCOMES = frozenset({Outcome.PASS, Outcome.FINDING})
RIG_REFUSED_HEADINGS = ("Lane", "PASS or FINDING", "Rig refused the fixture", "Shape not applicable")
HARNESS_HEADINGS = (("Harness", "Version", "Presented client", "Lane", "Verdict", "Covered (cells)") + COUNT_HEADINGS
                    + ("Commit", "Date"))
DATE_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
# The generated stamp is `YYYY-MM-DDTHH:MM:SSZ`; the table shows its date.
DATE_CHARS = 10
PRESENTED_FAMILIES = ("claude", "codex")
NONE_SHOWN = "-"


def _row(cells: Sequence[Md]) -> Md:
    return cat(lit("| "), join(cells, lit(" | ")), lit(" |"))


def _finding_counts(v: LaneVerdict) -> List[Md]:
    """The COUNT_HEADINGS columns."""
    return [num(n) for n in (v.findings.new, v.findings.standing, v.findings.apart_unheld)]


def _verdict_row(v: LaneVerdict) -> Md:
    outcomes = join([cat(lit(o), lit(" "), num(n)) for o, n in v.outcomes])
    covered = cat(num(v.covered), lit(" of "), num(v.planned))
    return _row([esc(v.lane), lit(v.state.value), covered, outcomes, *_finding_counts(v)])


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
        lit("Rows are every cell the on-disk matrix plans for the lane; a row is covered only by a PASS or "
            "FINDING cell whose session completed (driver exit 0), in which every wire check that started "
            "finished, in which at least one request was answered, and in which no request ended in network-error "
            "(the reply was cut off or never arrived)"),
        lit("Outcomes count every cell, so a FINDING that does not cover its row is counted there and not under "
            "Covered"),
        lit(COUNTS_LEGEND),
        lit("A driver exit of 0 does not show that every reply was complete"),
        lit("On a translated route (client and upstream speak different formats) the wire check compares only the "
            "request's extra fields and never the reply, so neither PASS nor clean proves that the content is right "
            "there; a reply cut after its finish reason leaves no trace there"),
        lit("clean: every row covered, no finding of any kind; no-new-findings: every row covered, some finding "
            "standing or set apart, none new; new-findings: every row covered, some finding new; partial: some rows "
            "covered; not-tested: none"),
        lit(ACCEPTED_LEGEND),
        lit("A FINDING that does not cover its row can alone make a lane partial; the Cells detail names why"),
        lit("Run health (COMPLETE / INCOMPLETE) is separate from these verdicts: it says whether Wire Watch itself "
            "worked, so a COMPLETE run can hold a FINDING cell whose reply was cut off"),
        lit(""),
        _row([lit(h) for h in VERDICT_HEADINGS]),
        _row([lit("---")] * len(VERDICT_HEADINGS)),
    ]
    lines += [_verdict_row(v) for v in verdicts.lanes]
    return lines + [lit("")] + _outside(verdicts.outside)


def rig_refused_by_lane(results: Sequence[CellResult]) -> Dict[str, Tuple[int, int, int]]:
    """Per lane, in first-result order: (PASS or FINDING cells, those of
    them whose capture rig exited non-zero, those of them whose rig did not
    run because the case's pattern cannot appear there). A null rig_rc is
    not counted as refused."""
    counts: Dict[str, Tuple[int, int, int]] = {}
    for r in results:
        lane = r.entry.spec.lane
        passed, refused, skipped = counts.get(lane, (0, 0, 0))
        if r.outcome in SHAPE_OUTCOMES:
            passed += 1
            refused += int(r.rig_rc is not None and r.rig_rc != 0)
            skipped += int(bool(r.rig_skipped))
        counts[lane] = (passed, refused, skipped)
    return counts


def rig_refused_section(results: Sequence[CellResult]) -> List[Md]:
    lines = [lit(f"## {RIG_REFUSED_HEADING}"), lit(""),
             lit("A counted cell ended PASS or FINDING and that outcome stands, but the capture rig refused "
                 "the fixture the cell produced (non-zero rig exit), so the case's shape on the wire was "
                 "not verified"),
             lit("Shape not applicable counts cells whose case claims a pattern their dialect or "
                 "client cannot put on the wire, so the rig did not check them"),
             lit("Shown only: a refused or skipped shape check is not a failed session, these counts "
                 "are by outcome and say nothing about coverage, and no outcome, verdict or cells.jsonl "
                 "record changes"),
             lit(""), _row([lit(h) for h in RIG_REFUSED_HEADINGS]),
             _row([lit("---")] * len(RIG_REFUSED_HEADINGS))]
    lines += [_row([esc(lane), num(passed), num(refused), num(skipped)])
              for lane, (passed, refused, skipped) in rig_refused_by_lane(results).items()]
    return lines + [lit("")]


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
                 esc(v.lane), lit(v.state.value), covered, *_finding_counts(v), commit, date])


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
        lit(COUNTS_LEGEND),
        lit(ACCEPTED_LEGEND),
        lit(""),
        _row([lit(h) for h in HARNESS_HEADINGS]),
        _row([lit("---")] * len(HARNESS_HEADINGS)),
    ]
    commit = code(identity.commit, COMMIT_RE)
    date = code(generated[:DATE_CHARS], DATE_RE)
    lines += [_harness_row(row, harness, compiled, commit, date) for row in rows]
    return lines + [lit("")]


# --- comparison sections ----------------------------------------------------

NONE_LISTED = "- none"
NOT_COMPARED = "- not compared: no baseline"
NOT_KNOWN = "- not known: a run compared here recorded no file digests"
NO_EXIT = "no driver exit recorded"
EXCERPT_CAP = 160
EARLIER_CAUSE = "; in the baseline: "
# mdtext.esc writes one printable character as at most `\xNN`.
ESCAPED_CHAR_MAX = 4
VERSION_FIELDS_COMMIT = frozenset({"hermes_commit"})
# A model upstream as models.tsv spells it (Bedrock ids hold `.` and `:`);
# shown as a code span so no autolink pass reads it as a domain or scheme.
MODEL_ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/+-]*")
FILE_NAME_RE = re.compile(r"[a-z0-9][a-z0-9.-]*")
SOURCES: FrozenSet[str] = frozenset(
    {SOURCE_LOSS, compare.SOURCE_HARNESS, compare.SOURCE_SESSION, compare.SOURCE_CHECK, compare.SOURCE_BUDGET,
     compare.SOURCE_CUT, compare.SOURCE_NOT_SENT, compare.SOURCE_UNANSWERED, compare.SOURCE_RIG, compare.SOURCE_UNKNOWN}
    | {SOURCE_REJECTED.format(p) for p in PROVENANCES}
    | {compare.SOURCE_LOCAL_REFUSAL.format(r) for r in REFUSAL_REASONS}
    | {compare.SOURCE_REQUEST_ERROR.format(c) for c in REQUEST_ERROR_CLASSES}
)
FINDING_HEADINGS = ("Cell", "Lane", "Harness", "Model", "Case", "Outcome", "Wire lane / leg / class / path",
                    "Source", "Client saw")
NEW_FINDING_HEADINGS = FINDING_HEADINGS + ("Against the baseline",)
CHANGE_LEGEND = (
    "Against the baseline: regression, the baseline covered the cell and did not record this finding, or covered "
    "it where this run did not, or the baseline held the same place or capability with another cause, which the row "
    "names, whichever run covered the cell; first coverage, the baseline did not cover the cell and this run does; "
    "baseline completion not known, the baseline does not record whether a wire check of the cell ended incomplete, "
    "so its coverage alone makes neither lost coverage nor a regression; the baseline could not record this, a "
    "record of the baseline's schema has no place for this finding, so it may have been there unseen; otherwise "
    "the row says why it is neither"
)
UNCOUNTED_HEADING = "Findings kept from stopped or refused sessions"
UNCOUNTED_HEADINGS = FINDING_HEADINGS + ("Detail",)
UNCOUNTED_INTRO = (
    "From sessions that timed out, were interrupted, hit a size cap, were refused by a recognized upstream "
    "refusal or arrived in the wrong client format. Shown only: never coverage, never a new or standing "
    "finding, never in cells.jsonl. A started session of these kinds that is not listed left readable evidence with no "
    "finding, which does not make it clean. Tool-sort and overflow rows are not separated here, so a row can be "
    "known noise. INCOMPLETE cells are not part of this section"
)
SET_APART_HEADINGS = ("Cell", "Lane", "Harness", "Model", "Case", "Set apart as", "Findings", "Cell detail")
SET_APART_INTRO = (
    "Findings kept in their cell's outcome but never counted new: `tool sort` is a request-leg loss inside one "
    "tool on a lane whose egress renames and sorts a non-Claude-Code client's tools, which the daemon's "
    "comparer pairs by index; `overflow beside detailed rows` is a count of losses the daemon's finding ring "
    "dropped, on a (wire lane, class) the cell also reports with paths. A cell that starts overflowing on a "
    "class it already reports does not read newly broken on the overflow alone"
)


def _bullets(items: Sequence[Md]) -> List[Md]:
    return [cat(lit("- "), item) for item in items] or [lit(NONE_LISTED)]


def _list(heading: str, body: List[Md]) -> List[Md]:
    return [lit("### " + heading), lit("")] + body + [lit("")]


def _outcome(outcome: Outcome, reason: Optional[str]) -> Md:
    if reason is None:
        return lit(outcome.value)
    return cat(lit(outcome.value), lit("("), esc(reason), lit(")"))


def _model_id(text: str) -> Md:
    try:
        return code(text, MODEL_ID_RE)
    except ValueError:
        return esc(text)


def _label_counts(labels: Sequence[Change]) -> Md:
    counts = [cat(num(labels.count(change)), lit(" " + change.value)) for change in Change if change in labels]
    return cat(lit(" ("), join(counts), lit(")"))


def _absent(no_baseline: bool) -> Md:
    return lit("no baseline" if no_baseline else "not in the baseline")


def _failing_line(f: FailingCell) -> Md:
    was = _absent(f.no_baseline) if f.was is None else _outcome(f.was, f.was_reason)
    return cat(esc(f.cell), lit(": "), was, lit(" -> "), _outcome(f.outcome, f.reason), lit("; source "),
               _source(f.source))


def _broken_line(b: BrokenCell) -> Md:
    was = _absent(b.change is Change.NO_BASELINE) if b.was is None else lit(b.was.value)
    parts = [cat(esc(b.cell), lit(": "), was, lit(" -> "), _outcome(b.outcome, b.reason))]
    labels = [item.change or b.change for item in b.new]
    mixed = any(label is not b.change for label in labels)
    if b.new:
        parts.append(cat(num(len(b.new)), lit(" new"), _label_counts(labels) if mixed else lit("")))
    if b.lost_coverage is not None:
        parts.append(cat(lit("lost coverage, source "), _source(b.lost_coverage)))
    if b.uncovered_now is not None:
        parts.append(cat(lit("not covered now, source "), _source(b.uncovered_now)))
    if not mixed:
        parts.append(lit(b.change.value))
    elif b.lost_coverage is not None or b.uncovered_now is not None:
        parts[-1] = cat(parts[-1], lit(f" ({b.change.value})"))
    return join(parts, lit("; "))


def _model_row(row: ModelRow) -> Md:
    return cat(esc(row.lane), lit(" "), esc(row.nickname), lit(" ("), _model_id(row.upstream),
               lit(", "), esc(row.tier), lit(")"))


def _model_change(change: ModelChange, field: str) -> Md:
    shown = _model_id if field == "upstream" else esc
    line = cat(esc(change.lane), lit(" "), esc(change.nickname), lit(": " + field + " "),
               shown(change.old), lit(" -> "), shown(change.new))
    if field == "upstream":
        return cat(line, lit(" (a different model: its cells have no baseline)"))
    return line


def _version_change(change: VersionChange) -> Md:
    pattern = COMMIT_RE if change.name in VERSION_FIELDS_COMMIT else VERSION_RE
    return cat(lit(change.label), lit(": "), code(change.old, pattern), lit(" -> "), code(change.new, pattern))


def _edited(names: Optional[Sequence[str]]) -> List[Md]:
    if names is None:
        return [lit(NOT_KNOWN)]
    return _bullets([code(name, FILE_NAME_RE) for name in names])


def _input_lists(diff: Optional[InputsDiff]) -> List[Md]:
    if diff is None:
        body = [lit(NOT_COMPARED)]
        return (_list("Models new", body) + _list("Models gone", body) + _list("Models changed", body)
                + _list("Harness versions changed", body) + _list("Compiled-client versions changed", body)
                + _list("Case files edited", body) + _list("Lane configs edited", body))
    changed = ([_model_change(c, "tier") for c in diff.tier_changed]
               + [_model_change(c, "upstream") for c in diff.upstream_changed])
    return (_list("Models new", _bullets([_model_row(r) for r in diff.models_new]))
            + _list("Models gone", _bullets([_model_row(r) for r in diff.models_gone]))
            + _list("Models changed", _bullets(changed))
            + _list("Harness versions changed", _bullets([_version_change(c) for c in diff.harness]))
            + _list("Compiled-client versions changed",
                    _bullets([_version_change(c) for c in diff.compiled_clients]))
            + _list("Case files edited", _edited(diff.case_files))
            + _list("Lane configs edited", _edited(diff.lane_configs)))


def _not_run_line(cells: CellsDiff) -> Md:
    line = cat(lit("Covered in the baseline, now NOT_RUN: "), num(len(cells.not_run_now)))
    if not cells.not_run_unknown:
        return line
    return cat(line, lit(" (left out: "), num(cells.not_run_unknown),
               lit(" now NOT_RUN whose baseline completion is not known)"))


def changes_section(inputs_diff: Optional[InputsDiff], cells: CellsDiff) -> List[Md]:
    compared = inputs_diff is not None
    lines = [lit("## Changes"), lit(""), lit(CHANGE_LEGEND), lit("")]
    lines += _list("Newly broken cells", _bullets([_broken_line(b) for b in cells.newly_broken]))
    if compared:
        fixed = [cat(esc(f.cell), lit(": "), _outcome(f.was, f.was_reason), lit(" -> PASS"))
                 for f in cells.newly_fixed]
        lines += _list("Newly fixed cells", _bullets(fixed))
        lines += _list("New cells", _bullets([esc(c) for c in cells.cells_new]))
        lines += _list("Gone cells", _bullets([esc(c) for c in cells.cells_gone]))
        unrun = [cat(esc(c.cell), lit(": "), lit(c.was.value), lit(" -> "), _outcome(Outcome.NOT_RUN, c.reason))
                 for c in cells.not_run_now]
        lines += _list("Covered cells now NOT_RUN", _bullets(unrun)) + [_not_run_line(cells), lit("")]
        lines += _list("Failing cells the baseline did not cover", _bullets([_failing_line(f) for f in cells.failing]))
    else:
        for heading in ("Newly fixed cells", "New cells", "Gone cells", "Covered cells now NOT_RUN",
                        "Failing cells the baseline did not cover"):
            lines += _list(heading, [lit(NOT_COMPARED)])
    return lines + _input_lists(inputs_diff)


def _source(text: str) -> Md:
    return lit(text) if text in SOURCES else esc(text)


def _client_saw(result: CellResult) -> Md:
    parts = [lit(NO_EXIT) if result.driver_rc is None else cat(lit("exit "), num(result.driver_rc))]
    error = result.refused_by
    if error is not None:
        parts.append(cat(lit("upstream "), num(error.status), lit(" "), esc(error.provider_kind),
                         lit(" - "), esc(error.excerpt, EXCERPT_CAP)))
    return join(parts, lit("; "))


def _harness(driver: str, harness: Optional[HarnessPins]) -> Md:
    name = family(driver)
    if harness is None:
        return cat(lit(name), lit(" "), lit(NONE_SHOWN))
    return cat(lit(name), lit(" "), _version(name, harness))


def _model(result: CellResult, inputs: Optional[RunInputs]) -> Md:
    spec = result.entry.spec
    rows = () if inputs is None or inputs.models is None else inputs.models
    upstream = next((r.upstream for r in rows if (r.lane, r.nickname) == (spec.lane, spec.model)), None)
    if upstream is None:
        return esc(spec.model)
    return cat(esc(spec.model), lit(" ("), _model_id(upstream), lit(")"))


def _learned_text(text: str) -> Md:
    """The whole text: two verdicts that differ only at the end stay apart."""
    return esc(text, LEARNED_MAX_CHARS * ESCAPED_CHAR_MAX)


def _verdict(learned: LearnedVerdict) -> Md:
    value = lit("no value") if learned.value is None else cat(lit("value "), _learned_text(learned.value))
    return cat(_learned_text(learned.verdict), lit(" ("), value, lit(")"))


def _item_source(item: Item) -> Md:
    """The item's source, with the cause the baseline held at its place."""
    source = _source(item.source)
    if not item.earlier:
        return source
    causes = [_source(old.source) if old.key.learned is None else _verdict(old.key.learned) for old in item.earlier]
    return cat(source, lit(EARLIER_CAUSE), join(causes))


def _what(item: Optional[Item]) -> Md:
    if item is None:
        return lit(NONE_SHOWN)
    if item.key.learned is not None:
        learned = item.key.learned
        return cat(lit("learned "), _learned_text(learned.capability), lit(": "), _verdict(learned))
    f = item.finding
    if f is None:
        marker = item.marker or ""
        for prefix in (MARKER_LOCAL_REFUSAL, MARKER_REQUEST_ERROR):
            if marker.startswith(prefix):
                return cat(lit(f"marker {prefix[:-1]} "), esc(marker[len(prefix):]))
        return cat(lit("marker "), esc(marker))
    path = lit(NONE_SHOWN) if f.path is None else esc(f.path)
    return join([esc(f.lane), esc(f.leg), esc(f.path_class), path], lit(" / "))


def _finding_cells(result: CellResult, what: Md, source: Md, inputs: Optional[RunInputs]) -> List[Md]:
    """The FINDING_HEADINGS columns of one row."""
    spec = result.entry.spec
    return [esc(spec.id), esc(spec.lane), _harness(spec.driver, None if inputs is None else inputs.harness),
            _model(result, inputs), esc(spec.case), _outcome(result.outcome, result.reason), what,
            source, _client_saw(result)]


def _by_id(results: Sequence[CellResult]) -> Dict[str, CellResult]:
    return {r.entry.spec.id: r for r in results}


def _result(by_id: Dict[str, CellResult], cell: str) -> CellResult:
    if cell not in by_id:
        raise ValueError(f"no cell result for {cell}")
    return by_id[cell]


def _table(heading: str, intro: str, headings: Sequence[str], rows: List[Md]) -> List[Md]:
    lines = [lit("## " + heading), lit(""), lit(intro), lit("")]
    if not rows:
        return lines + [lit(NONE_LISTED), lit("")]
    lines += [_row([lit(h) for h in headings]), _row([lit("---")] * len(headings))]
    return lines + rows + [lit("")]


def new_findings_section(cells: CellsDiff, results: Sequence[CellResult],
                         inputs: Optional[RunInputs]) -> List[Md]:
    by_id = _by_id(results)
    rows: List[Md] = []
    for b in cells.newly_broken:
        result, change = _result(by_id, b.cell), lit(b.change.value)
        uncovered = b.lost_coverage or b.uncovered_now
        if uncovered is not None:
            rows.append(_row(_finding_cells(result, _what(None), _source(uncovered), inputs) + [change]))
        rows += [_row(_finding_cells(result, _what(item), _item_source(item), inputs)
                      + [lit((item.change or b.change).value)]) for item in b.new]
    return _table("New findings", "Findings no baseline cell holds, and cells that ran now and are not covered "
                  "though the baseline covered them or its completion is not known. A changed cause names the one the "
                  "baseline held", NEW_FINDING_HEADINGS, rows)


def standing_findings_section(cells: CellsDiff, results: Sequence[CellResult],
                              inputs: Optional[RunInputs]) -> List[Md]:
    by_id = _by_id(results)
    rows = [_row(_finding_cells(_result(by_id, k.cell), _what(item), _source(item.source), inputs))
            for k in cells.cells for item in k.standing]
    return _table("Standing findings", "Findings the same baseline cell already held", FINDING_HEADINGS, rows)


def requests_detail(requests: Optional[Requests], markers: Sequence[str]) -> List[Md]:
    """The request counts a cell's detail states: with a request error or a
    request never sent, or with a check that did not finish, which adds the
    clients that left."""
    if requests is None:
        return []
    unfinished = any(marker in UNFINISHED_CHECKS.values() for marker in markers)
    if not requests.errors and not requests.not_sent and not unfinished:
        return []
    parts = [cat(num(requests.ok), lit(" answered (ok)"))]
    if requests.errors:
        classes = join([cat(lit(name + " "), num(count)) for name, count in requests.errors])
        parts.append(cat(num(sum(count for _, count in requests.errors)),
                         lit(" ended in an error at the client ("), classes, lit(")")))
    if unfinished:
        parts += [cat(num(requests.disconnected), lit(" ended when the client disconnected")),
                  cat(num(requests.cancelled), lit(" cancelled"))]
    if requests.not_sent:
        parts.append(cat(num(requests.not_sent), lit(" not sent to a provider")))
    return [cat(lit("requests: "), join(parts))]


def uncovered_detail(markers: Sequence[str]) -> List[Md]:
    """Why a cell's markers keep it from covering its row."""
    return [lit(compare.marker_source(marker) + ", so the cell is not covered")
            for marker in UNCOVERING_MARKERS if marker in markers]


def _uncounted_rows(result: CellResult, kept: Uncounted, inputs: Optional[RunInputs]) -> List[Md]:
    parts = ([esc(kept.detail)] if kept.detail else []) + requests_detail(kept.requests, kept.markers)
    detail = join(parts, lit("; ")) if parts else lit(NONE_SHOWN)
    result = replace(result, driver_rc=kept.driver_rc)
    if kept.unreadable is not None:
        what = cat(lit("evidence cannot be read: "), esc(kept.unreadable))
        return [_row(_finding_cells(result, what, lit(NONE_SHOWN), inputs) + [detail])]
    shown = compare.items(result.entry.spec.id, finding_records(kept.findings), kept.markers, kept.learned)
    return [_row(_finding_cells(result, _what(item), _source(item.source), inputs) + [detail]) for item in shown]


def uncounted_section(results: Sequence[CellResult], inputs: Optional[RunInputs]) -> List[Md]:
    rows = [row for r in results if r.uncounted is not None for row in _uncounted_rows(r, r.uncounted, inputs)]
    return _table(UNCOUNTED_HEADING, UNCOUNTED_INTRO, UNCOUNTED_HEADINGS, rows)


def _apart_row(result: CellResult, label: str, what: Md, inputs: Optional[RunInputs]) -> Md:
    spec = result.entry.spec
    detail = esc(result.detail) if result.detail else lit(NONE_SHOWN)
    return _row([esc(spec.id), esc(spec.lane), _harness(spec.driver, None if inputs is None else inputs.harness),
                 _model(result, inputs), esc(spec.case), lit(label), what, detail])


def _apart_rows(result: CellResult, items: Sequence[Item], inputs: Optional[RunInputs]) -> List[Md]:
    rows: List[Md] = []
    labels = sorted({item.apart for item in items if item.apart is not None})
    for label in labels:
        mine = [item for item in items if item.apart == label]
        if label == set_apart.TOOL_SORT:
            lanes = join([esc(lane) for lane in sorted({i.key.lane or "" for i in mine})], lit(", "))
            rows.append(_apart_row(result, label, cat(num(len(mine)), lit(" request findings inside tools on "),
                                                      lanes), inputs))
        else:
            rows += [_apart_row(result, label, _what(item), inputs) for item in mine]
    return rows


def set_apart_section(cells: CellsDiff, results: Sequence[CellResult],
                      inputs: Optional[RunInputs]) -> List[Md]:
    by_id = _by_id(results)
    rows = [row for k in cells.cells if k.apart for row in _apart_rows(_result(by_id, k.cell), k.apart, inputs)]
    lines = [lit("## Findings set apart"), lit(""), lit(SET_APART_INTRO), lit("")]
    if not rows:
        return lines + [lit(NONE_LISTED), lit("")]
    lines += [_row([lit(h) for h in SET_APART_HEADINGS]), _row([lit("---")] * len(SET_APART_HEADINGS))]
    return lines + rows + [lit("")]
