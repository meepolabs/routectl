"""cells.jsonl: one record per cell of a run, kept with its report for good.

Stdlib only: no clock, no logging, and the only file read is the
committed refusal_rules.tsv (the FAILED and NOT_RUN reasons a refusal
rule can give). A published report keeps
this record beside report.md and a byte copy of run.json, and a later run
is compared against it cell by cell, so it is a contract between releases:
the writer emits exactly one layout and the loader refuses anything else.

Format (ASCII, one JSON object per line, every line ending in "\\n"):

  line 1, the header
    {"complete": bool, "partial": bool, "run_json_sha256": "<64 hex>",
     "schema": "routectl-wire-watch-cells/2"}
      complete         the report's own status was COMPLETE
      partial          the run's cell ids are not the full expansion of the
                       committed matrix (an --only run)
      run_json_sha256  sha256 of the run.json bytes kept beside this file
  one line per ledger cell, in ledger order
    {"check_incomplete": bool | null, "driver_rc": int | null,
     "findings": [...], "id": "<cell id>", "markers": [...],
     "outcome": "<Outcome>", "reason": "<token>" | null}
      id         ledger.CELL_ID_RE, at most ledger.CELL_ID_MAX characters,
                 each id once
      outcome    a ledger.Outcome value
      reason     the outcome's reason token, or null; closed per outcome
                 (reasons()): null on PASS, FINDING, TIMEOUT and
                 INTERRUPTED; on NOT_RUN a ledger.NotRunReason; on FAILED
                 classify's `ingress` or `driver` or a FAILED reason of
                 refusal_rules.tsv; on CAP_REACHED a ledger.CapReason; on
                 INCOMPLETE an evidence.IncompleteReason, classify's
                 FINDINGS_TRUNCATED, `not-terminal`, `bound-stopped` or
                 `wire-check`
      driver_rc  the driver's exit from the cell's evidence, or null
      check_incomplete
                 whether a wire check of the cell ended `incomplete`, or
                 null when no usable evidence says; false on PASS (which
                 needs every check clean) and never null on FINDING (which
                 is only read from evidence). A reader derives completion
                 and coverage from driver_rc and this (classify.covers),
                 and no field states them
      markers    classify's FINDING causes that carry no finding row:
                 `local-refusal:<reason>` (classify.REFUSAL_REASONS),
                 `learned-negative`, `parser-unlocalized`,
                 `verdicts-learned`; the loader also accepts the retired
                 `check-loss` (RETIRED_MARKERS), which earlier reports
                 wrote beside a cell's loss rows
      findings   one object per distinct finding, sorted:
        {"lane": "<ingress>-><egress>", "leg": "request" | "response" |
         "unknown", "path": "<wire path>" | null, "path_class": "<class>",
         "source": "<source>"}
        path_class  one of classify.PATH_CLASSES (a loss) or `unrepaired`
        leg/path    `unknown` with a null path is a loss the daemon's
                    finding ring dropped; every other finding has a leg
                    and a path in the daemon's pointer shape
        source      closed: `routectl: undeclared change` on a loss,
                    `upstream rejected (<provenance>)` on an unrepaired
                    rejection (classify.PROVENANCES)

      findings and markers are non-empty on a FINDING record (at least one
      of the two; classify reads a FINDING only from a finding row, a loss
      counter, which always leaves a row, or a marker) and empty on every
      other outcome: a comparison trusts every key a baseline record holds.
      Findings kept from a stopped or refused session
      (classify.CellResult.uncounted) are shown in report.md and never
      written here.

Keys are sorted on every line; a finding's count is not kept (a comparison
keys on presence). Raw strings are JSON-escaped, never Markdown-escaped: a
reader that renders them as Markdown passes them through mdtext.esc.

The loader refuses, naming the line: a non-ASCII byte, a blank line or a
missing final newline, a line strict_json refuses, a missing or unknown
key, a value outside its vocabulary or shape, findings or markers off a
FINDING record or a FINDING record with neither, a duplicate cell id, and
a first line that is not a header. A header whose schema string is neither
SCHEMA nor SCHEMA_V1 raises SchemaUnknown before anything else on it is
read: a change to what a record means bumps SCHEMA.

SCHEMA_V1 is read and never written, so a report kept under it stays usable
as a baseline. Its records are the same without check_incomplete, and each
schema accepts exactly its own keys. A PASS there loads as false, since PASS
needs every check clean; every other record loads as None, because nothing
in it says whether a check ended incomplete.

Public API
  SCHEMA                         "routectl-wire-watch-cells/2"
  SCHEMA_V1                      "routectl-wire-watch-cells/1", read only
  SOURCE_LOSS, SOURCE_REJECTED   the closed finding sources
  CellsRecordError               ValueError: text the loader refuses
  SchemaUnknown                  CellsRecordError: the header's schema is unknown
  Header, FindingRecord, Record, Cells
                                 frozen dataclasses
  RULES_TSV                      the refusal table whose reasons a record may carry
  reasons()                      {Outcome: the reasons it may carry, None for none}
  finding_records(findings)      distinct FindingRecords, sorted
  records(results)               one Record per classify.CellResult
  text(header, records)          the file's text; refuses what load would
  load(text)                     Cells, or CellsRecordError
"""

from __future__ import annotations

import functools
import json
import os
import re
import sys
from dataclasses import dataclass
from types import MappingProxyType
from typing import Callable, Dict, FrozenSet, Iterable, List, Mapping, Optional, Sequence, Tuple, TypeVar

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import classify  # noqa: E402
import evidence  # noqa: E402
import ledger  # noqa: E402
import refusal  # noqa: E402
import strict_json  # noqa: E402
from classify import CellResult, Finding  # noqa: E402
from ledger import CapReason, NotRunReason, Outcome  # noqa: E402

SCHEMA = "routectl-wire-watch-cells/2"
SCHEMA_V1 = "routectl-wire-watch-cells/1"
SOURCE_LOSS = "routectl: undeclared change"
SOURCE_REJECTED = "upstream rejected ({})"

HEADER_KEYS: FrozenSet[str] = frozenset({"schema", "complete", "partial", "run_json_sha256"})
RECORD_KEYS_V1: FrozenSet[str] = frozenset({"id", "outcome", "reason", "driver_rc", "findings", "markers"})
RECORD_KEYS: FrozenSet[str] = RECORD_KEYS_V1 | {"check_incomplete"}
FINDING_KEYS: FrozenSet[str] = frozenset({"lane", "leg", "path_class", "path", "source"})
FINDING_LEGS = classify.LEGS + (classify.LEG_UNKNOWN,)
FINDING_CLASSES = classify.PATH_CLASSES + (classify.REJECTION_CLASS,)
# Markers a kept record may hold that classify no longer emits; a kept
# report stays loadable as a baseline.
RETIRED_MARKERS: FrozenSet[str] = frozenset({"check-loss"})
MARKERS: FrozenSet[str] = frozenset(
    {classify.MARKER_LOCAL_REFUSAL + reason for reason in classify.REFUSAL_REASONS}
    | {classify.MARKER_LEARNED_NEGATIVE, classify.MARKER_PARSER_UNLOCALIZED,
       classify.MARKER_VERDICTS_LEARNED}
) | RETIRED_MARKERS
OUTCOMES: Mapping[str, Outcome] = {o.value: o for o in Outcome}
RULES_TSV = os.path.join(os.path.dirname(os.path.abspath(__file__)), "refusal_rules.tsv")
# Reasons classify writes as literals, with no constant to import;
# test_cells_record welds them to classify.py.
CLASSIFY_FAILED_REASONS = ("ingress", "driver")
CLASSIFY_INCOMPLETE_REASONS = ("not-terminal", "bound-stopped", "wire-check")


class CellsRecordError(ValueError):
    """Text the loader refuses; the message names the line."""


class SchemaUnknown(CellsRecordError):
    """The header names a schema other than SCHEMA and SCHEMA_V1."""


@dataclass(frozen=True)
class Header:
    complete: bool
    partial: bool
    run_json_sha256: str
    # The schema the text was read under; text() writes SCHEMA whatever it is.
    schema: str = SCHEMA


@dataclass(frozen=True)
class FindingRecord:
    lane: str
    leg: str
    path_class: str
    path: Optional[str]
    source: str


@dataclass(frozen=True)
class Record:
    id: str
    outcome: Outcome
    reason: Optional[str]
    driver_rc: Optional[int]
    check_incomplete: Optional[bool]
    findings: Tuple[FindingRecord, ...]
    markers: Tuple[str, ...]


@dataclass(frozen=True)
class Cells:
    header: Header
    records: Tuple[Record, ...]


@functools.lru_cache(maxsize=1)
def reasons() -> Mapping[Outcome, FrozenSet[Optional[str]]]:
    """Raises CellsRecordError when refusal_rules.tsv does not load."""
    try:
        rules = refusal.load_rules(RULES_TSV)
    except (refusal.RefusalError, OSError, UnicodeDecodeError) as exc:
        raise CellsRecordError(f"refusal rules unreadable: {exc.__class__.__name__}") from None

    def ruled(outcome: Outcome) -> FrozenSet[Optional[str]]:
        return frozenset(r.reason for r in rules if r.outcome is outcome)

    def stopped(outcome: Outcome) -> FrozenSet[Optional[str]]:
        return frozenset(reason for out, reason in classify.STOP_OUTCOMES.values() if out is outcome)

    return MappingProxyType({
        Outcome.PASS: frozenset({None}),
        Outcome.FINDING: frozenset({None}),
        Outcome.NOT_RUN: frozenset(r.value for r in NotRunReason) | ruled(Outcome.NOT_RUN),
        Outcome.FAILED: frozenset(CLASSIFY_FAILED_REASONS) | ruled(Outcome.FAILED),
        Outcome.TIMEOUT: stopped(Outcome.TIMEOUT),
        Outcome.CAP_REACHED: frozenset(r.value for r in CapReason) | stopped(Outcome.CAP_REACHED),
        Outcome.INTERRUPTED: stopped(Outcome.INTERRUPTED),
        Outcome.INCOMPLETE: frozenset(CLASSIFY_INCOMPLETE_REASONS) | {classify.FINDINGS_TRUNCATED}
        | frozenset(r.value for r in evidence.IncompleteReason),
    })


# --- writer ----------------------------------------------------------------

def finding_source(path_class: str, provenance: Optional[str]) -> str:
    if path_class in classify.PATH_CLASSES:
        return SOURCE_LOSS
    if path_class == classify.REJECTION_CLASS and provenance in classify.PROVENANCES:
        return SOURCE_REJECTED.format(provenance)
    raise ValueError(f"no source for path_class {path_class!r} with provenance {provenance!r}")


def _finding_order(f: FindingRecord) -> Tuple[str, str, str, bool, str, str]:
    return (f.lane, f.leg, f.path_class, f.path is None, f.path or "", f.source)


def finding_records(findings: Iterable[Finding]) -> Tuple[FindingRecord, ...]:
    distinct = {
        FindingRecord(f.lane, f.leg, f.path_class, f.path, finding_source(f.path_class, f.provenance))
        for f in findings
    }
    return tuple(sorted(distinct, key=_finding_order))


def records(results: Sequence[CellResult]) -> Tuple[Record, ...]:
    return tuple(
        Record(id=r.entry.spec.id, outcome=r.outcome, reason=r.reason, driver_rc=r.driver_rc,
               check_incomplete=r.check_incomplete, findings=finding_records(r.findings), markers=tuple(r.markers))
        for r in results
    )


def _header_doc(header: Header) -> Dict[str, object]:
    return {"schema": SCHEMA, "complete": header.complete, "partial": header.partial,
            "run_json_sha256": header.run_json_sha256}


def _record_doc(record: Record) -> Dict[str, object]:
    return {
        "id": record.id, "outcome": record.outcome.value, "reason": record.reason,
        "driver_rc": record.driver_rc, "check_incomplete": record.check_incomplete, "markers": list(record.markers),
        "findings": [{"lane": f.lane, "leg": f.leg, "path_class": f.path_class, "path": f.path,
                      "source": f.source} for f in record.findings],
    }


def text(header: Header, recs: Sequence[Record]) -> str:
    """The file's text. Refuses (CellsRecordError) what load would refuse,
    so nothing is ever written that a later run cannot read back."""
    docs = [_header_doc(header)] + [_record_doc(r) for r in recs]
    out = "".join(json.dumps(doc, ensure_ascii=True, sort_keys=True) + "\n" for doc in docs)
    load(out)
    return out


# --- loader ----------------------------------------------------------------

def _object(value: object, keys: FrozenSet[str], what: str) -> Mapping[str, object]:
    if not isinstance(value, dict):
        raise CellsRecordError(f"{what} is not an object")
    if set(value) != keys:
        unknown, missing = sorted(set(value) - keys), sorted(keys - set(value))
        raise CellsRecordError(f"{what} keys: unknown {unknown}, missing {missing}")
    return value


def _bool(value: object, what: str) -> bool:
    if not isinstance(value, bool):
        raise CellsRecordError(f"{what} is not a boolean")
    return value


def _token(value: object, pattern: "re.Pattern[str]", limit: int, what: str) -> str:
    if not isinstance(value, str) or len(value) > limit or not pattern.fullmatch(value):
        raise CellsRecordError(f"{what} is not a valid token")
    return value


def _one_of(value: object, vocab: Iterable[str], what: str) -> str:
    if not isinstance(value, str) or value not in vocab:
        raise CellsRecordError(f"{what} is outside its vocabulary")
    return value


def _list(value: object, what: str) -> List[object]:
    if not isinstance(value, list):
        raise CellsRecordError(f"{what} is not a list")
    return value


_T = TypeVar("_T")


def _distinct(items: Sequence[_T], what: str) -> Tuple[_T, ...]:
    if len(set(items)) != len(items):
        raise CellsRecordError(f"{what} repeats an entry")
    return tuple(items)


def _header(doc: object) -> Header:
    schema = doc.get("schema") if isinstance(doc, dict) else None
    if not isinstance(schema, str):
        raise CellsRecordError("header missing: the first line names no schema")
    if schema not in (SCHEMA, SCHEMA_V1):
        raise SchemaUnknown(f"schema {schema!r} is neither {SCHEMA} nor {SCHEMA_V1}")
    raw = _object(doc, HEADER_KEYS, "header")
    return Header(
        complete=_bool(raw["complete"], "complete"),
        partial=_bool(raw["partial"], "partial"),
        run_json_sha256=_token(raw["run_json_sha256"], ledger.SHA256_RE, 64, "run_json_sha256"),
        schema=schema,
    )


def _path(leg: str, path: object) -> Optional[str]:
    if leg == classify.LEG_UNKNOWN:
        if path is not None:
            raise CellsRecordError("finding at leg unknown carries a path")
        return None
    if not isinstance(path, str) or not classify.is_wire_path(path):
        raise CellsRecordError("finding path is not a wire path")
    return path


def _finding(value: object) -> FindingRecord:
    raw = _object(value, FINDING_KEYS, "finding")
    lane = raw["lane"]
    if not isinstance(lane, str) or not classify.LANE_LABEL_RE.fullmatch(lane):
        raise CellsRecordError("finding lane is not a lane label")
    leg = _one_of(raw["leg"], FINDING_LEGS, "finding leg")
    path_class = _one_of(raw["path_class"], FINDING_CLASSES, "finding path_class")
    if leg == classify.LEG_UNKNOWN and path_class == classify.REJECTION_CLASS:
        raise CellsRecordError("rejection finding at leg unknown")
    sources = (SOURCE_LOSS,) if path_class != classify.REJECTION_CLASS else tuple(
        SOURCE_REJECTED.format(p) for p in classify.PROVENANCES)
    source = _one_of(raw["source"], sources, "finding source")
    return FindingRecord(lane, leg, path_class, _path(leg, raw["path"]), source)


def _driver_rc(value: object) -> Optional[int]:
    if value is not None and (not isinstance(value, int) or isinstance(value, bool)):
        raise CellsRecordError("driver_rc is not an integer or null")
    return value


def _reason(outcome: Outcome, value: object) -> Optional[str]:
    if value is not None and not isinstance(value, str):
        raise CellsRecordError("reason is not a string or null")
    if value not in reasons()[outcome]:
        raise CellsRecordError(f"reason is not one {outcome.value} carries")
    return value


def _require_finding_causes(record: Record) -> Record:
    has_cause = bool(record.findings or record.markers)
    if record.outcome is Outcome.FINDING and not has_cause:
        raise CellsRecordError("FINDING record carries no finding and no marker")
    if record.outcome is not Outcome.FINDING and has_cause:
        raise CellsRecordError(f"{record.outcome.value} record carries findings or markers")
    return record


def _check_incomplete(outcome: Outcome, value: object) -> Optional[bool]:
    if value is not None and not isinstance(value, bool):
        raise CellsRecordError("check_incomplete is not a boolean or null")
    if outcome is Outcome.PASS and value is not False:
        raise CellsRecordError("check_incomplete is not false on a PASS record")
    if outcome is Outcome.FINDING and value is None:
        raise CellsRecordError("check_incomplete is null on a FINDING record")
    return value


def _check_incomplete_v1(outcome: Outcome) -> Optional[bool]:
    return False if outcome is Outcome.PASS else None


def _record(doc: object, schema: str) -> Record:
    is_v1 = schema == SCHEMA_V1
    raw = _object(doc, RECORD_KEYS_V1 if is_v1 else RECORD_KEYS, "record")
    outcome = OUTCOMES[_one_of(raw["outcome"], OUTCOMES, "outcome")]
    return _require_finding_causes(Record(
        id=_token(raw["id"], ledger.CELL_ID_RE, ledger.CELL_ID_MAX, "id"),
        outcome=outcome,
        reason=_reason(outcome, raw["reason"]),
        driver_rc=_driver_rc(raw["driver_rc"]),
        check_incomplete=(_check_incomplete_v1(outcome) if is_v1
                          else _check_incomplete(outcome, raw["check_incomplete"])),
        findings=_distinct([_finding(f) for f in _list(raw["findings"], "findings")], "findings"),
        markers=_distinct([_one_of(m, MARKERS, "marker") for m in _list(raw["markers"], "markers")], "markers"),
    ))


def _lines(body: str) -> List[str]:
    if not body.isascii():
        raise CellsRecordError("not ASCII")
    if not body:
        raise CellsRecordError("header missing: empty text")
    if not body.endswith("\n"):
        raise CellsRecordError("the last line does not end in a newline")
    lines = body[:-1].split("\n")
    for number, line in enumerate(lines, 1):
        if not line.strip():
            raise CellsRecordError(f"line {number}: blank")
    return lines


def _parsed(number: int, line: str, read: Callable[[object], _T]) -> _T:
    try:
        return read(strict_json.loads(line))
    except strict_json.StrictJsonError as exc:
        raise CellsRecordError(f"line {number}: {exc.detail}") from None
    except SchemaUnknown as exc:
        raise SchemaUnknown(f"line {number}: {exc}") from None
    except CellsRecordError as exc:
        raise CellsRecordError(f"line {number}: {exc}") from None


def load(body: str) -> Cells:
    lines = _lines(body)
    header = _parsed(1, lines[0], _header)
    seen: set[str] = set()
    recs: List[Record] = []
    for number, line in enumerate(lines[1:], 2):
        record = _parsed(number, line, lambda doc: _record(doc, header.schema))
        if record.id in seen:
            raise CellsRecordError(f"line {number}: duplicate id {record.id}")
        seen.add(record.id)
        recs.append(record)
    return Cells(header, tuple(recs))
