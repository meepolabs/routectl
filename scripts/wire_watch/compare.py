"""Compare a run with a baseline run: what changed between the two.

Stdlib only, pure: no file, no clock, no logging. Callers load both runs
(ledger.from_json over each run.json) and render the result; nothing here
decides a status, a block or a pass.

The comparison has two halves.

Inputs: what each run was given, from the two recorded ledger.RunInputs.
`diff_inputs` lists models new, gone, tier changed and upstream changed,
keyed by (lane, nickname) from `inputs.models`, and each harness pin and
compiled client version that changed, as old -> new. A version change
never splits a cell: cells still match by cell id. A (lane, nickname)
whose upstream changed is a different model under the same name, so it is
put in `baseline_less`: its cells get no baseline.

Cells: what each run's cells did, matched by cell id. A finding is keyed
per cell, so a finding already present in one baseline cell cannot hide
the same finding newly present in another, and every key of a cell whose
(lane, nickname) is in `baseline_less` is new.

Both inputs must be schema 2 (harness, compiled clients and models
recorded) and hold each (lane, nickname) once; otherwise CompareError.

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
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Dict, FrozenSet, Tuple

from harness_summary import HARNESS_LABELS, PRESENTED_CLIENTS
from ledger import CompiledClients, HarnessPins, ModelRow, RunInputs

ModelKey = Tuple[str, str]


class CompareError(Exception):
    pass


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


def _models_by_key(inputs: RunInputs, side: str) -> Dict[ModelKey, ModelRow]:
    if inputs.models is None:
        raise CompareError(f"{side} inputs record no models (schema 1)")
    by_key: Dict[ModelKey, ModelRow] = {}
    for row in inputs.models:
        key = (row.lane, row.nickname)
        if key in by_key:
            raise CompareError(f"{side} inputs list lane {row.lane} nickname {row.nickname} twice")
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
        raise CompareError(f"{side} inputs record no harness pins (schema 1)")
    return inputs.harness


def _compiled(inputs: RunInputs, side: str) -> CompiledClients:
    if inputs.compiled_clients is None:
        raise CompareError(f"{side} inputs record no compiled clients (schema 1)")
    return inputs.compiled_clients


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
    )
