#!/usr/bin/env python3
"""Load a kept report dir as the baseline a run is compared against.

Stdlib only. The baseline is named only by the path the caller gives;
nothing here looks for "the latest" report. A kept report dir is
`report-<stamp>/` holding `cells.jsonl` (cells_record), a byte copy of
the run's `run.json` (ledger) and `triage.md`, which the triage step
writes and nothing here ever reads.

A dir is eligible only when every rule holds; the first that fails raises
BaselineRefused naming its token, checked in this order:

  baseline-missing          the dir is not a directory named
                            `report-<YYYYmmddTHHMMSSZ>` (a symlink at the
                            dir included), or `cells.jsonl` or `run.json`
                            is absent, a symlink or unreadable
  baseline-schema           `cells.jsonl` is refused by cells_record (its
                            schema is not one cells_record reads, or any
                            line is not exactly what that schema holds), or
                            `run.json` is refused by ledger.from_json, is
                            not schema 2, or records no identity, no
                            image or no cell_timeout_s (report.py renders
                            no other run.json)
  baseline-hash             the header's run_json_sha256 is not the sha256
                            of the `run.json` copy
  baseline-incomplete       the header says the report was not COMPLETE,
                            run.json records a run_stop, or a cell's
                            outcome is TIMEOUT, CAP_REACHED, INTERRUPTED
                            or INCOMPLETE
  baseline-partial          the header says the run was not the full
                            expansion of its matrix (an --only run)
  baseline-ids              the cell ids in `cells.jsonl` are not the cell
                            ids in `run.json`
  baseline-untriaged        `triage.md` is absent, empty, or not a regular
                            file (a symlink included)
  baseline-self             (with a current run) the `run.json` copy has
                            the current run's bytes
  baseline-no-shared-cells  (with a current run, or with the planned ids
                            in `--check`) no cell id is in both

Usage
  baseline.py --check DIR [--root REPO]
    Checks DIR before a run: every rule but baseline-self, with the shared
    cells taken against the cells matrix.expand plans from REPO's on-disk
    cells.tsv, models.tsv, lane configs and cases (default: the checkout
    holding this script). baseline-self needs the run itself, so report.py
    checks it; the output says it was not checked here.

Exit: 0 accepted (`baseline accepted: <stamp> commit <c>`), 2 refused
(`baseline refused: <token> (<detail>)`), a usage error or a planned
matrix that does not expand (stderr only).

Public API
  TOKENS                      every refusal token, in check order
  BaselineRefused             .token (one of TOKENS) and .detail
  Current                     (run_json bytes, cell ids) of the run being
                              reported
  Baseline                    stamp, commit, header, records, ledger
  load(directory, current)    Baseline, or BaselineRefused
  check(directory, planned)   load without a current run, plus shared
                              cells against `planned` ids
"""

from __future__ import annotations

import hashlib
import os
import re
import stat
import sys
from dataclasses import dataclass
from typing import Collection, NamedTuple, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import cells_record  # noqa: E402
import lane_verdict  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
import nofollow  # noqa: E402
from cells_record import Header, Record  # noqa: E402
from ledger import Outcome, RunLedger  # noqa: E402

MISSING = "baseline-missing"
SCHEMA = "baseline-schema"
HASH = "baseline-hash"
INCOMPLETE = "baseline-incomplete"
PARTIAL = "baseline-partial"
IDS = "baseline-ids"
UNTRIAGED = "baseline-untriaged"
SELF = "baseline-self"
NO_SHARED_CELLS = "baseline-no-shared-cells"
TOKENS = (MISSING, SCHEMA, HASH, INCOMPLETE, PARTIAL, IDS, UNTRIAGED, SELF, NO_SHARED_CELLS)

CELLS_JSONL = "cells.jsonl"
RUN_JSON = "run.json"
TRIAGE_MD = "triage.md"
DIR_NAME_RE = re.compile(r"^report-([0-9]{8}T[0-9]{6}Z)$")
INCOMPLETE_OUTCOMES = frozenset({Outcome.TIMEOUT, Outcome.CAP_REACHED, Outcome.INTERRUPTED, Outcome.INCOMPLETE})
EXIT_ACCEPTED, EXIT_REFUSED = 0, 2

_OPEN_FLAGS = os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)


class BaselineRefused(Exception):
    def __init__(self, token: str, detail: str) -> None:
        super().__init__(f"{token}: {detail}")
        self.token = token
        self.detail = detail


class Current(NamedTuple):
    run_json: bytes
    ids: Collection[str]


@dataclass(frozen=True)
class Baseline:
    stamp: str
    commit: str
    header: Header
    records: Tuple[Record, ...]
    ledger: RunLedger


def _stamp(directory: str) -> str:
    match = DIR_NAME_RE.fullmatch(os.path.basename(directory.rstrip("/")))
    if match is None:
        raise BaselineRefused(MISSING, "the dir is not named report-<stamp>")
    return match.group(1)


def _read(dir_fd: int, name: str) -> bytes:
    try:
        fd = os.open(name, _OPEN_FLAGS, dir_fd=dir_fd)
    except FileNotFoundError:
        raise BaselineRefused(MISSING, f"no {name}") from None
    except OSError as exc:
        raise BaselineRefused(MISSING, f"{name} unreadable: {exc.__class__.__name__}") from None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise BaselineRefused(MISSING, f"{name} is not a regular file")
        chunks = []
        while True:
            chunk = os.read(fd, 1 << 20)
            if not chunk:
                return b"".join(chunks)
            chunks.append(chunk)
    finally:
        os.close(fd)


def _cells(raw: bytes) -> cells_record.Cells:
    try:
        return cells_record.load(raw.decode("ascii"))
    except UnicodeDecodeError:
        raise BaselineRefused(SCHEMA, f"{CELLS_JSONL}: not ASCII") from None
    except cells_record.CellsRecordError as exc:
        raise BaselineRefused(SCHEMA, f"{CELLS_JSONL}: {exc}") from None


def _ledger(raw: bytes) -> Tuple[RunLedger, str]:
    """The run.json copy and the commit its identity records."""
    try:
        led = RunLedger.from_json(raw.decode("utf-8"))
    except UnicodeDecodeError:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: not UTF-8") from None
    except ledger.LedgerError as exc:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: {exc}") from None
    if led.schema_version != 2:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: schema {led.schema_version} records no identity")
    if led.identity is None:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: identity is null")
    if led.inputs.image is None:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: image is null")
    if led.cell_timeout_s is None:
        raise BaselineRefused(SCHEMA, f"{RUN_JSON}: cell_timeout_s is null")
    return led, led.identity.commit


def _require_complete(header: Header, records: Sequence[Record], led: RunLedger) -> None:
    if not header.complete:
        raise BaselineRefused(INCOMPLETE, "the baseline report was INCOMPLETE")
    if led.run_stop is not None:
        raise BaselineRefused(INCOMPLETE, f"run.json records run_stop {led.run_stop.value}")
    stopped = sorted(r.id for r in records if r.outcome in INCOMPLETE_OUTCOMES)
    if stopped:
        raise BaselineRefused(INCOMPLETE, f"{len(stopped)} cell(s) did not finish, first {stopped[0]}")


def _require_same_ids(records: Sequence[Record], led: RunLedger) -> None:
    recorded = {r.id for r in records}
    planned = {e.spec.id for e in led.entries}
    if recorded != planned:
        raise BaselineRefused(IDS, f"{len(planned - recorded)} run.json id(s) without a record, "
                                   f"{len(recorded - planned)} record(s) not in run.json")


def _require_triaged(dir_fd: int) -> None:
    try:
        info = os.stat(TRIAGE_MD, dir_fd=dir_fd, follow_symlinks=False)
    except FileNotFoundError:
        raise BaselineRefused(UNTRIAGED, f"no {TRIAGE_MD}") from None
    except OSError as exc:
        raise BaselineRefused(UNTRIAGED, f"{TRIAGE_MD} unreadable: {exc.__class__.__name__}") from None
    if not stat.S_ISREG(info.st_mode):
        raise BaselineRefused(UNTRIAGED, f"{TRIAGE_MD} is not a regular file")
    if info.st_size == 0:
        raise BaselineRefused(UNTRIAGED, f"{TRIAGE_MD} is empty")


def _require_shared(baseline_ids: Collection[str], ids: Collection[str]) -> None:
    if not set(baseline_ids) & set(ids):
        raise BaselineRefused(NO_SHARED_CELLS, "no cell id is in both runs")


def _load_open(dir_fd: int, stamp: str, current: Optional[Current]) -> Baseline:
    cells_raw, run_raw = _read(dir_fd, CELLS_JSONL), _read(dir_fd, RUN_JSON)
    cells = _cells(cells_raw)
    led, commit = _ledger(run_raw)
    if hashlib.sha256(run_raw).hexdigest() != cells.header.run_json_sha256:
        raise BaselineRefused(HASH, f"{CELLS_JSONL} names other {RUN_JSON} bytes than the copy")
    _require_complete(cells.header, cells.records, led)
    if cells.header.partial:
        raise BaselineRefused(PARTIAL, "the baseline run was not the full matrix")
    _require_same_ids(cells.records, led)
    _require_triaged(dir_fd)
    if current is not None:
        if current.run_json == run_raw:
            raise BaselineRefused(SELF, "the baseline is the run being reported")
        _require_shared([r.id for r in cells.records], current.ids)
    return Baseline(stamp=stamp, commit=commit, header=cells.header,
                    records=cells.records, ledger=led)


def load(directory: str, current: Optional[Current] = None) -> Baseline:
    """The baseline in `directory`, every rule checked; baseline-self and
    baseline-no-shared-cells only when `current` is given."""
    stamp = _stamp(directory)
    try:
        dir_fd = nofollow.open_dir(directory)
    except nofollow.DirRefused as exc:
        raise BaselineRefused(MISSING, f"the dir: {exc.detail}") from None
    try:
        return _load_open(dir_fd, stamp, current)
    finally:
        os.close(dir_fd)


def check(directory: str, planned: Collection[str]) -> Baseline:
    """load() before a run exists: shared cells against the `planned` ids,
    never baseline-self."""
    baseline = load(directory)
    _require_shared([r.id for r in baseline.records], planned)
    return baseline


def _parse(argv: Sequence[str]) -> Tuple[str, str]:
    opts = {}
    rest = list(argv)
    while rest:
        if rest[0] not in ("--check", "--root") or len(rest) < 2 or rest[0] in opts:
            raise ValueError(f"unknown, repeated or incomplete option {rest[0]!r}")
        opts[rest[0]] = rest[1]
        rest = rest[2:]
    if "--check" not in opts:
        raise ValueError("--check is required")
    return opts["--check"], opts.get("--root", os.path.join(HERE, "..", ".."))


def _planned_ids(root: str) -> Tuple[str, ...]:
    paths = matrix.Paths.from_root(root)
    try:
        rows = matrix.load_rows(paths)
    except (matrix.MatrixError, matrix.lane_configs.ParseError, OSError, UnicodeDecodeError) as exc:
        raise lane_verdict.DenominatorUnavailable(exc.__class__.__name__) from None
    return tuple(spec.id for spec in lane_verdict.denominator(paths, rows))


def main(argv: Sequence[str]) -> int:
    try:
        directory, root = _parse(argv)
    except ValueError as exc:
        print(f"baseline: {exc}", file=sys.stderr)
        return EXIT_REFUSED
    try:
        planned = _planned_ids(root)
    except lane_verdict.DenominatorUnavailable as exc:
        print(f"baseline: planned matrix unavailable: {exc}", file=sys.stderr)
        return EXIT_REFUSED
    try:
        baseline = check(directory, planned)
    except BaselineRefused as refused:
        print(f"baseline refused: {refused.token} ({refused.detail})")
        return EXIT_REFUSED
    print(f"baseline accepted: {baseline.stamp} commit {baseline.commit}")
    print(f"not checked: {SELF} (report.py checks it against the run)")
    return EXIT_ACCEPTED


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
