"""What a cell's evidence says about its requests and attempts, shown and
never judged.

Stdlib only. `read` takes the usage.json panel data and the parsed
upstream_errors.jsonl rows, and returns the counts report.md shows. No
outcome, coverage, record or comparison reads them. A count or group this
module cannot read raises Shape, which classify turns into
INCOMPLETE(snapshot-shape): the report never shows a guess.

TOTALS_COUNTS and OBSERVATION_COUNTS name every count of the daemon's
`UsageTotals` and `WindowObservation` that decides nothing and is not a
token column, in the order shown; test_traffic welds them to the Rust
source, so a new field fails there until it is placed.

A group is one (alias, provider, model, upstream) of the panel. The daemon
sums `ok` and `errors` over the groups to make the totals, so groups that do
not add up are refused. A provider or model is null when the request reached
no target.

A failure is one upstream answer with an error status, by provider kind and
status. The row does not name the provider, or the request it served. A
token-count request's failure has a row too, though no total or group counts
that request; a failure with no HTTP status has none.

Public API
  Shape                          ValueError: a value outside the panel's shape
  COUNT_MAX                      the largest count read
  count_field(row, key)          row[key] as a count, else Shape
  TOTALS_COUNTS, OBSERVATION_COUNTS
                                 ((field, what it counts), ...)
  Target, Failure, Traffic       frozen dataclasses
  read(usage, upstream_errors)   Traffic
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
from typing import Mapping, Optional, Sequence, Tuple

from evidence import UpstreamError

# The largest count read from a health row or the usage panel. The daemon adds
# one per event within a single cell, far below it, and a JSON reader loses
# integer precision past 2**53.
COUNT_MAX = 2**32

TOTALS_COUNTS: Tuple[Tuple[str, str], ...] = (
    ("ok", "requests answered"),
    ("client_disconnect_total", "requests whose client left before the end"),
    ("cancelled_total", "requests cancelled with no upstream failure and no client seen leaving"),
    ("server_tool_calls", "tool calls the provider ran itself"),
    ("cache_read_present", "requests that reported a cache read value"),
    ("cache_write_present", "requests that reported a cache write value"),
)
OBSERVATION_COUNTS: Tuple[Tuple[str, str], ...] = (
    ("wire_losses", "losses the wire check found"),
    ("translation_drops", "kinds of content dropped in translation, each counted once per request"),
    ("local_refusals", "requests or replies routectl refused itself"),
    ("field_repairs", "request fields routectl repaired"),
    ("missing_terminals", "streams that ended without their last event, over every attempt"),
    ("request_caused_failures", "failed attempts the request itself caused"),
    ("excluded_endpoint", "targets passed over because an earlier failure excluded their endpoint"),
    ("excluded_model", "targets passed over because an earlier failure excluded their model"),
    ("excluded_target", "targets passed over because an earlier failure excluded them"),
    ("excluded_probe_run", "targets passed over for the rest of a probe run"),
    ("gap_rows", "times the usage ledger lost requests (such a cell normally has no readable evidence)"),
    ("gap_dropped", "requests the usage ledger lost"),
)


class Shape(ValueError):
    """A health row or usage count the report cannot read; names the field."""


@dataclass(frozen=True)
class Target:
    """The requests one provider and model answered."""

    provider: Optional[str]
    model: Optional[str]
    answered: int


@dataclass(frozen=True)
class Failure:
    provider_kind: str
    status: int
    count: int


@dataclass(frozen=True)
class Traffic:
    # (field, count), TOTALS_COUNTS then OBSERVATION_COUNTS order.
    counts: Tuple[Tuple[str, int], ...]
    # The targets that answered at least one request, sorted by name.
    answered_by: Tuple[Target, ...]
    # Sorted by provider kind and status.
    failures: Tuple[Failure, ...]

    def count(self, name: str) -> int:
        return dict(self.counts)[name]


def count_field(row: object, key: str) -> int:
    value = row.get(key) if isinstance(row, dict) else None
    if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= COUNT_MAX:
        raise Shape(key)
    return value


def _name(group: object, key: str) -> Optional[str]:
    if not isinstance(group, dict) or key not in group:
        raise Shape(f"groups {key}")
    value = group[key]
    if value is not None and not isinstance(value, str):
        raise Shape(f"groups {key}")
    return value


def _answered_by(usage: Mapping[str, object]) -> Tuple[Target, ...]:
    groups = usage.get("groups")
    if not isinstance(groups, list):
        raise Shape("groups")
    for key in ("ok", "errors"):
        if sum(count_field(group, key) for group in groups) != count_field(usage.get("totals"), key):
            raise Shape(f"groups do not add up to {key}")
    answered: Counter[Tuple[Optional[str], Optional[str]]] = Counter()
    for group in groups:
        answered[_name(group, "provider"), _name(group, "model")] += count_field(group, "ok")
    return tuple(sorted((Target(provider, model, n) for (provider, model), n in answered.items() if n),
                        key=lambda t: (t.provider or "", t.model or "")))


def read(usage: Mapping[str, object], upstream_errors: Sequence[UpstreamError]) -> Traffic:
    counts = [(name, count_field(usage.get("totals"), name)) for name, _ in TOTALS_COUNTS]
    counts += [(name, count_field(usage.get("observation"), name)) for name, _ in OBSERVATION_COUNTS]
    failed = Counter((e.provider_kind, e.status) for e in upstream_errors)
    return Traffic(counts=tuple(counts), answered_by=_answered_by(usage),
                   failures=tuple(Failure(kind, status, n) for (kind, status), n in sorted(failed.items())))
