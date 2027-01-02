"""Which wire lanes carry a request and its reply untranslated.

Stdlib only. A wire lane label is `<ingress>-><egress>`. It is untranslated
when the egress sends the dialect the client spoke. WIRE_DIALECTS is a
replica of `EgressKind::wire_dialect` (crates/routectl-core/src/wire_check/
lane.rs), welded to it by test_wire_dialects.

Public API
  WIRE_DIALECTS         {egress label: the ingress dialect it sends}
  is_translated(lane)   True unless `lane` is a known untranslated pair, so
                        a label this module does not know reads as translated
"""

from __future__ import annotations

from typing import Mapping

WIRE_DIALECTS: Mapping[str, str] = {
    "anthropic-api": "anthropic",
    "anthropic-api-mantle": "anthropic",
    "bedrock-invoke": "anthropic",
    "openai-compat": "chat",
    "openai-compat-mantle": "chat",
    "openai-responses": "responses",
    "openai-responses-mantle": "responses",
}
_UNTRANSLATED = frozenset(f"{ingress}->{egress}" for egress, ingress in WIRE_DIALECTS.items())


def is_translated(lane: object) -> bool:
    return not (isinstance(lane, str) and lane in _UNTRANSLATED)
