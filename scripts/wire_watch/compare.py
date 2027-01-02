"""Compare a run with a baseline run: what changed between the two.

Stdlib only, pure: no file, no clock, no logging. Callers load both runs
(ledger.from_json over each run.json) and render the result; nothing here
decides a status, a block or a pass.

The comparison has two halves.

Inputs: what each run was given, from the two recorded ledger.RunInputs.
`diff_inputs` lists models new, gone, tier changed and upstream changed,
keyed by (lane, nickname) from `inputs.models`, and each harness pin and
compiled client version that changed, as old -> new, and the case files and
lane configs both runs recorded with another digest. A run records only the
files its own cells use, so a name one side lacks is no edit; when a side
recorded no digests (schema 2) the edits are not known, None. A version
or file change never splits a cell: cells still match by cell id. A (lane, nickname)
whose upstream changed is a different model under the same name, so it is
put in `baseline_less`: its cells get no baseline.

Cells: what each run's cells did, from two sequences of cells_record
Records matched by cell id. `finding_keys` keys a record by presence:
one key per distinct (cell id, wire lane label, leg, path_class, path with
every all-digit segment written `N`, and for a rejection its source, which
says who caused it), one per learned verdict (capability, value and verdict)
and one per marker (a FINDING cause with no row). The cell id is part of the key, so a finding already present
in one baseline cell cannot hide the same finding newly present in
another. A finding's count is never part of it. `compare_cells` lists:
  newly broken  a current cell carrying a key no baseline record has, or
                a cell covered in the baseline that ran now and is not
                covered: FAILED, TIMEOUT, CAP_REACHED, INTERRUPTED,
                INCOMPLETE, or a FINDING that does not cover (its session
                did not complete, a wire check did not finish, a request
                ended in network-error, or none was answered), even when
                that finding is
                standing; and the same cell when the baseline's
                coverage is not known, or when only markers the baseline
                could not record keep it from covering
  newly fixed   a baseline FINDING or FAILED cell that is now PASS
  new, gone     cell ids in only the current or only the baseline run
  not run now   the baseline-covered cells now NOT_RUN, each with its reason,
                and apart from them the count of those whose baseline
                coverage is not known
  failing       cells that ran now without being covered and are not newly
                broken: the baseline did not cover them either (or did not
                hold them, or their model changed), so no coverage was lost
  per cell      every current cell with a key: its new and standing keys,
                and one item per raw finding, marker or learned verdict
                behind them
  set apart     per cell, the raw findings the caller's `apart` predicate
                labels (the report shows them on their own):
                never a key, so never new, standing or newly broken; a
                cell whose every other key is standing, or that has none,
                reads as carrying no new key. `apart_unheld` holds those
                whose key the baseline cell did not hold, all of them
                when the cell has no baseline
Covered is classify.covers on both sides. A cell covered in neither run is
not lost coverage. A baseline FINDING that would cover but
whose record could not say whether a check ended incomplete
(cells_record.SCHEMA_V1) is neither covered nor uncovered: its coverage is
not known.

Cause change: when the baseline cell held a rejection at the same place
(lane, leg, normalized path) with another source, or a verdict on the same
capability with another value or verdict, the item is new and `earlier`
holds the baseline's items there.

A cell whose (lane, nickname) is in `baseline_less` is compared as if the
baseline did not hold it: every key is new, and it is never newly fixed
and never counted as lost coverage. With no baseline every key is new,
only key-carrying cells are newly broken, and no cell is new or gone.

Every new item of a newly broken cell carries its own Change, and the cell
one for its coverage (for its items when it lost none). An item with
`earlier` is a REGRESSION, else one the baseline's record could not hold is
NOT_RECORDED, else it takes the label the baseline's coverage gives:
  REGRESSION     the baseline covered the cell and did not record this
                 finding, or covered it where this run did not; or the
                 baseline recorded another cause at the item's place,
                 whichever run covered the cell and whatever the baseline's
                 schema
  FIRST_COVERAGE the baseline ran but did not cover the cell (or did not
                 hold it), and this run covers it
  NOT_COVERED    neither run covers it
  UNKNOWN        the baseline's coverage of the cell is not known, whatever
                 this run did
  NOT_RECORDED   the baseline's record could not hold this item
                 (cells_record.Record.unrecorded), whatever its coverage of
                 the cell; for the cell, only such markers keep it from
                 covering, so it is not covered now and not lost coverage
  NO_BASELINE    no baseline run, or a model in `baseline_less`
Without a changed cause, a baseline that did not cover a cell never makes a
REGRESSION, whatever its driver's exit: the record of a refused session keeps
none of its findings. A REGRESSION says what the baseline recorded, not what
was absent: a baseline that recorded only an overflow count has no paths to
compare with.

Every new item, and every cell broken by lost coverage, names one closed
source: a finding's own record source; `routectl refused locally
(<reason>)` for a local-refusal marker; `harness failed` for FAILED(driver)
and FAILED(ingress); for a request-error marker, `the reply was cut off or
never arrived` when its class is network-error, else `a request failed at the
client (<class>)`; `a request was not sent to a provider` for
`request-not-sent`; `a wire check had no whole reply to compare` and `a wire
check stopped at its size limit` for the two unfinished-check markers; `no
request of the session was answered` for `no-request-answered`. A
FINDING with exit 0 that does not cover takes the source of the first
classify.UNCOVERING_MARKERS it carries;
`session did not complete` for a FINDING without a
driver exit of 0, which can follow from routectl's own refusal or an
upstream rejection as well as from the harness; `rig` for TIMEOUT,
CAP_REACHED, INTERRUPTED and any other INCOMPLETE; otherwise `unknown`.

The inputs must be schema 2 or later (harness, compiled clients and models
recorded) and hold each (lane, nickname) once; the cells must hold each id
once, and with a non-empty `baseline_less` each id must be a matrix cell
id; otherwise CompareError.

Public API
  CompareError                 refusal: inputs this module cannot compare
  ModelChange                  one (lane, nickname) whose tier or upstream
                               changed, old -> new
  VersionChange                one harness pin or compiled client version
                               that changed, old -> new
  InputsDiff                   the inputs half; every tuple sorted, empty
                               when nothing changed
  diff_inputs(baseline, current)
                               InputsDiff of current against baseline
  FindingKey                   one key; marker keys carry only cell and
                               marker, learned keys only cell and learned
  Item                         one raw finding, marker or learned verdict
                               under a key, with its source
  CellKeys                     one current cell's new and standing keys
  Change                       a newly broken cell's label against the
                               baseline
  BrokenCell, FixedCell        one newly broken / newly fixed cell
  NotRunCell, FailingCell      one cell of not run now / failing
  CellsDiff                    the cells half
  items(cell, findings, markers, learned, label=None)
                               the sorted Items of one cell's findings,
                               markers and learned verdicts
  finding_keys(record)         frozenset of FindingKey
  normalized_path(path)        path with all-digit segments as `N`
  cell_model(cell_id)          (lane, nickname) of a matrix cell id
  compare_cells(current, baseline, baseline_less, apart=None)
                               CellsDiff; baseline None = every key new;
                               apart(record, finding) gives a finding's
                               set-apart label or None
  Apart                        the predicate type compare_cells takes
  SOURCE_* constants           the closed sources this module adds
"""

from __future__ import annotations

import enum
from dataclasses import dataclass, replace
from typing import Callable, Dict, FrozenSet, Iterable, List, Mapping, Optional, Sequence, Tuple, TypeVar

from cells_record import UNRECORDED_LEARNED, FindingRecord, Record
from classify import (COVERING, MARKER_CHECK_BUDGET, MARKER_CHECK_INCOMPLETE, MARKER_LOCAL_REFUSAL,
                      MARKER_NETWORK_ERROR, MARKER_NOT_SENT, MARKER_REQUEST_ERROR, MARKER_UNANSWERED, REJECTION_CLASS,
                      UNCOVERING_MARKERS, LearnedVerdict, completed, covers, learned_order)
from harness_summary import HARNESS_LABELS, PRESENTED_CLIENTS
from ledger import CONNECTION_MODES, CompiledClients, HarnessPins, ModelRow, Outcome, RunInputs

ModelKey = Tuple[str, str]
Apart = Callable[[Record, FindingRecord], Optional[str]]
_X = TypeVar("_X")


class CompareError(Exception):
    """`reason` is a fixed word for a log; the message can quote an input."""

    def __init__(self, reason: str, message: str) -> None:
        super().__init__(message)
        self.reason = reason


@dataclass(frozen=True)
class ModelChange:
    lane: str
    nickname: str
    old: str
    new: str


@dataclass(frozen=True)
class VersionChange:
    """name is the ledger field (`hermes_commit`); label is how
    harness_summary shows it (`hermes commit`, `Claude Code`)."""

    name: str
    label: str
    old: str
    new: str


@dataclass(frozen=True)
class InputsDiff:
    models_new: Tuple[ModelRow, ...]
    models_gone: Tuple[ModelRow, ...]
    tier_changed: Tuple[ModelChange, ...]
    upstream_changed: Tuple[ModelChange, ...]
    harness: Tuple[VersionChange, ...]
    compiled_clients: Tuple[VersionChange, ...]
    baseline_less: FrozenSet[ModelKey]
    # Names of the files edited since the baseline; None = not known.
    case_files: Optional[Tuple[str, ...]]
    lane_configs: Optional[Tuple[str, ...]]


def _models_by_key(inputs: RunInputs, side: str) -> Dict[ModelKey, ModelRow]:
    if inputs.models is None:
        raise CompareError(f"{side}-no-models", f"{side} inputs record no models (schema 1)")
    by_key: Dict[ModelKey, ModelRow] = {}
    for row in inputs.models:
        key = (row.lane, row.nickname)
        if key in by_key:
            raise CompareError(f"{side}-model-twice",
                               f"{side} inputs list lane {row.lane} nickname {row.nickname} twice")
        by_key[key] = row
    return by_key


def _changed_field(
    baseline: Dict[ModelKey, ModelRow], current: Dict[ModelKey, ModelRow], field: str,
) -> Tuple[ModelChange, ...]:
    out = []
    for key in sorted(baseline.keys() & current.keys()):
        old, new = getattr(baseline[key], field), getattr(current[key], field)
        if old != new:
            out.append(ModelChange(lane=key[0], nickname=key[1], old=old, new=new))
    return tuple(out)


def _changed_versions(
    baseline: object, current: object, labels: Tuple[Tuple[str, str], ...],
) -> Tuple[VersionChange, ...]:
    out = []
    for name, label in labels:
        old, new = getattr(baseline, name), getattr(current, name)
        if old != new:
            out.append(VersionChange(name=name, label=label, old=old, new=new))
    return tuple(out)


def _harness(inputs: RunInputs, side: str) -> HarnessPins:
    if inputs.harness is None:
        raise CompareError(f"{side}-no-harness-pins", f"{side} inputs record no harness pins (schema 1)")
    return inputs.harness


def _compiled(inputs: RunInputs, side: str) -> CompiledClients:
    if inputs.compiled_clients is None:
        raise CompareError(f"{side}-no-compiled-clients", f"{side} inputs record no compiled clients (schema 1)")
    return inputs.compiled_clients


def _edited(baseline: Optional[Mapping[str, str]], current: Optional[Mapping[str, str]]) -> Optional[Tuple[str, ...]]:
    if baseline is None or current is None:
        return None
    return tuple(sorted(name for name in baseline.keys() & current.keys() if baseline[name] != current[name]))


def diff_inputs(baseline: RunInputs, current: RunInputs) -> InputsDiff:
    old_models = _models_by_key(baseline, "baseline")
    new_models = _models_by_key(current, "current")
    upstream_changed = _changed_field(old_models, new_models, "upstream")
    return InputsDiff(
        models_new=tuple(new_models[key] for key in sorted(new_models.keys() - old_models.keys())),
        models_gone=tuple(old_models[key] for key in sorted(old_models.keys() - new_models.keys())),
        tier_changed=_changed_field(old_models, new_models, "tier"),
        upstream_changed=upstream_changed,
        harness=_changed_versions(_harness(baseline, "baseline"), _harness(current, "current"), HARNESS_LABELS),
        compiled_clients=_changed_versions(
            _compiled(baseline, "baseline"), _compiled(current, "current"), PRESENTED_CLIENTS,
        ),
        baseline_less=frozenset((change.lane, change.nickname) for change in upstream_changed),
        case_files=_edited(baseline.case_files, current.case_files),
        lane_configs=_edited(baseline.lane_configs, current.lane_configs),
    )


# --- cells -----------------------------------------------------------------

SOURCE_LOCAL_REFUSAL = "routectl refused locally ({})"
SOURCE_HARNESS = "harness failed"
SOURCE_SESSION = "session did not complete"
SOURCE_CHECK = "a wire check had no whole reply to compare"
SOURCE_BUDGET = "a wire check stopped at its size limit"
SOURCE_CUT = "the reply was cut off or never arrived"
SOURCE_REQUEST_ERROR = "a request failed at the client ({})"
SOURCE_NOT_SENT = "a request was not sent to a provider"
SOURCE_UNANSWERED = "no request of the session was answered"
SOURCE_RIG = "rig"
SOURCE_UNKNOWN = "unknown"
INDEX_SEGMENT = "N"

FIXABLE = frozenset({Outcome.FINDING, Outcome.FAILED})
RIG_OUTCOMES = frozenset({Outcome.TIMEOUT, Outcome.CAP_REACHED, Outcome.INTERRUPTED, Outcome.INCOMPLETE})
HARNESS_REASONS = frozenset({"driver", "ingress"})
MARKER_SOURCES: Mapping[str, str] = {
    MARKER_NETWORK_ERROR: SOURCE_CUT,
    MARKER_CHECK_INCOMPLETE: SOURCE_CHECK,
    MARKER_CHECK_BUDGET: SOURCE_BUDGET,
    MARKER_NOT_SENT: SOURCE_NOT_SENT,
    MARKER_UNANSWERED: SOURCE_UNANSWERED,
}


class Change(str, enum.Enum):
    REGRESSION = "regression"
    FIRST_COVERAGE = "first coverage"
    NOT_COVERED = "not covered in the baseline or now"
    UNKNOWN = "baseline completion not known"
    NOT_RECORDED = "the baseline could not record this"
    NO_BASELINE = "no baseline to compare with"


@dataclass(frozen=True)
class FindingKey:
    """A finding key carries lane, leg, path_class and the normalized path
    (None only at leg unknown), and on a rejection its source as `cause`; a
    marker key carries only cell and marker, a learned key only cell and
    learned."""

    cell: str
    lane: Optional[str] = None
    leg: Optional[str] = None
    path_class: Optional[str] = None
    path: Optional[str] = None
    marker: Optional[str] = None
    cause: Optional[str] = None
    learned: Optional[LearnedVerdict] = None


@dataclass(frozen=True)
class Item:
    """One raw finding, one marker or one learned verdict under its key.
    Several raw findings can share a key: paths differing only at an array
    index."""

    key: FindingKey
    finding: Optional[FindingRecord]
    marker: Optional[str]
    source: str
    # The set-apart label, when the caller's predicate gave one.
    apart: Optional[str] = None
    # Set on a newly broken cell's new items: its label, and the baseline's
    # items at the same place with another cause.
    change: Optional[Change] = None
    earlier: Tuple[Item, ...] = ()


@dataclass(frozen=True)
class CellKeys:
    cell: str
    outcome: Outcome
    new: Tuple[Item, ...]
    standing: Tuple[Item, ...]
    apart: Tuple[Item, ...] = ()
    # Those of `apart` the baseline cell did not hold.
    apart_unheld: Tuple[Item, ...] = ()

    @property
    def new_keys(self) -> FrozenSet[FindingKey]:
        return frozenset(item.key for item in self.new)

    @property
    def standing_keys(self) -> FrozenSet[FindingKey]:
        return frozenset(item.key for item in self.standing)


@dataclass(frozen=True)
class BrokenCell:
    """was is the baseline outcome, None when the cell has no baseline.
    lost_coverage is the cell's source when it was covered in the baseline
    and ran now without being covered, else None; uncovered_now is that
    source when the baseline's coverage is not known instead, or when only
    markers the baseline could not record keep the cell from covering.
    change is the label of that coverage, and without either the label its
    new items share."""

    cell: str
    outcome: Outcome
    reason: Optional[str]
    was: Optional[Outcome]
    new: Tuple[Item, ...]
    lost_coverage: Optional[str]
    change: Change
    uncovered_now: Optional[str] = None


@dataclass(frozen=True)
class FixedCell:
    cell: str
    was: Outcome
    was_reason: Optional[str]


@dataclass(frozen=True)
class NotRunCell:
    """A cell the baseline covered (its outcome `was`), now NOT_RUN."""

    cell: str
    was: Outcome
    reason: Optional[str]


@dataclass(frozen=True)
class FailingCell:
    """was is the baseline outcome, None when the baseline did not hold the
    cell or, with no_baseline, when its model changed."""

    cell: str
    was: Optional[Outcome]
    was_reason: Optional[str]
    outcome: Outcome
    reason: Optional[str]
    source: str
    no_baseline: bool = False


@dataclass(frozen=True)
class CellsDiff:
    """Every tuple in current run order (gone: baseline run order)."""

    newly_broken: Tuple[BrokenCell, ...]
    newly_fixed: Tuple[FixedCell, ...]
    cells_new: Tuple[str, ...]
    cells_gone: Tuple[str, ...]
    not_run_now: Tuple[NotRunCell, ...]
    failing: Tuple[FailingCell, ...]
    cells: Tuple[CellKeys, ...]
    # Cells now NOT_RUN whose baseline coverage is not known; never in
    # not_run_now.
    not_run_unknown: int = 0


def normalized_path(path: str) -> str:
    return "/".join(INDEX_SEGMENT if seg.isdigit() else seg for seg in path.split("/"))


def cell_model(cell_id: str) -> ModelKey:
    """(lane, nickname) of `driver.lane.mode.nickname.case` (matrix.cell_id).
    Only the lane may hold a dot, so the mode is found from the right."""
    parts = cell_id.split(".")
    if len(parts) not in (5, 6) or parts[-3] not in CONNECTION_MODES or not all(parts):
        raise CompareError("cell-id", f"cell id {cell_id!r} is not driver.lane.mode.nickname.case")
    return ".".join(parts[1:-3]), parts[-2]


def _finding_item(cell: str, f: FindingRecord, apart: Optional[str] = None) -> Item:
    path = None if f.path is None else normalized_path(f.path)
    key = FindingKey(cell=cell, lane=f.lane, leg=f.leg, path_class=f.path_class, path=path,
                     cause=f.source if f.path_class == REJECTION_CLASS else None)
    return Item(key=key, finding=f, marker=None, source=f.source, apart=apart)


def marker_source(marker: str) -> str:
    if marker.startswith(MARKER_LOCAL_REFUSAL):
        return SOURCE_LOCAL_REFUSAL.format(marker[len(MARKER_LOCAL_REFUSAL):])
    if marker in MARKER_SOURCES:
        return MARKER_SOURCES[marker]
    if marker.startswith(MARKER_REQUEST_ERROR):
        return SOURCE_REQUEST_ERROR.format(marker[len(MARKER_REQUEST_ERROR):])
    return SOURCE_UNKNOWN


def _marker_item(cell: str, marker: str) -> Item:
    return Item(key=FindingKey(cell=cell, marker=marker), finding=None, marker=marker,
                source=marker_source(marker))


def _learned_item(cell: str, learned: LearnedVerdict) -> Item:
    return Item(key=FindingKey(cell=cell, learned=learned), finding=None, marker=None, source=SOURCE_UNKNOWN)


def _covers(record: Record, markers: Sequence[str]) -> bool:
    return covers(record.outcome, record.driver_rc, markers)


def _coverage_unknown(record: Record) -> bool:
    """No other marker a record leaves out makes its coverage unknown: a
    baseline is judged by what it did record."""
    return MARKER_CHECK_INCOMPLETE in record.unrecorded and _covers(record, record.markers)


def _covered(record: Record) -> bool:
    return _covers(record, record.markers) and not _coverage_unknown(record)


def cell_source(record: Record, markers: Sequence[str]) -> str:
    """The source of a cell that is broken by its outcome or by one of
    `markers`, not by a finding."""
    if record.outcome is Outcome.FAILED and record.reason in HARNESS_REASONS:
        return SOURCE_HARNESS
    if record.outcome in COVERING and not completed(record.driver_rc):
        return SOURCE_SESSION
    uncovering = next((m for m in UNCOVERING_MARKERS if m in markers), None)
    if uncovering is not None:
        return marker_source(uncovering)
    if record.outcome in RIG_OUTCOMES:
        return SOURCE_RIG
    return SOURCE_UNKNOWN


def _item_order(item: Item) -> Tuple[object, ...]:
    k, f = item.key, item.finding
    learned = ("", False, "", "") if k.learned is None else learned_order(k.learned)
    return (k.marker is not None, k.marker or "", k.learned is not None, learned, k.lane or "", k.leg or "",
            k.path_class or "", k.path is None, k.path or "", "" if f is None or f.path is None else f.path,
            item.source)


def items(cell: str, findings: Sequence[FindingRecord], markers: Sequence[str],
          learned: Sequence[LearnedVerdict],
          label: Optional[Callable[[FindingRecord], Optional[str]]] = None) -> Tuple[Item, ...]:
    out = [_finding_item(cell, f, None if label is None else label(f)) for f in findings]
    out += [_marker_item(cell, m) for m in markers] + [_learned_item(cell, v) for v in learned]
    return tuple(sorted(out, key=_item_order))


def _items(record: Record, apart: Optional[Apart] = None) -> Tuple[Item, ...]:
    label = None if apart is None else lambda f: apart(record, f)
    return items(record.id, record.findings, record.markers, record.learned, label)


def finding_keys(record: Record) -> FrozenSet[FindingKey]:
    return frozenset(item.key for item in _items(record))


def _by_id(records: Sequence[Record], side: str) -> Dict[str, Record]:
    out: Dict[str, Record] = {}
    for record in records:
        if record.id in out:
            raise CompareError(f"{side}-cell-twice", f"{side} cells list {record.id} twice")
        out[record.id] = record
    return out


def _has_no_baseline(cell: str, baseline: Optional[Mapping[str, Record]], baseline_less: FrozenSet[ModelKey]) -> bool:
    return baseline is None or (bool(baseline_less) and cell_model(cell) in baseline_less)


def _baselines(
    current: Sequence[Record], baseline: Optional[Mapping[str, Record]], baseline_less: FrozenSet[ModelKey],
) -> Dict[str, Record]:
    """The baseline record each current cell is compared with; a cell with
    none (no baseline, a new id, a model changed) is absent."""
    if baseline is None:
        return {}
    return {
        r.id: baseline[r.id] for r in current
        if r.id in baseline and not _has_no_baseline(r.id, baseline, baseline_less)
    }


def _known_keys(matched: Mapping[str, Record]) -> FrozenSet[FindingKey]:
    """Every key of the baseline records a current cell is compared with.
    One set for the whole run: the cell id inside each key is what keeps a
    key standing in one cell from covering the same finding in another."""
    return frozenset(key for record in matched.values() for key in finding_keys(record))


def _cell_keys(record: Record, known: FrozenSet[FindingKey], apart: Optional[Apart]) -> CellKeys:
    every = _items(record, apart)
    keyed = [i for i in every if i.apart is None]
    apart_items = tuple(i for i in every if i.apart is not None)
    return CellKeys(cell=record.id, outcome=record.outcome,
                    new=tuple(i for i in keyed if i.key not in known),
                    standing=tuple(i for i in keyed if i.key in known),
                    apart=apart_items, apart_unheld=tuple(i for i in apart_items if i.key not in known))


def _change(record: Record, was: Optional[Record], no_baseline: bool) -> Change:
    if no_baseline:
        return Change.NO_BASELINE
    if was is not None and _coverage_unknown(was):
        return Change.UNKNOWN
    if was is not None and _covered(was):
        return Change.REGRESSION
    return Change.FIRST_COVERAGE if _covered(record) else Change.NOT_COVERED


def _place(item: Item) -> Optional[Tuple[object, ...]]:
    """Where a cause can change: a rejection's lane, leg and path, or a
    learned capability. None on any other item."""
    if item.key.learned is not None:
        return (item.key.learned.capability,)
    if item.key.cause is not None:
        return (item.key.lane, item.key.leg, item.key.path)
    return None


def _earlier(item: Item, was: Optional[Record]) -> Tuple[Item, ...]:
    place = _place(item)
    if was is None or place is None:
        return ()
    at_place = {old.key: old for old in _items(was) if _place(old) == place}
    return tuple(at_place.values())


def _unrecorded(item: Item, was: Record) -> bool:
    return (UNRECORDED_LEARNED if item.key.learned is not None else item.marker) in was.unrecorded


def _labelled(item: Item, was: Optional[Record], cell_change: Change) -> Item:
    earlier = _earlier(item, was)
    if earlier:
        change = Change.REGRESSION
    elif was is not None and _unrecorded(item, was):
        change = Change.NOT_RECORDED
    else:
        change = cell_change
    return replace(item, change=change, earlier=earlier)


def _broken(record: Record, was: Optional[Record], keys: CellKeys, no_baseline: bool) -> Optional[BrokenCell]:
    change = _change(record, was, no_baseline)
    new = tuple(_labelled(i, was, change) for i in keys.new)
    lost = uncovered = None
    if was is not None and record.outcome is not Outcome.NOT_RUN and not _covered(record):
        known = tuple(m for m in record.markers if m not in was.unrecorded)
        if _coverage_unknown(was):
            uncovered = cell_source(record, record.markers)
        elif _covered(was) and _covers(record, known):
            uncovered, change = cell_source(record, record.markers), Change.NOT_RECORDED
        elif _covered(was):
            lost = cell_source(record, known)
    if not new and lost is None and uncovered is None:
        return None
    if lost is None and uncovered is None and len({i.change for i in new}) == 1:
        change = new[0].change or change
    return BrokenCell(cell=record.id, outcome=record.outcome, reason=record.reason,
                      was=None if was is None else was.outcome, new=new, lost_coverage=lost, change=change,
                      uncovered_now=uncovered)


def _fixed(record: Record, was: Optional[Record]) -> Optional[FixedCell]:
    if was is None or was.outcome not in FIXABLE or record.outcome is not Outcome.PASS:
        return None
    return FixedCell(cell=record.id, was=was.outcome, was_reason=was.reason)


def _not_run(current: Sequence[Record], matched: Mapping[str, Record],
             was: Callable[[Record], bool]) -> Tuple[NotRunCell, ...]:
    return tuple(NotRunCell(cell=r.id, was=matched[r.id].outcome, reason=r.reason) for r in current
                 if r.outcome is Outcome.NOT_RUN and r.id in matched and was(matched[r.id]))


def _failing(record: Record, was: Optional[Record], no_baseline: bool) -> Optional[FailingCell]:
    if record.outcome is Outcome.NOT_RUN or _covered(record):
        return None
    return FailingCell(cell=record.id, was=None if was is None else was.outcome,
                       was_reason=None if was is None else was.reason, outcome=record.outcome, reason=record.reason,
                       source=cell_source(record, record.markers), no_baseline=no_baseline)


def _present(items: Iterable[Optional[_X]]) -> Tuple[_X, ...]:
    return tuple(item for item in items if item is not None)


def compare_cells(
    current: Sequence[Record], baseline: Optional[Sequence[Record]], baseline_less: FrozenSet[ModelKey],
    apart: Optional[Apart] = None,
) -> CellsDiff:
    now = _by_id(current, "current")
    then = None if baseline is None else _by_id(baseline, "baseline")
    matched = _baselines(current, then, baseline_less)
    known = _known_keys(matched)
    keyed: List[CellKeys] = [_cell_keys(r, known, apart) for r in current]
    broken = _present(_broken(r, matched.get(r.id), k, _has_no_baseline(r.id, then, baseline_less))
                      for r, k in zip(current, keyed))
    listed = {b.cell for b in broken}
    return CellsDiff(
        newly_broken=broken,
        newly_fixed=_present(_fixed(r, matched.get(r.id)) for r in current),
        cells_new=() if then is None else tuple(r.id for r in current if r.id not in then),
        cells_gone=() if baseline is None else tuple(r.id for r in baseline if r.id not in now),
        not_run_now=_not_run(current, matched, _covered),
        failing=() if then is None else _present(
            _failing(r, matched.get(r.id), _has_no_baseline(r.id, then, baseline_less))
            for r in current if r.id not in listed),
        cells=tuple(k for k in keyed if k.new or k.standing or k.apart),
        not_run_unknown=len(_not_run(current, matched, _coverage_unknown)),
    )
