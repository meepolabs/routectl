"""One final outcome per cell, from run.json and the cell's evidence.

Stdlib only. The outcome comes from evidence, never from the runner's exit
code: a cell the rig refused to promote (runner exit 5) still carries a
full health snapshot, and that snapshot is what says whether the wire
check found anything.

Order, first that applies:
  1. A non-terminal cell (PENDING, RUNNING)        INCOMPLETE(not-terminal)
  2. A terminal state other than EXITED            its ledger outcome
  3. EXITED but stopped by a bound (ledger.bound_stopped)
                                                   TIMEOUT / CAP_REACHED /
                                                   INTERRUPTED, from detail
  4. Evidence the reader refuses                   INCOMPLETE(<reason>)
  5. A health row this module cannot read          INCOMPLETE(snapshot-shape)
     A last fidelity line without both counters    INCOMPLETE(artifact-missing)
  6. An upstream refusal (refusal_rules.tsv)       its NOT_RUN / FAILED
  7. Traced ingress lacks the expected one         FAILED(ingress)
  8. Retained loss findings a (lane, path_class) counter does not cover:
     no positive counter, or a counter below them (the rows disagree)
                                                   INCOMPLETE(findings-truncated)
     Every counter at or above its retained findings and one above it
     (the daemon's 128-entry finding ring overflowed, or the health
     panel's status window hid findings)
                                                   FINDING, the retained rows
                                                   plus one per short (lane,
                                                   path_class): leg `unknown`,
                                                   no path, count = counter -
                                                   retained; a short counter
                                                   with a label outside the
                                                   daemon's vocabulary is
                                                   INCOMPLETE(snapshot-shape)
  9. Any loss row or finding, unrepaired rejection, local refusal,
     nonzero rc_parser_unlocalized_total, nonzero
     rc_field_verdicts_learned_total, or any learned_negatives row whose
     verdict is not `verified` (the daemon is fresh per cell, so every
     row was minted by this cell; a verified positive is not a defect,
     and a verdict token this module does not know counts)
                                                   FINDING
 10. The driver exited nonzero or never ran        FAILED(driver)
 11. No clean check with a positive count, or a check that did not
     end clean                                     INCOMPLETE(wire-check)
 12. Otherwise                                     PASS

Completion is separate from the outcome. A session completed only when its
recorded driver exit is 0 (`completed`), and a cell covers its row only when
it ended PASS or FINDING, its session completed and it is known that no wire
check ended `incomplete` (`covers`). A FINDING whose driver failed, or that
has such a check, keeps its outcome and findings and covers nothing. When
only that last fact is missing, whether the cell covers is not known
(`coverage_unknown`), and `covers` is false. A check that ended `loss` or
`budget`, and a refused or skipped shape check, remove no coverage from a
FINDING. With no finding, a check that ended `loss` or `budget` leaves the
cell INCOMPLETE(wire-check) (step 11), because PASS needs every check clean.
A driver exit of 0 does not show that every reply was complete.

Step 11 is why an empty finding set is never read as clean: a cell whose
daemon checked nothing proves nothing.

What a result keeps besides its outcome:
  driver_rc   client_result.json's driver exit, on every cell whose evidence
              was read; None on a cell the ledger decided or whose evidence
              the reader refused
  check_incomplete
              whether a wire check ended `incomplete` with a positive count
              (for example a cut or cancelled reply, or a stream over the
              size limit); None when that is not known: the ledger decided
              the cell, or its evidence was refused
  rig_rc      client_result.json's capture rig exit, kept the same way;
              shown only: a non-zero rig_rc (the rig refused the fixture
              its shape check produced) changes no outcome
  rig_skipped client_result.json's reason the rig did not run (the case's
              pattern cannot appear on that dialect from that driver), or
              empty; shown only, like rig_rc
  provenance  on an unrepaired-rejection finding, the daemon's label for
              where the rejected path came from (PROVENANCES); None on a
              loss finding
  markers     on a FINDING, one per cause that carries no finding row,
              sorted: `local-refusal:<reason>` per refusal reason with a
              positive count (REFUSAL_REASONS), `learned-negative`,
              `parser-unlocalized`, `verdicts-learned`; the overflow
              FINDING of step 8 carries them too. A check that ended
              `loss` is no marker: the daemon counts each of its losses
              in rc_wire_loss_total before it counts the check, with the
              same stamp, so they stand as loss rows (steps 8-9); a loss
              check with no loss counted is never PASS (steps 10-11)
  uncounted   what the evidence of a cell ended by steps 2-3 (once its
              runner started), 6 or 7 holds: its findings and markers, or
              why they cannot be read. Kept apart from `findings` and
              `markers`, so it reaches report.md only: never cells.jsonl,
              a comparison key, a new-finding count or coverage. None on
              every other cell
A provenance or refusal reason outside its replica is a row this module
cannot read (step 5).

Public API
  Finding, Uncounted, CellResult, Context
                                  frozen dataclasses
  classify(entry, cell_dir, ctx)  CellResult
  completed(driver_rc)            whether a session completed
  covers(outcome, driver_rc, check_incomplete)
                                  whether a cell covers its row; the one
                                  definition of coverage
  coverage_unknown(outcome, driver_rc, check_incomplete)
                                  whether only the missing check fact keeps
                                  that from being decided
  is_wire_path(path)              whether a path has the daemon's pointer shape
  LEGS, LEG_UNKNOWN, PATH_CLASSES, REJECTION_CLASS, PARSER_UNLOCALIZED, VERDICTS_LEARNED
  PROVENANCES, REFUSAL_REASONS, MARKER_*
"""

from __future__ import annotations

import os
import re
import sys
from collections import Counter
from dataclasses import dataclass, field, replace
from datetime import datetime, timezone
from typing import Callable, Dict, FrozenSet, Mapping, Optional, Sequence, Tuple

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import evidence  # noqa: E402
import ledger  # noqa: E402
import nofollow  # noqa: E402
import refusal  # noqa: E402
from evidence import CellEvidence, Incomplete, IncompleteReason, UpstreamError  # noqa: E402
from ledger import CellState, Entry, Outcome  # noqa: E402
from legs import NONE_CAPTURED, legs_captured  # noqa: E402

LEGS = ("request", "response")
# The leg of an overflow finding: the counters say how many losses the
# ring dropped, never on which leg.
LEG_UNKNOWN = "unknown"
# Replicas of the daemon's closed labels (routectl-core wire_check);
# test_report welds them to the Rust source. A label outside them makes the
# cell INCOMPLETE rather than a finding under a name nobody reads.
PATH_CLASSES = ("missing", "moved", "changed", "added", "translation_unconsumed")
REJECTION_CLASS = "unrepaired"
# RejectionProvenance::label (wire_check/edits.rs).
PROVENANCES = ("client_unchanged", "client_changed", "routectl_added", "unlocalized", "n_a")
# RefusalReason::as_str (routectl-core/src/refusal_reason.rs).
REFUSAL_REASONS = (
    "cache-breakpoint-cap", "cache-ttl-order", "tool-call-id-missing", "field-type", "previous-response-id",
    "beta-header-cap", "schema-depth", "schema-size", "translation-accounting", "tool-pairing",
    "unrepresentable", "forwarded-bearer-missing", "cloak-relocation", "gemini-seed", "unparseable",
)
CHECK_CLEAN = "clean"
CHECK_INCOMPLETE = "incomplete"
FINDINGS_TRUNCATED = "findings-truncated"
LANE_LABEL_RE = re.compile(r"^(anthropic|chat|responses)->[a-z0-9-]{1,40}$")
# The daemon's sanitized pointer (crates/routectl-core/src/wire_check/path.rs,
# welded by test_report): "" or up to PATH_MAX_DEPTH segments, each `/` and
# a verbatim identifier key, an array index, the wildcard standing for a
# masked key, or a `$`-prefixed schema keyword; at most PATH_MAX_CHARS long.
PATH_MAX_CHARS = 256
PATH_MAX_DEPTH = 8
PATH_KEY_MAX_CHARS = 32
PATH_WILDCARD = "*"
PATH_SCHEMA_SIGIL_KEYWORDS = ("$defs", "$ref")
_PATH_SEGMENT_RE = re.compile(
    r"[A-Za-z_][A-Za-z0-9_-]{0,%d}|0|[1-9][0-9]{0,19}|%s|%s"
    % (PATH_KEY_MAX_CHARS - 1, re.escape(PATH_WILDCARD), "|".join(re.escape(k) for k in PATH_SCHEMA_SIGIL_KEYWORDS)),
    re.ASCII,
)
# The largest count read from a health row. The daemon adds one per event
# within a single cell, far below it, and a JSON reader loses integer
# precision past 2**53.
COUNT_MAX = 2**32
PARSER_UNLOCALIZED = "rc_parser_unlocalized_total"
VERDICTS_LEARNED = "rc_field_verdicts_learned_total"
# The learned_negatives verdict token of a VerifiedWorking positive.
VERDICT_VERIFIED = "verified"
# The causes of a FINDING that carry no finding row.
MARKER_LOCAL_REFUSAL = "local-refusal:"
MARKER_LEARNED_NEGATIVE = "learned-negative"
MARKER_PARSER_UNLOCALIZED = "parser-unlocalized"
MARKER_VERDICTS_LEARNED = "verdicts-learned"
# An EXITED cell carries in its detail the stop the runner made (EXITED(9))
# or the run cap it was the one to record (run-size). Keys are
# ledger.STOP_DETAILS.
STOP_OUTCOMES: Mapping[str, Tuple[Outcome, Optional[str]]] = {
    "timeout": (Outcome.TIMEOUT, None),
    "size": (Outcome.CAP_REACHED, "size"),
    "interrupted": (Outcome.INTERRUPTED, None),
    "run-size": (Outcome.CAP_REACHED, "run-size"),
}


@dataclass(frozen=True)
class Finding:
    lane: str
    leg: str
    path_class: str
    # None only on an overflow finding, which stands for losses whose rows
    # the daemon's ring dropped.
    path: Optional[str]
    count: int = 1
    provenance: Optional[str] = None


@dataclass(frozen=True)
class Uncounted:
    findings: Tuple[Finding, ...] = ()
    markers: Tuple[str, ...] = ()
    # Why the evidence cannot be read; None when it was.
    unreadable: Optional[str] = None
    # Container-sourced, like CellResult.detail.
    detail: Optional[str] = None
    # The exit this evidence records. On a stopped cell CellResult.driver_rc
    # stays None, so the exit is shown and never read as completion.
    driver_rc: Optional[int] = None


@dataclass(frozen=True)
class CellResult:
    entry: Entry
    outcome: Outcome
    reason: Optional[str] = None
    # Container-sourced text (an artifact name, a reader detail, a check
    # summary): escaped wherever it is shown.
    detail: Optional[str] = None
    findings: Tuple[Finding, ...] = ()
    counters: Tuple[Tuple[str, int], ...] = ()
    refused_by: Optional[UpstreamError] = None
    ingress_kinds: Tuple[str, ...] = ()
    legs: Tuple[bool, ...] = NONE_CAPTURED
    driver_rc: Optional[int] = None
    rig_rc: Optional[int] = None
    rig_skipped: str = ""
    markers: Tuple[str, ...] = ()
    uncounted: Optional[Uncounted] = None
    check_incomplete: Optional[bool] = None


COVERING = frozenset({Outcome.PASS, Outcome.FINDING})


def completed(driver_rc: Optional[int]) -> bool:
    return driver_rc == 0


def covers(outcome: Outcome, driver_rc: Optional[int], check_incomplete: Optional[bool]) -> bool:
    """False when check_incomplete is None: coverage is never assumed.
    coverage_unknown tells that case from a cell known not to cover."""
    return outcome in COVERING and completed(driver_rc) and check_incomplete is False


def coverage_unknown(outcome: Outcome, driver_rc: Optional[int], check_incomplete: Optional[bool]) -> bool:
    return outcome in COVERING and completed(driver_rc) and check_incomplete is None


def _no_expiry(_key_dir: str, _name: str) -> Optional[datetime]:
    return None


@dataclass(frozen=True)
class Context:
    rules: Tuple[refusal.Rule, ...]
    bedrock_lanes: FrozenSet[str]
    key_dir: Optional[str] = None
    key_expiry: Callable[[str, str], Optional[datetime]] = field(default=_no_expiry)


def is_wire_path(path: str) -> bool:
    if path == "":
        return True
    if len(path) > PATH_MAX_CHARS or not path.startswith("/"):
        return False
    segments = path[1:].split("/")
    return len(segments) <= PATH_MAX_DEPTH and all(_PATH_SEGMENT_RE.fullmatch(seg) for seg in segments)


class _Shape(Exception):
    """A health row this module cannot read."""


class _Unreadable(Exception):
    """Evidence whose findings cannot be trusted; carries reason and detail."""

    def __init__(self, reason: str, detail: Optional[str]) -> None:
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


def _str_field(row: object, key: str) -> str:
    value = row.get(key) if isinstance(row, dict) else None
    if not isinstance(value, str):
        raise _Shape(key)
    return value


def _count_field(row: object, key: str) -> int:
    value = row.get(key) if isinstance(row, dict) else None
    if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= COUNT_MAX:
        raise _Shape(key)
    return value


def _labelled(row: object) -> Tuple[str, str, str]:
    lane, leg, path = _str_field(row, "lane"), _str_field(row, "leg"), _str_field(row, "path")
    if not LANE_LABEL_RE.fullmatch(lane):
        raise _Shape("lane")
    if leg not in LEGS:
        raise _Shape("leg")
    if not is_wire_path(path):
        raise _Shape("path")
    return lane, leg, path


def _loss_finding(row: object) -> Finding:
    lane, leg, path = _labelled(row)
    path_class = _str_field(row, "path_class")
    if path_class not in PATH_CLASSES:
        raise _Shape("path_class")
    return Finding(lane, leg, path_class, path)


def _rejection(row: object) -> Finding:
    lane, leg, path = _labelled(row)
    provenance = _str_field(row, "provenance")
    if provenance not in PROVENANCES:
        raise _Shape("provenance")
    return Finding(lane, leg, REJECTION_CLASS, path, provenance=provenance)


def _refusal_reason(row: object) -> Tuple[str, int]:
    count = _count_field(row, "count")
    reason = _str_field(row, "reason")
    if reason not in REFUSAL_REASONS:
        raise _Shape("reason")
    return reason, count


@dataclass(frozen=True)
class _Rows:
    findings: Tuple[Finding, ...]
    losses: int
    # rc_wire_loss_total per (lane, path_class).
    loss_counts: Tuple[Tuple[Tuple[str, str], int], ...]
    # The reasons of local_refusals rows with a positive count, sorted.
    local_refusals: Tuple[str, ...]
    checks: Tuple[Tuple[str, int], ...]
    # learned_negatives rows whose verdict is not VERDICT_VERIFIED.
    learned: int


def _list(container: Mapping[str, object], key: str) -> list:
    value = container.get(key)
    if not isinstance(value, list):
        raise _Shape(key)
    return value


def _rows(ev: CellEvidence) -> _Rows:
    wc = ev.wire_check
    findings = [_loss_finding(r) for r in _list(wc, "loss_findings")]
    findings += [_rejection(r) for r in _list(wc, "unrepaired_rejections")]
    verdicts = [_str_field(row, "verdict") for row in _list(ev.health, "learned_negatives")]
    refusals = [_refusal_reason(r) for r in _list(wc, "local_refusals")]
    loss_counts: Dict[Tuple[str, str], int] = {}
    for row in _list(wc, "loss"):
        key = (_str_field(row, "lane"), _str_field(row, "path_class"))
        if key in loss_counts:
            raise _Shape("loss")
        loss_counts[key] = _count_field(row, "count")
    return _Rows(
        findings=tuple(findings),
        losses=sum(loss_counts.values()),
        loss_counts=tuple(sorted(loss_counts.items())),
        local_refusals=tuple(sorted({reason for reason, count in refusals if count > 0})),
        checks=tuple((_str_field(r, "outcome"), _count_field(r, "count")) for r in _list(wc, "checks")),
        learned=sum(1 for verdict in verdicts if verdict != VERDICT_VERIFIED),
    )


def _overflow(rows: _Rows) -> Optional[Tuple[Finding, ...]]:
    """The findings the daemon's ring dropped, one per (lane, path_class)
    whose loss counter is above its retained loss findings; None when the
    rows disagree. The daemon counts each loss and keeps its finding in a
    ring of the newest 128 per kind, so a counter may run past its
    retained findings; a retained (lane, path_class) with no positive
    counter, or a counter below its retained findings, cannot happen on
    an overflow and means the rows cannot be attributed."""
    retained = Counter((f.lane, f.path_class) for f in rows.findings if f.path_class != REJECTION_CLASS)
    counted = {key: count for key, count in rows.loss_counts if count > 0}
    if any(counted.get(key, 0) < n for key, n in retained.items()):
        return None
    short = [(key, count - retained[key]) for key, count in counted.items() if count > retained[key]]
    for (lane, path_class), _ in short:
        if not LANE_LABEL_RE.fullmatch(lane):
            raise _Shape("lane")
        if path_class not in PATH_CLASSES:
            raise _Shape("path_class")
    return tuple(Finding(lane, LEG_UNKNOWN, path_class, None, n) for (lane, path_class), n in sorted(short))


def _cell_end(cell_dir: str) -> Optional[datetime]:
    """When the evidence writer finished: client_result.json's mtime."""
    try:
        dir_fd = nofollow.open_dir(os.path.join(cell_dir, evidence.EVIDENCE_DIRNAME))
    except nofollow.DirRefused:
        return None
    try:
        info = os.stat(evidence.RESULT_NAME, dir_fd=dir_fd, follow_symlinks=False)
    except OSError:
        return None
    finally:
        os.close(dir_fd)
    # The container sets this mtime; one past year 9999 has no datetime.
    try:
        return _utc_from_timestamp(info.st_mtime)
    except (OSError, OverflowError, ValueError):
        return None


def _utc_from_timestamp(seconds: float) -> datetime:
    return datetime.fromtimestamp(seconds, tz=timezone.utc)


def _key_expired(entry: Entry, cell_dir: str, ctx: Context) -> Callable[[], bool]:
    def check() -> bool:
        if ctx.key_dir is None or entry.spec.key_file is None:
            return False
        expiry = ctx.key_expiry(ctx.key_dir, entry.spec.key_file)
        end = _cell_end(cell_dir)
        return expiry is not None and end is not None and end >= expiry

    return check


def _ledger_outcome(entry: Entry) -> Optional[CellResult]:
    if entry.state in (CellState.PENDING, CellState.RUNNING):
        return CellResult(entry, Outcome.INCOMPLETE, "not-terminal")
    fixed = ledger.terminal_outcome(entry)
    if fixed is not None:
        return CellResult(entry, fixed, entry.reason, detail=entry.detail)
    if ledger.bound_stopped(entry):
        outcome, reason = STOP_OUTCOMES.get(entry.detail or "", (Outcome.INCOMPLETE, "bound-stopped"))
        return CellResult(entry, outcome, reason, detail=entry.detail)
    return None


def _markers(rows: _Rows, counters: Mapping[str, int]) -> Tuple[str, ...]:
    causes = [MARKER_LOCAL_REFUSAL + reason for reason in rows.local_refusals]
    flagged = (
        (MARKER_LEARNED_NEGATIVE, rows.learned),
        (MARKER_PARSER_UNLOCALIZED, counters[PARSER_UNLOCALIZED]),
        (MARKER_VERDICTS_LEARNED, counters[VERDICTS_LEARNED]),
    )
    causes += [marker for marker, present in flagged if present]
    return tuple(sorted(causes))


def _retained_losses(rows: _Rows) -> int:
    return sum(1 for f in rows.findings if f.path_class != REJECTION_CLASS)


def _loss_summary(rows: _Rows) -> str:
    return f"{rows.losses} losses counted, {_retained_losses(rows)} findings retained (ring or window)"


def _overflow_summary(rows: _Rows) -> str:
    return f"{_retained_losses(rows)} of {rows.losses} losses detailed (finding ring or status window)"


def _check_summary(checks: Sequence[Tuple[str, int]]) -> str:
    if not checks:
        return "no checks ran"
    return ", ".join(f"{outcome} {count}" for outcome, count in checks)


def _check_incomplete(rows: _Rows) -> bool:
    return any(outcome == CHECK_INCOMPLETE and count > 0 for outcome, count in rows.checks)


def _usable_rows(ev: CellEvidence) -> _Rows:
    try:
        rows = _rows(ev)
    except _Shape as shape:
        raise _Unreadable(IncompleteReason.SNAPSHOT_SHAPE.value, f"health.json {shape}") from None
    if PARSER_UNLOCALIZED not in ev.fidelity_counters or VERDICTS_LEARNED not in ev.fidelity_counters:
        raise _Unreadable(IncompleteReason.ARTIFACT_MISSING.value, "fidelity.log counters")
    return rows


def _all_findings(rows: _Rows) -> Tuple[Tuple[Finding, ...], Optional[str]]:
    """The retained findings plus the overflow ones, and the overflow's
    summary when there is one."""
    try:
        overflow = _overflow(rows)
    except _Shape as shape:
        raise _Unreadable(IncompleteReason.SNAPSHOT_SHAPE.value, f"health.json {shape}") from None
    if overflow is None:
        raise _Unreadable(FINDINGS_TRUNCATED, _loss_summary(rows))
    return rows.findings + overflow, _overflow_summary(rows) if overflow else None


def _uncounted(ev: CellEvidence) -> Uncounted:
    try:
        rows = _usable_rows(ev)
        findings, detail = _all_findings(rows)
    except _Unreadable as bad:
        return Uncounted(unreadable=bad.reason, detail=bad.detail, driver_rc=ev.driver_rc)
    return Uncounted(findings=findings, markers=_markers(rows, ev.fidelity_counters), detail=detail,
                     driver_rc=ev.driver_rc)


def _incomplete_detail(read: Incomplete) -> Optional[str]:
    return " ".join(p for p in (read.artifact, read.detail) if p) or None


def _stopped_uncounted(cell_dir: str) -> Uncounted:
    read = evidence.read_cell(cell_dir)
    if isinstance(read, Incomplete):
        return Uncounted(unreadable=read.reason.value, detail=_incomplete_detail(read))
    return _uncounted(read)


def _from_evidence(base: CellResult, cell_dir: str, ev: CellEvidence, ctx: Context) -> CellResult:
    counters = ev.fidelity_counters
    base = replace(base, counters=tuple(sorted(counters.items())), ingress_kinds=ev.ingress_kinds,
                   driver_rc=ev.driver_rc, rig_rc=ev.rig_rc, rig_skipped=ev.rig_skipped)
    try:
        rows = _usable_rows(ev)
    except _Unreadable as bad:
        return replace(base, reason=bad.reason, detail=bad.detail)
    base = replace(base, check_incomplete=_check_incomplete(rows))
    entry = base.entry
    bedrock = entry.spec.lane in ctx.bedrock_lanes
    hit = refusal.first_match(ctx.rules, entry.spec.lane, bedrock, ev.upstream_errors,
                              _key_expired(entry, cell_dir, ctx))
    if hit is not None:
        rule, error = hit
        return replace(base, outcome=rule.outcome, reason=rule.reason, refused_by=error,
                       uncounted=_uncounted(ev))
    if entry.spec.expected_ingress not in ev.ingress_kinds:
        return replace(base, outcome=Outcome.FAILED, reason="ingress", uncounted=_uncounted(ev))
    try:
        findings, detail = _all_findings(rows)
    except _Unreadable as bad:
        return replace(base, reason=bad.reason, detail=bad.detail)
    markers = _markers(rows, counters)
    if findings or markers:
        return replace(base, outcome=Outcome.FINDING, findings=findings, detail=detail, markers=markers)
    if not completed(ev.driver_rc):
        return replace(base, outcome=Outcome.FAILED, reason="driver")
    clean_runs = sum(count for outcome, count in rows.checks if outcome == CHECK_CLEAN)
    if clean_runs == 0 or any(outcome != CHECK_CLEAN for outcome, _ in rows.checks):
        return replace(base, reason="wire-check", detail=_check_summary(rows.checks))
    return replace(base, outcome=Outcome.PASS)


def classify(entry: Entry, cell_dir: str, ctx: Context) -> CellResult:
    fixed = _ledger_outcome(entry)
    if fixed is not None:
        if ledger.bound_stopped(entry) and ledger.ran(entry):
            return replace(fixed, uncounted=_stopped_uncounted(cell_dir))
        return fixed
    base = CellResult(entry, Outcome.INCOMPLETE, legs=legs_captured(cell_dir, entry.spec))
    read = evidence.read_cell(cell_dir)
    if isinstance(read, Incomplete):
        return replace(base, reason=read.reason.value, detail=_incomplete_detail(read))
    return _from_evidence(base, cell_dir, read, ctx)
