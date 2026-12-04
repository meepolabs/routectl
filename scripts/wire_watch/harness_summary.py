"""Harness pins and compiled-vs-harness lines: what report.py and run.py
--plan both show.

Stdlib only. pins() lists the five harness values a run recorded
(ledger.HarnessPins) with their labels, in print order. presents() pairs
each client routectl presents upstream (Claude Code, Codex) with the
compiled version, the harness version and the gap between them: `same`,
`differs`, or `not compared` when the compiled version reads
compiled_clients.UNKNOWN. The gap is informational; neither caller lets
it change a status or a tally.

Both callers render these values as they are; neither decides the gap
itself.

Public API
  Presented                  one client's compiled / harness / gap
  pins(harness)              ((label, value), ...) for the five pins
  presents(compiled, harness)
                             (Presented, ...) for Claude Code and Codex
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Tuple

import compiled_clients
from ledger import CompiledClients, HarnessPins

SAME = "same"
DIFFERS = "differs"
NOT_COMPARED = "not compared"
HARNESS_LABELS = (("claude", "claude"), ("codex", "codex"), ("pi", "pi"), ("hermes", "hermes"),
                  ("hermes_commit", "hermes commit"))
PRESENTED_CLIENTS = (("claude", "Claude Code"), ("codex", "Codex"))


@dataclass(frozen=True)
class Presented:
    label: str
    compiled: str
    harness: str
    gap: str


def pins(harness: HarnessPins) -> Tuple[Tuple[str, str], ...]:
    return tuple((label, getattr(harness, key)) for key, label in HARNESS_LABELS)


def _gap(compiled: str, harness: str) -> str:
    if compiled == compiled_clients.UNKNOWN:
        return NOT_COMPARED
    return SAME if compiled == harness else DIFFERS


def presents(compiled: CompiledClients, harness: HarnessPins) -> Tuple[Presented, ...]:
    out = []
    for client, label in PRESENTED_CLIENTS:
        shown, tested = getattr(compiled, client), getattr(harness, client)
        out.append(Presented(label=label, compiled=shown, harness=tested, gap=_gap(shown, tested)))
    return tuple(out)
