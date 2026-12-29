"""Why routectl refused a provider's reply, read from the daemon's trace.

Stdlib only; imported by cell_evidence.py, which finds each line's event
target and hands over the rest. A reason is the daemon's own description of
the fault (`ReplyDefect` in crates/routectl-core/src/reply_defect.rs): the
path of the member at fault and what is wrong with it, never a value of the
reply.

Counting. The router logs every failed attempt it walks away from once, as
`fallback to next` or `chain exhausted`. The handler then logs the error the
request returns, which is often that same failure and sometimes one the
router never logged (a stream refused after its head was sent). So a handler
line counts only when an attempt was sent (`outgoing request body`) since
the request's last router line.

One router line is no report of the attempt sent before it. A 429 is held
back, and when a later target serves the request it is logged then, as a
`fallback to next` without `error=`. The later target's attempt was already
sent and can still be refused in its stream, so a router line without `error=`
is passed over.

An error of the same type can also be a reply that was cut off, which is no
refusal and carries free text. Only text in the closed wording of a
`ReplyDefect` is taken; test_refused_replies.py checks that wording against
the Rust source.

Public API
  MAX_ROWS, REASON_MAX_JSON_BYTES   bounds on what rows() returns
  RefusedReplies().read(prefix, target, rest)
                                    one trace line: the text before the event
                                    target, the target, the text after it
  RefusedReplies().rows()           [{"reason": str | None, "count": int}],
                                    most frequent first; a None reason stands
                                    for the refusals past MAX_ROWS - 1 reasons
"""

from __future__ import annotations

import json
import re
from collections import Counter

ROUTER_TARGET = "routectl_router::router::dispatch_loop"
HANDLER_TARGET = "routectl_cli::handlers::ingress_handle"
SENT_TARGET = "routectl_core::log_safe"
SENT_MESSAGE = "outgoing request body "
WALKED_ON_MESSAGE = "fallback to next "
EXHAUSTED_MESSAGE = "chain exhausted; no fallback target available; request will fail "
STREAM_FAILED_MESSAGE = "upstream stream error -- emitting terminal error event "
NOT_NORMALIZED_MESSAGE = "response normalization failed; suppressed in HTTP response "
SANITIZED_MESSAGE = "upstream error sanitized in HTTP response "

MAX_ROWS = 16
REASON_MAX_JSON_BYTES = 256
CUT = "..."

# `What` and every fixed text a ReplyDefect is built with.
FIXED_FAULTS = (
    "missing", "unexpected shape", "not valid UTF-8", "not a valid event stream", "out of range",
    "wrong number of entries", "not one of the accepted values", "not an accepted member", "given twice",
    "unreadable last frame", "undecodable frame", "not valid base64", "already the id of a different call",
    "missing or not an index, on a call without an id",
)
FAULT = re.compile(
    "|".join(re.escape(text) for text in FIXED_FAULTS)
    + r"|unexpected shape, found [a-z ]+"
    + r"|expected [a-z0-9 ]+, found [a-z ]+"
    + r"|(?:incomplete|invalid) JSON at line \d+ column \d+"
)

# Every line is matched whole, field by field, in the order it is logged. Text
# a provider chose is only ever in a quoted value, passed over as one unit, or
# in a defect's path, which reaches to the fields the daemon writes after it.
_QUOTED = r'"(?:[^"\\]|\\.)*"'
_UNQUOTED = r'[^"]*?'
_ERROR = (
    rf"(?:(?:NormalizeResponse\({_QUOTED}, |Streaming\()(?P<quoted>{_QUOTED})\)"
    rf'|Upstream \{{ (?:[^"]|{_QUOTED})*?, reply_defect: (?P<bare>.*) \}})'
)
_WALKED_ON = rf"provider={_QUOTED} model={_UNQUOTED} state_key={_UNQUOTED} error={_ERROR}"
_FIELDS = {
    WALKED_ON_MESSAGE: _WALKED_ON,
    EXHAUSTED_MESSAGE: _WALKED_ON
    + rf" returned_class={_QUOTED} returned_status=\S+ returned_from={_QUOTED}(?: refusal={_QUOTED})?",
    STREAM_FAILED_MESSAGE: r'kind="rejected_chunk" reason=(?P<bare>.*) detail=upstream stream error(?: \(HTTP 0\))?'
    + rf" class=StreamErrorClass \{{ anthropic_type: {_QUOTED}, openai_type: {_QUOTED}, openai_code: {_QUOTED} \}}",
    NOT_NORMALIZED_MESSAGE: rf"provider={_UNQUOTED} detail=(?P<bare>.*)",
    SANITIZED_MESSAGE: r'(?:kind="rejected_chunk"'
    + rf"|provider={_UNQUOTED} status=\d+ upstream_type=(?:None|Some\({_QUOTED}\))) reason=(?P<bare>.*)",
}
# The request span is the outermost, so the first id on the line is its own.
_REQUEST_ID = re.compile(r"request_id=([A-Za-z0-9._:-]+)")


def refusal_reason(message: str, fields: str) -> str | None:
    """The ReplyDefect in the fields logged after `message`, if they hold one.
    Its last `: ` ends the path."""
    found = re.fullmatch(_FIELDS[message], fields)
    if found is None:
        return None
    text = found["bare"]
    if text is None:
        text = re.sub(r'\\(["\\])', r"\1", found["quoted"][1:-1])
    return text if FAULT.fullmatch(text.rsplit(": ", 1)[-1]) else None


def bounded(reason: str) -> str:
    """Cut from the front: the end says what is wrong."""
    kept = reason
    while len(json.dumps(CUT + kept)) > REASON_MAX_JSON_BYTES:
        kept = kept[1:]
    return reason if kept == reason else CUT + kept


class RefusedReplies:
    def __init__(self) -> None:
        self._counts: Counter[str] = Counter()
        # Requests with an attempt sent since their last router line.
        self._unreported: set[str] = set()

    def read(self, prefix: str, target: str, rest: str) -> None:
        if target not in (SENT_TARGET, ROUTER_TARGET, HANDLER_TARGET):
            return
        if target == SENT_TARGET and not rest.startswith(SENT_MESSAGE):
            return
        found = _REQUEST_ID.search(prefix)
        request = "" if found is None else found.group(1)
        if target == SENT_TARGET:
            self._unreported.add(request)
        elif target == ROUTER_TARGET:
            for message in (WALKED_ON_MESSAGE, EXHAUSTED_MESSAGE):
                if rest.startswith(message) and " error=" in rest:
                    self._unreported.discard(request)
                    self._count(refusal_reason(message, rest[len(message):]))
        else:
            for message in (STREAM_FAILED_MESSAGE, NOT_NORMALIZED_MESSAGE, SANITIZED_MESSAGE):
                if rest.startswith(message) and request in self._unreported:
                    self._unreported.discard(request)
                    self._count(refusal_reason(message, rest[len(message):]))

    def _count(self, reason: str | None) -> None:
        if reason is not None:
            self._counts[bounded(reason)] += 1

    def rows(self) -> list[dict[str, object]]:
        ordered = sorted(self._counts.items(), key=lambda item: (-item[1], item[0]))
        shown = ordered if len(ordered) <= MAX_ROWS else ordered[: MAX_ROWS - 1]
        rows: list[dict[str, object]] = [{"reason": reason, "count": count} for reason, count in shown]
        rest = sum(count for _, count in ordered[len(shown):])
        return rows + ([{"reason": None, "count": rest}] if rest else [])
