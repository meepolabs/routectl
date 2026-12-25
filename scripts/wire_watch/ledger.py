"""The wire-watch run ledger: cell vocabulary, state machine, run.json.

Stdlib only. This module is the lowest layer of the wire-watch scripts:
matrix.py builds a ledger from the committed denominator, the runner
advances it, and the report reads it back.

Vocabulary
  CellState    where a cell is in the run: PENDING, RUNNING, EXITED(rc),
               TIMEOUT, CAP_REACHED(reason), INTERRUPTED, NOT_RUN(reason).
  Outcome      what a cell ended as in the report: PASS, FINDING,
               NOT_RUN(reason), FAILED, TIMEOUT, CAP_REACHED, INTERRUPTED,
               INCOMPLETE. NOT_RUN is never PASS.
  NotRunReason driver | credential | ingress | model-access | token-budget |
               held.
  CapReason    deadline | size | run-size | seat-expiry (the seat token
               expired too soon for the cell to start).

State machine (anything else raises LedgerError):
  PENDING -> RUNNING | NOT_RUN | CAP_REACHED | INTERRUPTED
  RUNNING -> EXITED | TIMEOUT | CAP_REACHED | INTERRUPTED | NOT_RUN
  EXITED, TIMEOUT, CAP_REACHED, INTERRUPTED, NOT_RUN are terminal.
EXITED carries an integer rc; CAP_REACHED a CapReason; NOT_RUN a
NotRunReason; every other state carries neither. `detail` is an optional
short token (lowercase letters, digits, `-`), never free text, so nothing
a caller passes through it can carry a credential into run.json. An EXITED
cell may also carry `tokens`, the request and token counts its usage
snapshot reported (null when the snapshot could not be read); no other
state carries them.

Schema
  to_json writes only schema 3 (SCHEMA). Beside the cells it carries
  `identity` ({commit, binary_sha256, seat_label}, or null when nothing
  recorded which binary ran, as in `matrix.py expand` output),
  `token_budgets` ({lane: positive int}, `{}` when none) and
  `cell_timeout_s` (the seconds one cell may run before it is stopped, a
  positive number written as an integer when whole, or null when nothing
  ran, as in `matrix.py expand` output). Its `inputs`
  record, beside the cells.tsv and models.tsv digests and the case ids,
  `harness` (harness_pins.read: claude, codex, pi, hermes, hermes_commit,
  as_of), `compiled_clients` (compiled_clients.read: claude, codex),
  `models` (every models.tsv row as an object of its six columns, listed
  rows included, in file order), `model_sources` (every model_sources.tsv
  row as an object of its five columns, in file order, one per models
  lane), `image` (the capture image tag the cells ran, or null until a
  run sets it, as in `matrix.py expand` output), `only` (the --only globs
  in the order given, `[]` when the run planned the whole matrix),
  `case_files` and `lane_configs` ({file name: sha256}: the case files and
  lane configs the planned cells use, taken when the run was planned; a
  variant lane's file is `<lane>.<variant>.toml`). Each is required and
  checked on load; a models or model_sources row's values follow the same
  lane_configs rules as the committed file's (one primary per lane
  included, the per-lane extras rules not). from_json also reads schema 2
  (SCHEMA_V2), which has all of these but `only`, `case_files` and
  `lane_configs`: they load as None, which is not known, never as empty.
  It also reads schema 1
  (SCHEMA_V1), which has none of these and whose tokens have no
  `requests`: it loads with identity None, empty budgets, cell_timeout_s
  None, every
  tokens.requests None and every inputs addition None. A ledger loaded
  from schema 1 or 2 cannot be written back. Schema 1 also spelled the `extra` cell tier
  `sweep` and had a `lane-default` tier (a lane's `[aliases] default` run
  on every case, which is the lane's primary): they load as EXTRA and
  PRIMARY there, and later schemas refuse both. The NOT_RUN reasons
  token-budget and held came with schema 2: a schema 1
  cell carrying one is refused.

run.json is written by `write_atomic` (a fresh mkstemp temp file in the
same directory, fsync, rename, directory fsync; the temp is removed on any
failure before the rename): a crash at any point leaves either the previous
run.json or the new one, never a torn file. Its bytes depend only on the
ledger's content, so the same inputs give byte-identical files.

write_atomic makes each write atomic, not a read-modify-write: two writers
that each load, transition and write lose one update. Callers must hold
the run lock across load -> transition -> write_atomic.

Public API
  CellSpec, Entry, RunIdentity, RunInputs, RunLedger, Tokens,
  HarnessPins, CompiledClients, ModelRow, ModelSourceRow
                                           frozen dataclasses
  CellState, Outcome, NotRunReason, CapReason, ModelTier, RunStop   enums
  LedgerError                              illegal transition / bad file
  SCHEMA, SCHEMA_V2, SCHEMA_V1             the written and the readable
                                           older schema strings
  COMMIT_RE, SHA256_RE, SEAT_LABEL_RE      the identity field rules
  DRIVER_RE, LANE_RE, KEY_FILE_RE, TOKEN_RE, CONNECTION_MODES
                                           the cell-field rules matrix.py
                                           validates cells.tsv with and
                                           from_json validates run.json with
  RunLedger.new(inputs, specs)             every cell PENDING
  RunLedger.transition(cell_id, to, ...)   new ledger with one cell moved
  RunLedger.entry(cell_id)                 one cell's entry
  RunLedger.run_stop                       None, or the RunStop that bound-
                                           stopped the run as a whole
  RunLedger.with_run_stop(run_stop)        new ledger with run_stop set
  RunLedger.with_tokens(cell_id, tokens)   new ledger with an EXITED cell's
                                           token counts set
  RunLedger.with_identity(identity)        new ledger with identity set
  RunLedger.with_image(image)              new ledger with inputs.image set
  RunLedger.with_only(globs)               new ledger with inputs.only set
  RunLedger.with_token_budgets(budgets)    new ledger with budgets set
  RunLedger.cell_timeout_s                 None, or the per-cell time limit
                                           in seconds (int when whole)
  RunLedger.with_cell_timeout(seconds)     new ledger with cell_timeout_s
                                           set; a whole float is stored as
                                           an int
  RunLedger.schema_version                 3, or the schema of a loaded older
                                           file (2 or 1)
  tokens_from_totals(totals)               Tokens from a usage snapshot's
                                           totals, or None when any field is
                                           absent or not a non-negative int
  RunLedger.to_json() / RunLedger.from_json(text)
                                           from_json decodes with strict_json:
                                           a duplicate key or NaN/Infinity ->
                                           LedgerError "run.json document: ..."
                                           from_json is strict: wrong type,
                                           unknown key or out-of-vocabulary
                                           value -> LedgerError naming the
                                           field; nothing is coerced
  write_atomic(path, ledger) / load(path)   caller holds the run lock for
                                           load -> transition -> write
  terminal_outcome(entry)                  Outcome for a terminal state
                                           other than EXITED, else None
  bound_stopped(entry)                     whether a bound or a signal ended
                                           the cell (any such cell makes the
                                           run INCOMPLETE)
  STOP_DETAILS                             the detail tokens that make an
                                           EXITED cell bound-stopped
  UNSTARTED                                the detail of an INTERRUPTED cell
                                           whose runner never started
  ran(entry)                               whether the cell's runner started
                                           and the cell has ended
"""

from __future__ import annotations

import enum
import json
import math
import os
import re
import sys
import tempfile
from dataclasses import asdict, dataclass, field, fields, replace
from types import MappingProxyType
from typing import Dict, FrozenSet, Iterable, List, Mapping, NamedTuple, Optional, Tuple, Type, TypeVar

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, _HERE)
sys.path.insert(0, os.path.join(_HERE, "..", "drivers", "config"))

import lane_configs  # noqa: E402
import strict_json  # noqa: E402

SCHEMA = "routectl-wire-watch-run/3"
SCHEMA_V2 = "routectl-wire-watch-run/2"
SCHEMA_V1 = "routectl-wire-watch-run/1"

# Cell ids name per-cell directories and container names downstream, so
# they are restricted to a charset that cannot spell a path separator, a
# leading dot or whitespace.
CELL_ID_RE = re.compile(r"^[a-z0-9]+(?:[._-][a-z0-9]+)*$")
CELL_ID_MAX = 200
# The cell fields downstream code turns into file names, directory names and
# argv: one definition, used both where cells.tsv is validated (matrix.py)
# and where run.json is read back, so the two cannot drift.
DRIVER_RE = re.compile(r"^[a-z0-9][a-z0-9-]*\.sh$")
LANE_RE = re.compile(r"^[a-z0-9][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)?$")
KEY_FILE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
TOKEN_RE = re.compile(r"^[a-z0-9][a-z0-9-]*$")
CONNECTION_MODES = ("base-url", "front-proxy")
DETAIL_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
DETAIL_MAX = 64
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
SEAT_LABEL_RE = re.compile(r"^[A-Za-z0-9._-]+$")
VERSION_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$")
TSV_CELL_RE = re.compile(r"^[^\x00-\x1f\x7f]+$")
CASE_SUFFIX, LANE_CONFIG_SUFFIX = ".json", ".toml"
# A docker image reference: repository[:tag], as build.sh derives it
# (`routectl-capture:claude<v>_codex<v>_...`) or as passed to --image.
IMAGE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_./:@-]*$")


class LedgerError(Exception):
    """An illegal transition, or a run.json that does not parse as a ledger."""


class CellState(str, enum.Enum):
    PENDING = "PENDING"
    RUNNING = "RUNNING"
    EXITED = "EXITED"
    TIMEOUT = "TIMEOUT"
    CAP_REACHED = "CAP_REACHED"
    INTERRUPTED = "INTERRUPTED"
    NOT_RUN = "NOT_RUN"


class Outcome(str, enum.Enum):
    PASS = "PASS"
    FINDING = "FINDING"
    NOT_RUN = "NOT_RUN"
    FAILED = "FAILED"
    TIMEOUT = "TIMEOUT"
    CAP_REACHED = "CAP_REACHED"
    INTERRUPTED = "INTERRUPTED"
    INCOMPLETE = "INCOMPLETE"


class NotRunReason(str, enum.Enum):
    DRIVER = "driver"
    CREDENTIAL = "credential"
    INGRESS = "ingress"
    MODEL_ACCESS = "model-access"
    TOKEN_BUDGET = "token-budget"
    HELD = "held"



class CapReason(str, enum.Enum):
    DEADLINE = "deadline"
    SIZE = "size"
    RUN_SIZE = "run-size"
    SEAT_EXPIRY = "seat-expiry"


# The reasons schema 2 added; a schema 1 run.json never carries them.
_SCHEMA_2_REASONS = frozenset(
    {NotRunReason.TOKEN_BUDGET.value, NotRunReason.HELD.value, CapReason.SEAT_EXPIRY.value}
)


class RunStop(str, enum.Enum):
    """Why the run as a whole is INCOMPLETE whatever its cells say,
    recorded when it happens. Only the first is kept.

    RUN_SIZE             the cells' scratch trees reached the run cap
    LEFTOVER_CONTAINERS  the end-of-run sweep found (and removed) a
                         container of this run
    SWEEP_FAILED         the end-of-run sweep could not be completed
    """

    RUN_SIZE = "run-size"
    LEFTOVER_CONTAINERS = "leftover-containers"
    SWEEP_FAILED = "sweep-failed"


class ModelTier(str, enum.Enum):
    PRIMARY = "primary"
    EXTRA = "extra"


# Schema 1 tier names schema 2 refuses, and the tier each is read as there.
_V1_TIER_NAMES: Mapping[str, ModelTier] = MappingProxyType(
    {"sweep": ModelTier.EXTRA, "lane-default": ModelTier.PRIMARY}
)


TERMINAL: FrozenSet[CellState] = frozenset(
    {
        CellState.EXITED,
        CellState.TIMEOUT,
        CellState.CAP_REACHED,
        CellState.INTERRUPTED,
        CellState.NOT_RUN,
    }
)

ALLOWED: Mapping[CellState, FrozenSet[CellState]] = {
    CellState.PENDING: frozenset(
        {CellState.RUNNING, CellState.NOT_RUN, CellState.CAP_REACHED, CellState.INTERRUPTED}
    ),
    CellState.RUNNING: frozenset(
        {
            CellState.EXITED,
            CellState.TIMEOUT,
            CellState.CAP_REACHED,
            CellState.INTERRUPTED,
            CellState.NOT_RUN,
        }
    ),
}

_REASON_VOCAB = {
    CellState.NOT_RUN: frozenset(r.value for r in NotRunReason),
    CellState.CAP_REACHED: frozenset(r.value for r in CapReason),
}


@dataclass(frozen=True)
class CellSpec:
    """What one cell runs. Identity only: no path, no credential value."""

    id: str
    driver: str
    expected_ingress: str
    lane: str
    connection_mode: str
    providers: Tuple[str, ...]
    key_file: Optional[str]
    model: str
    tier: ModelTier
    case: str


@dataclass(frozen=True)
class Tokens:
    """A cell's request and token counts, from its usage snapshot's totals.
    `requests` is None only in a ledger loaded from schema 1, which did not
    record it."""

    input_tokens: int
    output_tokens: int
    reasoning_tokens: int
    cache_read_billed: int
    requests: Optional[int]


TOKEN_FIELDS: Tuple[str, ...] = ("input_tokens", "output_tokens", "reasoning_tokens", "cache_read_billed", "requests")
_TOKEN_FIELDS_V1: Tuple[str, ...] = TOKEN_FIELDS[:-1]


def _is_count(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def _counts(totals: Mapping[str, object], fields: Tuple[str, ...]) -> Optional[Dict[str, int]]:
    counts: Dict[str, int] = {}
    for name in fields:
        value = totals.get(name)
        if not isinstance(value, int) or not _is_count(value):
            return None
        counts[name] = value
    return counts


def tokens_from_totals(totals: Mapping[str, object]) -> Optional[Tokens]:
    """Tokens from a usage `totals` object, or None unless every field,
    `requests` included, is a non-negative integer."""
    counts = _counts(totals, TOKEN_FIELDS)
    return None if counts is None else Tokens(**counts)


@dataclass(frozen=True)
class RunIdentity:
    """Which code a run tested: the commit, the sha256 of the binary its
    cells ran, and the named login seat (None for the default seat)."""

    commit: str
    binary_sha256: str
    seat_label: Optional[str]


def _check_identity(identity: RunIdentity, where: str) -> None:
    if not (isinstance(identity.commit, str) and COMMIT_RE.fullmatch(identity.commit)):
        raise LedgerError(f"{where}.commit must be 40 lowercase hex digits")
    if not (isinstance(identity.binary_sha256, str) and SHA256_RE.fullmatch(identity.binary_sha256)):
        raise LedgerError(f"{where}.binary_sha256 must be 64 lowercase hex digits")
    label = identity.seat_label
    if label is not None and not (isinstance(label, str) and SEAT_LABEL_RE.fullmatch(label)):
        raise LedgerError(f"{where}.seat_label must be null or match {SEAT_LABEL_RE.pattern}")


def _frozen_budgets(budgets: Mapping[str, object], where: str) -> Mapping[str, int]:
    if not isinstance(budgets, Mapping):
        raise LedgerError(f"{where} must be an object")
    for lane, tokens in budgets.items():
        if not (isinstance(lane, str) and LANE_RE.fullmatch(lane)):
            raise LedgerError(f"{where} lane {lane!r} must match {LANE_RE.pattern}")
        if not (_is_count(tokens) and tokens > 0):
            raise LedgerError(f"{where}.{lane} must be a positive integer")
    return MappingProxyType(dict(sorted(budgets.items())))  # type: ignore[arg-type]


_NO_BUDGETS: Mapping[str, int] = MappingProxyType({})


def _check_cell_timeout(value: object, where: str) -> None:
    # A whole number is written as an int, so a whole float on load is not
    # what the writer emitted.
    is_number = isinstance(value, (int, float)) and not isinstance(value, bool)
    if not (is_number and math.isfinite(value) and value > 0) or (isinstance(value, float) and value.is_integer()):
        raise LedgerError(f"{where} must be a positive number of seconds, an integer when whole")


def _whole_as_int(value: object) -> object:
    return int(value) if isinstance(value, float) and math.isfinite(value) and value.is_integer() else value


@dataclass(frozen=True)
class Entry:
    spec: CellSpec
    state: CellState = CellState.PENDING
    rc: Optional[int] = None
    reason: Optional[str] = None
    detail: Optional[str] = None
    tokens: Optional[Tokens] = None


@dataclass(frozen=True)
class HarnessPins:
    """The client versions the capture image builds, as harness_pins.read
    returns them, and the date they were last refreshed."""

    claude: str
    codex: str
    pi: str
    hermes: str
    hermes_commit: str
    as_of: str


@dataclass(frozen=True)
class CompiledClients:
    """The client versions routectl presents upstream, as
    compiled_clients.read returns them (`unknown` when not found)."""

    claude: str
    codex: str


@dataclass(frozen=True)
class ModelRow:
    """One models.tsv row, every column verbatim."""

    lane: str
    nickname: str
    upstream: str
    tier: str
    family: str
    thinking: str


@dataclass(frozen=True)
class ModelSourceRow:
    """One model_sources.tsv row, every column verbatim."""

    lane: str
    state: str
    as_of: str
    source: str
    window: str


@dataclass(frozen=True)
class RunInputs:
    """What the cells were expanded from and run with: digests of the
    committed denominator, the harness pins, the compiled client versions,
    every models.tsv and model_sources.tsv row, the image tag, the --only
    globs, and the digest of each case file and lane config by file name.

    harness, compiled_clients, models and model_sources are None only in a
    ledger loaded from schema 1. image is None until a run sets it (as in
    `matrix.py expand` output). only, case_files and lane_configs are None
    only in a ledger loaded from schema 1 or 2: not known, where an empty
    `only` says the run planned the whole matrix."""

    cells_sha256: str
    models_sha256: str
    cases: Tuple[str, ...]
    harness: Optional[HarnessPins]
    compiled_clients: Optional[CompiledClients]
    models: Optional[Tuple[ModelRow, ...]]
    model_sources: Optional[Tuple[ModelSourceRow, ...]]
    image: Optional[str]
    only: Optional[Tuple[str, ...]]
    case_files: Optional[Mapping[str, str]] = field(hash=False)
    lane_configs: Optional[Mapping[str, str]] = field(hash=False)


def _check_text(value: object, pattern: "re.Pattern[str]", where: str, rule: str) -> None:
    if not (isinstance(value, str) and pattern.fullmatch(value)):
        raise LedgerError(f"{where} must be {rule}")


def _check_harness(harness: HarnessPins, where: str) -> None:
    for name in ("claude", "codex", "pi", "hermes"):
        _check_text(getattr(harness, name), VERSION_RE, f"{where}.{name}", f"a version matching {VERSION_RE.pattern}")
    _check_text(harness.hermes_commit, COMMIT_RE, f"{where}.hermes_commit", "40 lowercase hex digits")
    if not (isinstance(harness.as_of, str) and lane_configs.is_date(harness.as_of)):
        raise LedgerError(f"{where}.as_of must be a YYYY-MM-DD date")


def _check_compiled(compiled: CompiledClients, where: str) -> None:
    for name in ("claude", "codex"):
        _check_text(getattr(compiled, name), VERSION_RE, f"{where}.{name}", f"a version matching {VERSION_RE.pattern}")


_Row = TypeVar("_Row", ModelRow, ModelSourceRow)


def _checked_rows(rows: object, row_type: Type[_Row], where: str) -> Tuple[_Row, ...]:
    """`rows` as a nonempty tuple of `row_type` whose fields are TSV cells
    and whose lane matches LANE_RE."""
    if not isinstance(rows, tuple) or not rows:
        raise LedgerError(f"{where} must be a nonempty list")
    checked: List[_Row] = []
    for i, row in enumerate(rows):
        if not isinstance(row, row_type):
            raise LedgerError(f"{where}[{i}] must be a {row_type.__name__}")
        for column in fields(row_type):
            _check_text(getattr(row, column.name), TSV_CELL_RE, f"{where}[{i}].{column.name}",
                        "a nonempty string with no control character")
        _check_text(row.lane, LANE_RE, f"{where}[{i}].lane", f"a lane matching {LANE_RE.pattern}")
        checked.append(row)
    return tuple(checked)


def _check_models(rows: object, where: str) -> Tuple[ModelRow, ...]:
    """The models.tsv value rules (lane_configs') over the recorded rows.
    The per-lane selection rules (extras cap, family spread) are not
    re-checked: they bound what a refresh may commit, and a run recorded
    under an earlier bound must still load."""
    models = _checked_rows(rows, ModelRow, where)
    by_lane: Dict[str, List[Dict[str, str]]] = {}
    for i, row in enumerate(models):
        failures = lane_configs.model_row_failures(asdict(row))
        if failures:
            raise LedgerError(f"{where}[{i}]: {'; '.join(failures)}")
        by_lane.setdefault(row.lane, []).append(asdict(row))
    for lane, lane_rows in by_lane.items():
        failures = lane_configs.primary_failures(lane, lane_rows)
        if failures:
            raise LedgerError(f"{where}: {'; '.join(failures)}")
    return models


def _check_sources(rows: object, model_lanes: FrozenSet[str], where: str) -> Tuple[ModelSourceRow, ...]:
    sources = _checked_rows(rows, ModelSourceRow, where)
    for i, row in enumerate(sources):
        failures = lane_configs.source_row_failures(asdict(row))
        if failures:
            raise LedgerError(f"{where}[{i}]: {'; '.join(failures)}")
    lanes = frozenset(row.lane for row in sources)
    if len(lanes) != len(sources):
        raise LedgerError(f"{where} names a lane more than once")
    if lanes != model_lanes:
        raise LedgerError(
            f"{where} lanes must be the models lanes: missing {sorted(model_lanes - lanes)}, "
            f"unexpected {sorted(lanes - model_lanes)}"
        )
    return sources


class _Recorded(NamedTuple):
    """The RunInputs fields schema 2 added, checked and non-null."""

    harness: HarnessPins
    compiled_clients: CompiledClients
    models: Tuple[ModelRow, ...]
    model_sources: Tuple[ModelSourceRow, ...]


def _check_inputs(inputs: RunInputs, where: str) -> _Recorded:
    """The rules for the inputs fields schema 2 added."""
    harness, compiled = inputs.harness, inputs.compiled_clients
    if not isinstance(harness, HarnessPins):
        raise LedgerError(f"{where}.harness must be recorded")
    if not isinstance(compiled, CompiledClients):
        raise LedgerError(f"{where}.compiled_clients must be recorded")
    _check_harness(harness, f"{where}.harness")
    _check_compiled(compiled, f"{where}.compiled_clients")
    models = _check_models(inputs.models, f"{where}.models")
    sources = _check_sources(inputs.model_sources, frozenset(row.lane for row in models), f"{where}.model_sources")
    if inputs.image is not None:
        _check_text(inputs.image, IMAGE_RE, f"{where}.image", f"null or an image tag matching {IMAGE_RE.pattern}")
    return _Recorded(harness, compiled, models, sources)


class _Used(NamedTuple):
    """The RunInputs fields schema 3 added, checked and non-null."""

    only: Tuple[str, ...]
    case_files: Mapping[str, str]
    lane_configs: Mapping[str, str]


def _check_only(only: object, where: str) -> Tuple[str, ...]:
    if not isinstance(only, tuple):
        raise LedgerError(f"{where} must be a list of globs")
    for i, glob in enumerate(only):
        _check_text(glob, TSV_CELL_RE, f"{where}[{i}]", "a nonempty string with no control character")
    return only


def _check_digests(digests: object, stem_re: "re.Pattern[str]", suffix: str, where: str) -> Mapping[str, str]:
    """Refusal messages name the field, never a refused value."""
    if not isinstance(digests, Mapping) or not digests:
        raise LedgerError(f"{where} must be a nonempty object")
    for name, digest in digests.items():
        if not (isinstance(name, str) and name.endswith(suffix) and stem_re.fullmatch(name[: -len(suffix)])):
            raise LedgerError(f"{where} holds a name that is not a {suffix} file name")
        if not (isinstance(digest, str) and SHA256_RE.fullmatch(digest)):
            raise LedgerError(f"{where} holds a digest that is not 64 lowercase hex digits")
    return MappingProxyType(dict(sorted(digests.items())))


def _check_used(inputs: RunInputs, where: str) -> _Used:
    """The rules for the inputs fields schema 3 added."""
    return _Used(
        _check_only(inputs.only, f"{where}.only"),
        _check_digests(inputs.case_files, TOKEN_RE, CASE_SUFFIX, f"{where}.case_files"),
        _check_digests(inputs.lane_configs, LANE_RE, LANE_CONFIG_SUFFIX, f"{where}.lane_configs"),
    )


def _check_payload(to: CellState, rc: Optional[int], reason: Optional[str], detail: Optional[str]) -> None:
    if to is CellState.EXITED:
        if not isinstance(rc, int) or isinstance(rc, bool):
            raise LedgerError("EXITED requires an integer rc")
    elif rc is not None:
        raise LedgerError(f"{to.value} carries no rc")
    vocab = _REASON_VOCAB.get(to)
    if vocab is not None:
        if reason not in vocab:
            raise LedgerError(f"{to.value} requires a reason in {sorted(vocab)}, got {reason!r}")
    elif reason is not None:
        raise LedgerError(f"{to.value} carries no reason")
    if detail is not None and not (isinstance(detail, str) and len(detail) <= DETAIL_MAX and DETAIL_RE.fullmatch(detail)):
        raise LedgerError(f"detail must match {DETAIL_RE.pattern}")


def advance(
    entry: Entry,
    to: CellState,
    *,
    rc: Optional[int] = None,
    reason: Optional[str] = None,
    detail: Optional[str] = None,
) -> Entry:
    """Return `entry` moved to `to`, or raise LedgerError."""
    if to not in ALLOWED.get(entry.state, frozenset()):
        raise LedgerError(f"cell {entry.spec.id}: illegal transition {entry.state.value} -> {to.value}")
    _check_payload(to, rc, reason, detail)
    return replace(entry, state=to, rc=rc, reason=reason, detail=detail)


def terminal_outcome(entry: Entry) -> Optional[Outcome]:
    """The report outcome a terminal state fixes on its own. EXITED and
    non-terminal states return None: an exited cell's outcome needs its
    evidence."""
    return {
        CellState.TIMEOUT: Outcome.TIMEOUT,
        CellState.CAP_REACHED: Outcome.CAP_REACHED,
        CellState.INTERRUPTED: Outcome.INTERRUPTED,
        CellState.NOT_RUN: Outcome.NOT_RUN,
    }.get(entry.state)


# An EXITED cell is bound-stopped when its detail is one of these: the
# runner stopped it (timeout, size, interrupted) but its daemon outlived
# SIGKILL, or it is the cell that recorded the aggregate capture cap being
# crossed (run-size) when no unstarted cell was left to carry
# CAP_REACHED(run-size).
STOP_DETAILS: FrozenSet[str] = frozenset({"timeout", "size", "interrupted", "run-size"})
_BOUND_STATES = frozenset({CellState.TIMEOUT, CellState.CAP_REACHED, CellState.INTERRUPTED})


def bound_stopped(entry: Entry) -> bool:
    if entry.state in _BOUND_STATES:
        return True
    return entry.state is CellState.EXITED and entry.detail in STOP_DETAILS


UNSTARTED = "unstarted"


def ran(entry: Entry) -> bool:
    """A cell is never started when the deadline or the run cap caps it
    (CAP_REACHED other than size) or a signal stops the run first
    (INTERRUPTED, detail UNSTARTED); a NOT_RUN cell reached no provider."""
    if entry.state in (CellState.EXITED, CellState.TIMEOUT):
        return True
    if entry.state is CellState.CAP_REACHED:
        return entry.reason == CapReason.SIZE.value
    if entry.state is CellState.INTERRUPTED:
        return entry.detail != UNSTARTED
    return False


@dataclass(frozen=True)
class RunLedger:
    inputs: RunInputs
    entries: Tuple[Entry, ...]
    run_stop: Optional[RunStop] = None
    identity: Optional[RunIdentity] = None
    token_budgets: Mapping[str, int] = field(default=_NO_BUDGETS, hash=False)
    cell_timeout_s: Optional[float] = None
    schema_version: int = 3

    @staticmethod
    def new(inputs: RunInputs, specs: Iterable[CellSpec]) -> "RunLedger":
        entries = tuple(Entry(spec=spec) for spec in specs)
        seen: Dict[str, None] = {}
        for entry in entries:
            if len(entry.spec.id) > CELL_ID_MAX or not CELL_ID_RE.fullmatch(entry.spec.id):
                raise LedgerError(f"cell id {entry.spec.id!r} is not a safe token")
            if entry.spec.id in seen:
                raise LedgerError(f"duplicate cell id {entry.spec.id}")
            seen[entry.spec.id] = None
        return RunLedger(inputs=inputs, entries=entries)

    def _index(self, cell_id: str) -> int:
        for i, entry in enumerate(self.entries):
            if entry.spec.id == cell_id:
                return i
        raise LedgerError(f"no cell {cell_id!r}")

    def entry(self, cell_id: str) -> Entry:
        return self.entries[self._index(cell_id)]

    def transition(
        self,
        cell_id: str,
        to: CellState,
        *,
        rc: Optional[int] = None,
        reason: Optional[str] = None,
        detail: Optional[str] = None,
    ) -> "RunLedger":
        i = self._index(cell_id)
        moved = advance(self.entries[i], to, rc=rc, reason=reason, detail=detail)
        return replace(self, entries=self.entries[:i] + (moved,) + self.entries[i + 1:])

    def with_tokens(self, cell_id: str, tokens: Tokens) -> "RunLedger":
        i = self._index(cell_id)
        entry = self.entries[i]
        if entry.state is not CellState.EXITED:
            raise LedgerError(f"cell {cell_id}: only an EXITED cell carries tokens")
        if not isinstance(tokens, Tokens) or not all(_is_count(getattr(tokens, f)) for f in TOKEN_FIELDS):
            raise LedgerError(f"cell {cell_id}: tokens and requests must be non-negative integers")
        moved = replace(entry, tokens=tokens)
        return replace(self, entries=self.entries[:i] + (moved,) + self.entries[i + 1:])

    def with_run_stop(self, run_stop: RunStop) -> "RunLedger":
        if not isinstance(run_stop, RunStop):
            raise LedgerError(f"run_stop must be one of {[m.value for m in RunStop]}")
        return replace(self, run_stop=run_stop)

    def with_identity(self, identity: RunIdentity) -> "RunLedger":
        if not isinstance(identity, RunIdentity):
            raise LedgerError("identity must be a RunIdentity")
        _check_identity(identity, "identity")
        return replace(self, identity=identity)

    def with_image(self, image: str) -> "RunLedger":
        _check_text(image, IMAGE_RE, "inputs.image", f"an image tag matching {IMAGE_RE.pattern}")
        return replace(self, inputs=replace(self.inputs, image=image))

    def with_only(self, globs: Iterable[str]) -> "RunLedger":
        return replace(self, inputs=replace(self.inputs, only=_check_only(tuple(globs), "inputs.only")))

    def with_token_budgets(self, budgets: Mapping[str, int]) -> "RunLedger":
        return replace(self, token_budgets=_frozen_budgets(budgets, "token_budgets"))

    def with_cell_timeout(self, seconds: float) -> "RunLedger":
        value = _whole_as_int(seconds)
        _check_cell_timeout(value, "cell_timeout_s")
        return replace(self, cell_timeout_s=value)  # type: ignore[arg-type]

    def to_json(self) -> str:
        if self.schema_version != 3:
            raise LedgerError(f"a ledger loaded from schema {self.schema_version} cannot be written as {SCHEMA}")
        recorded, used = _check_inputs(self.inputs, "inputs"), _check_used(self.inputs, "inputs")
        if self.cell_timeout_s is not None:
            _check_cell_timeout(self.cell_timeout_s, "cell_timeout_s")
        identity = self.identity
        doc = {
            "schema": SCHEMA,
            "identity": None if identity is None else {
                "commit": identity.commit,
                "binary_sha256": identity.binary_sha256,
                "seat_label": identity.seat_label,
            },
            "token_budgets": dict(self.token_budgets),
            "cell_timeout_s": self.cell_timeout_s,
            "run_stop": None if self.run_stop is None else self.run_stop.value,
            "inputs": _inputs_to_dict(self.inputs, recorded, used),
            "cells": [_entry_to_dict(e) for e in self.entries],
        }
        return json.dumps(doc, indent=2, sort_keys=True) + "\n"

    @staticmethod
    def from_json(text: str) -> "RunLedger":
        """Parse run.json strictly: every field must already have the type
        and vocabulary its schema's writer wrote; nothing is coerced."""
        try:
            doc = strict_json.loads(text)
        except strict_json.StrictJsonError as exc:
            raise LedgerError(f"run.json document: {exc.detail}") from None
        if not isinstance(doc, dict):
            raise LedgerError("run.json must be an object")
        schema = doc.get("schema")
        version = _SCHEMA_VERSIONS.get(schema) if isinstance(schema, str) else None
        if version is None:
            raise LedgerError(f"schema is {doc.get('schema')!r}, want {SCHEMA}, {SCHEMA_V2} or {SCHEMA_V1}")
        doc = _object(doc, _DOC_KEYS[version], "run.json")
        inputs = _inputs_from_dict(doc["inputs"], version)
        cells = doc["cells"]
        if not isinstance(cells, list):
            raise LedgerError("cells must be a list")
        entries = tuple(_entry_from_dict(raw, f"cells[{i}]", version) for i, raw in enumerate(cells))
        run_stop = None if doc["run_stop"] is None else _member(RunStop, doc, "run_stop", "run.json")
        ledger = replace(
            RunLedger.new(inputs, (e.spec for e in entries)),
            entries=entries, run_stop=run_stop, schema_version=version,
        )
        if version == 1:
            return ledger
        return replace(
            ledger,
            identity=_identity_from_dict(doc["identity"]),
            token_budgets=_frozen_budgets(doc["token_budgets"], "token_budgets"),
            cell_timeout_s=_cell_timeout_from_doc(doc["cell_timeout_s"]),
        )


def _entry_to_dict(entry: Entry) -> dict:
    spec = entry.spec
    return {
        "id": spec.id,
        "driver": spec.driver,
        "expected_ingress": spec.expected_ingress,
        "lane": spec.lane,
        "connection_mode": spec.connection_mode,
        "providers": list(spec.providers),
        "key_file": spec.key_file,
        "model": spec.model,
        "tier": spec.tier.value,
        "case": spec.case,
        "state": entry.state.value,
        "rc": entry.rc,
        "reason": entry.reason,
        "detail": entry.detail,
        "tokens": None if entry.tokens is None else {f: getattr(entry.tokens, f) for f in TOKEN_FIELDS},
    }


_SCHEMA_VERSIONS = {SCHEMA: 3, SCHEMA_V2: 2, SCHEMA_V1: 1}
_DOC_KEYS_V1 = frozenset({"schema", "inputs", "cells", "run_stop"})
_DOC_KEYS_V2 = _DOC_KEYS_V1 | {"identity", "token_budgets", "cell_timeout_s"}
_DOC_KEYS = {1: _DOC_KEYS_V1, 2: _DOC_KEYS_V2, 3: _DOC_KEYS_V2}
_IDENTITY_KEYS = frozenset({"commit", "binary_sha256", "seat_label"})
_INPUTS_KEYS_V1 = frozenset({"cells_sha256", "models_sha256", "cases"})
_INPUTS_KEYS_V2 = _INPUTS_KEYS_V1 | {"harness", "compiled_clients", "models", "model_sources", "image"}
_INPUTS_KEYS = {
    1: _INPUTS_KEYS_V1,
    2: _INPUTS_KEYS_V2,
    3: _INPUTS_KEYS_V2 | {"only", "case_files", "lane_configs"},
}
_SPEC_STR_KEYS = ("driver", "expected_ingress", "lane", "connection_mode", "model", "case")
_ENTRY_KEYS = frozenset(
    {"id", "providers", "key_file", "tier", "state", "rc", "reason", "detail", "tokens", *_SPEC_STR_KEYS}
)
_TOKEN_NAMES = {1: _TOKEN_FIELDS_V1, 2: TOKEN_FIELDS, 3: TOKEN_FIELDS}


def _object(raw: object, keys: FrozenSet[str], where: str) -> dict:
    if not isinstance(raw, dict):
        raise LedgerError(f"{where} must be an object")
    if set(raw) != keys:
        missing, extra = sorted(keys - set(raw)), sorted(set(raw) - keys)
        raise LedgerError(f"{where} keys: missing {missing}, unexpected {extra}")
    return raw


def _str(raw: dict, key: str, where: str) -> str:
    value = raw[key]
    if not isinstance(value, str):
        raise LedgerError(f"{where}.{key} must be a string")
    return value


def _str_list(raw: dict, key: str, where: str) -> Tuple[str, ...]:
    value = raw[key]
    if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
        raise LedgerError(f"{where}.{key} must be a list of strings")
    return tuple(value)


def _optional_str(raw: dict, key: str, where: str) -> Optional[str]:
    return None if raw[key] is None else _str(raw, key, where)


_E = TypeVar("_E", bound=enum.Enum)


def _member(enum_type: Type[_E], raw: dict, key: str, where: str) -> _E:
    value = raw[key]
    if not isinstance(value, str):
        raise LedgerError(f"{where}.{key} must be a string")
    try:
        return enum_type(value)
    except ValueError:
        raise LedgerError(f"{where}.{key} {value!r} is not one of {[m.value for m in enum_type]}") from None


def _tier(raw: dict, where: str, version: int) -> ModelTier:
    value = raw["tier"]
    if version == 1 and isinstance(value, str) and value in _V1_TIER_NAMES:
        return _V1_TIER_NAMES[value]
    return _member(ModelTier, raw, "tier", where)


def _inputs_to_dict(inputs: RunInputs, recorded: _Recorded, used: _Used) -> dict:
    return {
        "cells_sha256": inputs.cells_sha256,
        "models_sha256": inputs.models_sha256,
        "cases": list(inputs.cases),
        "harness": asdict(recorded.harness),
        "compiled_clients": asdict(recorded.compiled_clients),
        "models": [asdict(row) for row in recorded.models],
        "model_sources": [asdict(row) for row in recorded.model_sources],
        "image": inputs.image,
        "only": list(used.only),
        "case_files": dict(used.case_files),
        "lane_configs": dict(used.lane_configs),
    }


_R = TypeVar("_R")


def _record(raw: object, record_type: Type[_R], where: str) -> _R:
    """`record_type` from an object holding exactly its fields, each a
    string. The values' rules are _check_inputs'."""
    names = [f.name for f in fields(record_type)]  # type: ignore[arg-type]
    raw = _object(raw, frozenset(names), where)
    return record_type(**{name: _str(raw, name, where) for name in names})


def _records(raw: dict, key: str, record_type: Type[_R], where: str) -> Tuple[_R, ...]:
    value = raw[key]
    if not isinstance(value, list):
        raise LedgerError(f"{where}.{key} must be a list")
    return tuple(_record(row, record_type, f"{where}.{key}[{i}]") for i, row in enumerate(value))


def _inputs_from_dict(raw: object, version: int) -> RunInputs:
    raw = _object(raw, _INPUTS_KEYS[version], "inputs")
    for key in ("cells_sha256", "models_sha256"):
        if not (isinstance(raw[key], str) and SHA256_RE.fullmatch(raw[key])):
            raise LedgerError(f"inputs.{key} must be 64 lowercase hex digits")
    digests = RunInputs(
        cells_sha256=raw["cells_sha256"],
        models_sha256=raw["models_sha256"],
        cases=_str_list(raw, "cases", "inputs"),
        harness=None,
        compiled_clients=None,
        models=None,
        model_sources=None,
        image=None,
        only=None,
        case_files=None,
        lane_configs=None,
    )
    if version == 1:
        return digests
    inputs = replace(
        digests,
        harness=_record(raw["harness"], HarnessPins, "inputs.harness"),
        compiled_clients=_record(raw["compiled_clients"], CompiledClients, "inputs.compiled_clients"),
        models=_records(raw, "models", ModelRow, "inputs"),
        model_sources=_records(raw, "model_sources", ModelSourceRow, "inputs"),
        image=_optional_str(raw, "image", "inputs"),
    )
    _check_inputs(inputs, "inputs")
    if version == 2:
        return inputs
    used = replace(
        inputs, only=_str_list(raw, "only", "inputs"), case_files=raw["case_files"], lane_configs=raw["lane_configs"],
    )
    return replace(used, **_check_used(used, "inputs")._asdict())


_FIELD_PATTERNS = {
    "driver": DRIVER_RE,
    "lane": LANE_RE,
    "expected_ingress": TOKEN_RE,
    "model": TOKEN_RE,
    "case": TOKEN_RE,
}


def _check_names(fields: Mapping[str, str], raw: dict, where: str) -> None:
    for key, pattern in _FIELD_PATTERNS.items():
        if not pattern.fullmatch(fields[key]):
            raise LedgerError(f"{where}.{key} must match {pattern.pattern}")
    if fields["connection_mode"] not in CONNECTION_MODES:
        raise LedgerError(f"{where}.connection_mode must be one of {list(CONNECTION_MODES)}")
    providers = _str_list(raw, "providers", where)
    if not providers or not all(TOKEN_RE.fullmatch(p) for p in providers):
        raise LedgerError(f"{where}.providers must be a nonempty list matching {TOKEN_RE.pattern}")
    key_file = _optional_str(raw, "key_file", where)
    if key_file is not None and not KEY_FILE_RE.fullmatch(key_file):
        raise LedgerError(f"{where}.key_file must be null or match {KEY_FILE_RE.pattern}")


def _cell_timeout_from_doc(raw: object) -> Optional[float]:
    if raw is None:
        return None
    _check_cell_timeout(raw, "cell_timeout_s")
    return raw  # type: ignore[return-value]


def _identity_from_dict(raw: object) -> Optional[RunIdentity]:
    if raw is None:
        return None
    raw = _object(raw, _IDENTITY_KEYS, "identity")
    identity = RunIdentity(commit=raw["commit"], binary_sha256=raw["binary_sha256"], seat_label=raw["seat_label"])
    _check_identity(identity, "identity")
    return identity


def _entry_from_dict(raw: object, where: str, version: int) -> Entry:
    raw = _object(raw, _ENTRY_KEYS, where)
    cell_id = _str(raw, "id", where)
    if len(cell_id) > CELL_ID_MAX or not CELL_ID_RE.fullmatch(cell_id):
        raise LedgerError(f"{where}.id is not a safe token")
    fields = {key: _str(raw, key, where) for key in _SPEC_STR_KEYS}
    _check_names(fields, raw, where)
    spec = CellSpec(
        id=cell_id,
        providers=_str_list(raw, "providers", where),
        key_file=_optional_str(raw, "key_file", where),
        tier=_tier(raw, where, version),
        **fields,
    )
    state = _member(CellState, raw, "state", where)
    rc = raw["rc"]
    if rc is not None and (not isinstance(rc, int) or isinstance(rc, bool)):
        raise LedgerError(f"{where}.rc must be an integer or null")
    reason = _optional_str(raw, "reason", where)
    detail = _optional_str(raw, "detail", where)
    try:
        if state is not CellState.PENDING:
            _check_payload(state, rc, reason, detail)
        elif (rc, reason, detail) != (None, None, None):
            raise LedgerError("PENDING carries rc/reason/detail")
        if version == 1 and reason in _SCHEMA_2_REASONS:
            raise LedgerError(f"reason {reason!r} is not in {SCHEMA_V1}")
    except LedgerError as exc:
        raise LedgerError(f"{where} ({cell_id}): {exc}") from None
    tokens = _tokens_from_dict(raw["tokens"], f"{where}.tokens", version)
    if tokens is not None and state is not CellState.EXITED:
        raise LedgerError(f"{where}.tokens: only an EXITED cell carries tokens")
    return Entry(spec=spec, state=state, rc=rc, reason=reason, detail=detail, tokens=tokens)


def _tokens_from_dict(raw: object, where: str, version: int) -> Optional[Tokens]:
    if raw is None:
        return None
    raw = _object(raw, frozenset(_TOKEN_NAMES[version]), where)
    counts = _counts(raw, _TOKEN_NAMES[version])
    if counts is None:
        raise LedgerError(f"{where} values must be non-negative integers")
    return Tokens(**{"requests": None, **counts})


def write_atomic(path: str, ledger: RunLedger) -> None:
    """Replace `path` with the ledger's JSON so that a crash at any point
    leaves either the old file or the new one."""
    directory = os.path.dirname(os.path.abspath(path))
    data = ledger.to_json().encode("utf-8")
    fd, tmp = tempfile.mkstemp(prefix="." + os.path.basename(path) + ".", suffix=".tmp", dir=directory)
    try:
        try:
            view = memoryview(data)
            while view:
                written = os.write(fd, view)
                view = view[written:]
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    dir_fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(dir_fd)
    finally:
        os.close(dir_fd)


def load(path: str) -> RunLedger:
    with open(path, encoding="utf-8") as handle:
        return RunLedger.from_json(handle.read())
