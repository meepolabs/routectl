#!/usr/bin/env python3
"""Per-cell evidence a driver run leaves next to its fixture.

Called by scripts/capture_driver.sh from its cleanup trap, after the daemon
has stopped and before the run workspace (trace log included) is removed.
The layout it writes is documented in docs/DEVELOPMENT.md "Per-cell
evidence"; the snapshot files beside it (health.json, usage.json) are
fetched by the runner itself while the daemon is still up.

Modes:
  extract-lines <kind> <trace>   print what one extractor reads out of a
                                 trace, one record per line (self-test seam;
                                 kind is fidelity, ingress or errors), or
                                 with kind requests the request-row count
  settle --trace T --url BASE --cap-seconds N
                                 poll BASE/status/usage?window=all until its
                                 request total equals the trace's count of
                                 request rows; exit 0 settled, 1 not settled
                                 within N seconds (one warning line). Writes
                                 nothing: the runner's own fetch takes
                                 usage.json afterwards
  finalize [--trace-live] [--daemon-stop S] --dir D --trace T
           [--snapshot NAME=STATUS]... --exit N
           [--driver-rc N] [--rig-rc N | --rig-skipped WHY] --lane L --case C
           --expected-ingress E --connection-mode M --turns N
                                 write the trace-derived artifacts and
                                 client_result.json into D; with
                                 --trace-live (the daemon could not be
                                 stopped) the trace is not read and the
                                 trace artifacts are reported missing.
                                 usage.json is reported missing unless
                                 the daemon stop S is `clean`, the trace
                                 was read whole and nothing was truncated,
                                 and its request total equals the trace's
                                 count with its observation complete

Every trace match is anchored on the event boundary the daemon's formatter
draws: with styling on, an event's target is written dimmed and followed by
a dimmed `:` (ESC[2m<target>ESC[0mESC[2m:ESC[0m), and the sink renders any
ESC inside span or event field text as the visible text `\x1b`. So the
first styled target on the raw line is the event's own, and neither a span
value written before it (the client-chosen model name is one) nor a body
written after it can spell one. A line without a styled target contributes
nothing: unstyled text has no boundary a field value cannot forge, which is
why the runner forces styling on for its daemon. The text after the
boundary is ANSI-stripped and must begin with the event message.

Exit codes: 0 written (settle: settled), 1 settle not settled, 2 usage error -- including a finalize value over
its cap (stderr names it `field-too-long`), refused before anything is
written so the reader sees the cell as missing its result, never as a
result it must refuse for size.
"""

import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterable, Iterator
from typing import NamedTuple

# `python3 -I` leaves the script's own directory off the path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import refused_replies  # noqa: E402

SCHEMA = "routectl-cell-evidence/1"

# Replicas of emitter spellings: the rig's runtime trees carry scripts/ and
# no crates/, so they cannot be read from source here. capture_driver.test.sh
# welds each one to the Rust source where that tree exists.
LOG_SAFE_TARGET = "routectl_core::log_safe"
INGRESS_MESSAGE = "ingress request body "
ERROR_MESSAGE = "upstream error body "
FIDELITY_TARGET = "routectl_cli::handlers::status::field_verdict_log"
FIDELITY_MESSAGE = "envelope field verdict snapshot"
REQUEST_FINISHED_TARGET = "routectl_cli::handlers::request_finished_log"
REQUEST_FINISHED_MESSAGE = "request finished"
# The one operation whose row /status/usage leaves out of its totals.
UNCOUNTED_OPERATION = "count_tokens"

ANSI = re.compile(r"\x1b\[[0-9;]*m")
# The formatter's dimmed target and dimmed separator. The timestamp is also
# dimmed but starts with a digit, and span names are bold, so the first
# match is the event target.
STYLED_TARGET = re.compile(
    r"\x1b\[2m([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)\x1b\[0m\x1b\[2m:\x1b\[0m "
)
# One ingress_kinds.txt line; the reader validates each line against it.
INGRESS_TOKEN = r"[a-z0-9_-]{1,64}"
INGRESS_FIELD = re.compile(r'ingress="(' + INGRESS_TOKEN + r')"(?: |$)')
# The request id is the line's first field and may be quoted, so the
# operation is read only from the field that follows it.
OPERATION_FIELD = re.compile(r' request_id=(?:"(?:[^"\\]|\\.)*"|\S+) operation=([a-z_]+)(?: |$)')
ERROR_FIELDS = re.compile(
    r'provider_kind="([^"\\]{1,64})" provider=(?:"(?:[^"\\]|\\.)*"|\S+) status=(\d{3}) body=(.*)$'
)

EXCERPT_MAX_BYTES = 512
# A vendor request id (`req_` plus an opaque run) in an error body is an
# opaque correlation id, not a credential, but the fixture scrubber refuses
# it; it is rewritten to the placeholder that scrubber accepts, so the
# rejection's reason text survives. Only a whole token is rewritten: a
# `req_` run inside a longer token (a key whose base64 holds one) is left
# for the credential check to see intact. The left anchor is the
# scrubber's own token boundary, escapes and percent-encoding included.
UPSTREAM_REQUEST_ID = re.compile(
    r"(^|[^A-Za-z0-9_-]|\\[bfnrt]|\\u[0-9a-fA-F]{4}|%[0-9A-Fa-f]{2})req_[A-Za-z0-9]{16,}(?![A-Za-z0-9_-])"
)
REQUEST_ID_PLACEHOLDER = "req_REDACTED"
# The fixture scrubber's finding class for a raw request id: the one class an
# original body may carry when its rewrite is what gets written.
REQUEST_ID_CLASS = "upstream-request-id"
# Bounds on what one cell can write. A daemon that logged far more than a
# driver case produces is itself the finding; the cap keeps a runaway cell
# from filling the landing root, and the truncation is recorded so an
# aggregator reads the cell as incomplete rather than as clean.
FIDELITY_MAX_BYTES = 1 << 20
ERROR_MAX_ROWS = 1000
INGRESS_MAX_TOKENS = 16

# An excerpt is written to disk beside the fixture, and an upstream can echo
# a credential into free text no name-keyed redaction sees. Every body is
# therefore run through the fixture scrubber's own checker -- one pattern set,
# not a copy -- and an excerpt whose body it flags, or that could not be
# checked, is replaced whole by this marker.
EXCERPT_OMITTED = "[omitted: credential-shaped content]"
SCRUB_CHECKER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "scrub-fixture.sh")
SCRUB_TIMEOUT_SECONDS = 20
# A dirty batch is re-checked one body per file to find the dirty rows; past
# this many rows every excerpt is omitted instead, keeping the cost bounded.
SCRUB_PER_ROW_MAX = 64
SCRUB_FINDING = re.compile(r"^  (\S+)  (\S+)$")

# A credential no shape rule knows (a prefix-less key, a new vendor format)
# is still known by VALUE to the run that holds it: the driver credentials
# the daemon resolves through `env://` refs. Account ids are included: the
# ChatGPT account id names the operator's account, and the fixture scrubber
# already refuses it by header name for that reason. Values are read from
# this process's own inherited environment, never from argv, and never
# printed. Values shorter than the floor are ignored: real keys and ids are
# far longer, and a short value would omit excerpts on ordinary text.
HELD_CREDENTIAL_NAME = re.compile(r"^ROUTECTL_DRIVER_[A-Z0-9_]+_(?:API_KEY|TOKEN|ACCOUNT_ID)$")
HELD_CREDENTIAL_MIN_CHARS = 16


def _held_credentials() -> list[str]:
    return [
        value
        for name, value in os.environ.items()
        if HELD_CREDENTIAL_NAME.match(name) and len(value) >= HELD_CREDENTIAL_MIN_CHARS
    ]


PERCENT_RUN = re.compile(r"(?:%[0-9a-fA-F]{2})+")
JSON_ESCAPE = re.compile(r'\\(?:u([0-9a-fA-F]{4})|(["\\/bfnrt]))')
JSON_CONTROLS = {"b": "\b", "f": "\f", "n": "\n", "r": "\r", "t": "\t"}
# Rounds of undoing one percent and one JSON layer. A body that still changes
# after this many counts as one that could not be checked.
UNESCAPE_MAX_ROUNDS = 8


def _percent_unescaped(text: str) -> str:
    """`text` with one layer of percent escapes undone; a `%` without two hex
    digits stays, and bytes that are not UTF-8 become U+FFFD."""
    return PERCENT_RUN.sub(lambda m: bytes.fromhex(m.group().replace("%", "")).decode("utf-8", "replace"), text)


def _json_unescaped(text: str) -> str:
    """`text` with one layer of JSON string escapes undone, wherever they are:
    an error body need not be JSON."""
    return JSON_ESCAPE.sub(
        lambda m: chr(int(m.group(1), 16)) if m.group(1) else JSON_CONTROLS.get(m.group(2), m.group(2)), text
    )


def _unescaped_forms(text: str) -> list[str] | None:
    """`text`, then every form undoing its percent and JSON escapes layer by
    layer goes through, the last with none left; None past the round limit."""
    forms = [text]
    for _ in range(UNESCAPE_MAX_ROUNDS):
        percent = _percent_unescaped(forms[-1])
        plain = _json_unescaped(percent)
        if plain == percent == forms[-1]:
            return forms
        forms += [percent, plain]
    return None


def _holds_credential(body: str, held: list[str]) -> bool:
    """True when `body` holds one of `held` in any mix of raw, percent- and
    JSON-escaped characters, or has too many layers of escapes to say. The
    last forms are compared too: a value that itself holds an escape is
    unescaped further than its raw form when only its other characters were
    escaped."""
    if not held:
        return False
    forms = _unescaped_forms(body)
    if forms is None:
        return True
    return any(
        any(value in form for form in forms) or (_unescaped_forms(value) or [value])[-1] in forms[-1]
        for value in held
    )


TRACE_ARTIFACTS = ("fidelity.log", "ingress_kinds.txt", "upstream_errors.jsonl")
SNAPSHOT_ARTIFACTS = ("health.json", "usage.json")

# Bounds on every finalize value that reaches client_result.json, so the
# file has a size the reader can cap at (RESULT_MAX_BYTES, derived below).
# String caps are on the value's JSON encoding, quotes and escapes included,
# so a non-ASCII value counts what it costs on disk. The runner passes lane
# and case names, ingress tokens, short fetch statuses and exit codes, all
# far inside these.
FIELD_MAX_JSON_BYTES = 256
STATUS_MAX_JSON_BYTES = 128
INT_MAX_CHARS = 20
# `rig_skipped` is empty unless the runner skipped the capture rig, then
# `pattern-not-applicable:<pattern>/<dialect>/<driver>`; `rig_rc` is null.
RESULT_STR_FIELDS = ("lane", "case", "expected_ingress", "connection_mode", "rig_skipped")
RESULT_INT_FIELDS = ("turns", "driver_rc", "rig_rc", "exit")


def _after_target(line: str, target: str, message: str) -> str | None:
    """The ANSI-stripped text after `message` when the event target the
    formatter drew on the raw line is `target` and introduces it, else None."""
    m = STYLED_TARGET.search(line)
    if m is None or m.group(1) != target:
        return None
    rest = ANSI.sub("", line[m.end():])
    if not rest.startswith(message):
        return None
    return rest[len(message):]


def fidelity_line(line: str) -> str | None:
    rest = _after_target(line, FIDELITY_TARGET, FIDELITY_MESSAGE)
    if rest is None or (rest and not rest.startswith(" ")):
        return None
    return ANSI.sub("", line)


def ingress_token(line: str) -> str | None:
    rest = _after_target(line, LOG_SAFE_TARGET, INGRESS_MESSAGE)
    if rest is None:
        return None
    m = INGRESS_FIELD.match(rest)
    return m.group(1) if m else None


def ingress_body_text(line: str) -> str | None:
    """What follows `body=` on an ingress request body line, else None."""
    rest = _after_target(line, LOG_SAFE_TARGET, INGRESS_MESSAGE)
    m = INGRESS_FIELD.match(rest) if rest is not None else None
    if m is None or not rest.startswith("body=", m.end()):
        return None
    return rest[m.end() + len("body="):]


def counts_as_request_row(line: str) -> bool:
    """True for a `request finished` line whose row /status/usage counts.
    Every such line is counted, a repeated request id included: the ledger
    keeps one row per id, so a repeat must read as a disagreement. A line
    whose operation cannot be read counts, so it can only raise the
    expected total, never hide a missing row."""
    rest = _after_target(line, REQUEST_FINISHED_TARGET, REQUEST_FINISHED_MESSAGE)
    if rest is None or (rest and not rest.startswith(" ")):
        return False
    m = OPERATION_FIELD.match(rest)
    return m is None or m.group(1) != UNCOUNTED_OPERATION


def redact_request_ids(body: str) -> str:
    return UPSTREAM_REQUEST_ID.sub(r"\1" + REQUEST_ID_PLACEHOLDER, body)


class ErrorBody(NamedTuple):
    """An error body as traced and as it would be written."""

    original: str
    rewritten: str


def error_row(line: str) -> tuple[dict, ErrorBody] | None:
    """(row, body) for an error line. The excerpt is cut from the body with
    its request ids rewritten, so an id the cap splits leaves no fragment,
    and is not yet checked for credentials (see `scrub_excerpts`, which
    checks both forms of the body)."""
    rest = _after_target(line, LOG_SAFE_TARGET, ERROR_MESSAGE)
    if rest is None:
        return None
    m = ERROR_FIELDS.match(rest)
    if not m:
        return None
    body = ErrorBody(m.group(3), redact_request_ids(m.group(3)))
    excerpt = body.rewritten.encode("utf-8")[:EXCERPT_MAX_BYTES].decode("utf-8", "ignore")
    return {"provider_kind": m.group(1), "status": int(m.group(2)), "excerpt": excerpt}, body


# Process group of the scrub checker while one runs. The checker forks grep
# and python3 and runs in its own session so one kill takes the whole group;
# that also means it does not die with this process, so whatever ends this
# process -- its own timeout, or the runner's outer bound -- kills it first.
_checker_group: int | None = None
# Signals that end this process. They are blocked while the checker is
# started and recorded, so the handler never misses a group that exists.
TERMINATING = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)


def _checker_unreaped(pid: int) -> bool:
    """True while the checker leader has not been reaped: its pid -- and so
    its group id -- cannot be reused by an unrelated process until then.
    The leader is reaped inside communicate() or wait(), before the group
    is cleared, so a kill landing after the reap must not use the pid."""
    try:
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
    except ChildProcessError:
        return False
    return True


def _kill_checker_group() -> None:
    if _checker_group is None or not _checker_unreaped(_checker_group):
        return
    try:
        os.killpg(_checker_group, signal.SIGKILL)
    except ProcessLookupError:
        pass


def _on_terminate(signum: int, _frame: object) -> None:
    _kill_checker_group()
    sys.exit(128 + signum)


def _scrub_check(directory: str) -> dict[str, set[str]] | None:
    """The finding classes per file name under `directory` the scrubber
    flags, or None when the check could not give a verdict."""
    global _checker_group
    prior_mask = signal.pthread_sigmask(signal.SIG_BLOCK, TERMINATING)
    try:
        proc = subprocess.Popen(
            ["bash", SCRUB_CHECKER, "--check", directory],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
            start_new_session=True,
            # A child inherits the blocked mask; this process is
            # single-threaded, so restoring it between fork and exec is safe.
            preexec_fn=lambda: signal.pthread_sigmask(signal.SIG_SETMASK, prior_mask),
        )
        _checker_group = proc.pid
    except (OSError, subprocess.SubprocessError):
        return None
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, prior_mask)
    try:
        _, stderr = proc.communicate(timeout=SCRUB_TIMEOUT_SECONDS)
    except subprocess.TimeoutExpired:
        # The group may already be gone (the checker exited after the
        # timeout fired); either way it is reaped, and no verdict is given.
        _kill_checker_group()
        proc.communicate()
        return None
    finally:
        _checker_group = None
    if proc.returncode == 0:
        return {}
    if proc.returncode != 1:
        return None
    flagged: dict[str, set[str]] = {}
    for m in map(SCRUB_FINDING.match, stderr.splitlines()):
        if m:
            flagged.setdefault(os.path.basename(m.group(1)), set()).add(m.group(2))
    return flagged or None


# Scratch file names: a body as it would be written, and the original of a
# body the request-id rewrite changed.
REWRITTEN_SUFFIX = ".txt"
ORIGINAL_SUFFIX = ".orig.txt"


def _dirty(name: str, classes: set[str]) -> bool:
    """A rewritten body is dirty on any finding. Its original is dirty on any
    finding but the request id the rewrite replaced: the rewrite only ever
    shortens a token, so a credential-shaped token it cut below a shape
    rule's floor is still seen here."""
    if name.endswith(ORIGINAL_SUFFIX):
        return bool(classes - {REQUEST_ID_CLASS})
    return bool(classes)


def _flagged_rows(bodies: list[ErrorBody], scratch_parent: str) -> set[int] | None:
    """Indexes of the bodies the scrubber flags in either form, or None when
    it cannot say.

    The bodies are copied under `scratch_parent` -- the trace's own
    directory, inside the run workspace the runner removes -- so a writer
    killed mid-check leaves them only where the trace already was."""
    originals = {i: body.original for i, body in enumerate(bodies) if body.original != body.rewritten}
    with tempfile.TemporaryDirectory(prefix=".evidence-scrub.", dir=scratch_parent) as scratch:
        batch = os.path.join(scratch, "batch")
        os.mkdir(batch)
        with open(os.path.join(batch, "bodies" + REWRITTEN_SUFFIX), "w", encoding="utf-8") as fh:
            fh.write(_lines(body.rewritten for body in bodies))
        with open(os.path.join(batch, "bodies" + ORIGINAL_SUFFIX), "w", encoding="utf-8") as fh:
            fh.write(_lines(originals.values()))
        verdict = _scrub_check(batch)
        if verdict is not None and not any(_dirty(name, classes) for name, classes in verdict.items()):
            return set()
        if verdict is None or len(bodies) + len(originals) > SCRUB_PER_ROW_MAX:
            return None
        rows = os.path.join(scratch, "rows")
        os.mkdir(rows)
        for i, body in enumerate(bodies):
            with open(os.path.join(rows, f"{i}{REWRITTEN_SUFFIX}"), "w", encoding="utf-8") as fh:
                fh.write(body.rewritten + "\n")
        for i, original in originals.items():
            with open(os.path.join(rows, f"{i}{ORIGINAL_SUFFIX}"), "w", encoding="utf-8") as fh:
                fh.write(original + "\n")
        verdict = _scrub_check(rows)
    flagged = {int(name.split(".", 1)[0]) for name, classes in (verdict or {}).items() if _dirty(name, classes)}
    return flagged or None


def scrub_excerpts(found: list[tuple[dict, ErrorBody]], scratch_parent: str) -> list[dict]:
    """The rows with every excerpt whose body is credential-shaped, carries a
    credential value this run holds, or could not be checked, replaced by
    EXCERPT_OMITTED. Held values are looked for in the original body as
    traced and with its percent and JSON escapes undone; another encoding,
    such as base64, is not matched. Credential shapes are checked on both
    forms of the body."""
    if not found:
        return []
    try:
        flagged = _flagged_rows([body for _, body in found], scratch_parent)
    except OSError:
        flagged = None
    held = _held_credentials()

    def omitted(i: int, body: ErrorBody) -> bool:
        return flagged is None or i in flagged or _holds_credential(body.original, held)

    return [
        {**row, "excerpt": EXCERPT_OMITTED} if omitted(i, body) else row
        for i, (row, body) in enumerate(found)
    ]


def scrub_upstream_text(read: "Scan", scratch_parent: str) -> tuple[list[dict], list[dict[str, object]]]:
    """(error rows, refusal rows) as they may be written. A refusal's reason
    can hold a member name the upstream chose, so it takes the same checks
    as an excerpt, in the one batch."""
    reasons = [str(row["reason"]) for row in read.refused if row["reason"] is not None]
    found = read.rows + [({"excerpt": reason}, ErrorBody(reason, reason)) for reason in reasons]
    checked = scrub_excerpts(found, scratch_parent)
    shown = iter(checked[len(read.rows):])
    refused = [row if row["reason"] is None else {**row, "reason": next(shown)["excerpt"]} for row in read.refused]
    return checked[: len(read.rows)], refused


class Scan(NamedTuple):
    fidelity: list[str]
    tokens: list[str]
    # Error rows with their bodies, not yet scrubbed.
    rows: list[tuple[dict, ErrorBody]]
    truncated: list[str]
    # Request rows the ledger should hold.
    requests: int
    refused: list[dict[str, object]]


def _trace_dir(trace: str) -> str:
    return os.path.dirname(os.path.abspath(trace))


def _trace_lines(path: str) -> Iterator[str]:
    with open(path, encoding="utf-8", errors="replace") as fh:
        for raw in fh:
            yield raw.rstrip("\r\n")


def _read_refusal(line: str, refused: refused_replies.RefusedReplies) -> None:
    m = STYLED_TARGET.search(line)
    if m is not None:
        refused.read(ANSI.sub("", line[: m.start()]), m.group(1), line[m.end():])


def scan(path: str) -> Scan:
    """Read the trace once."""
    fidelity, fidelity_bytes = [], 0
    tokens, rows, truncated = set(), [], set()
    requests = 0
    refused = refused_replies.RefusedReplies()
    for line in _trace_lines(path):
        _read_refusal(line, refused)
        if counts_as_request_row(line):
            requests += 1
            continue
        kept = fidelity_line(line)
        if kept is not None:
            size = len(kept.encode("utf-8")) + 1
            if fidelity_bytes + size > FIDELITY_MAX_BYTES:
                truncated.add("fidelity.log")
            else:
                fidelity.append(kept)
                fidelity_bytes += size
            continue
        token = ingress_token(line)
        if token is not None:
            if token in tokens or len(tokens) < INGRESS_MAX_TOKENS:
                tokens.add(token)
            else:
                truncated.add("ingress_kinds.txt")
            continue
        row = error_row(line)
        if row is not None:
            if len(rows) < ERROR_MAX_ROWS:
                rows.append(row)
            else:
                truncated.add("upstream_errors.jsonl")
    return Scan(fidelity, sorted(tokens), rows, sorted(truncated), requests, refused.rows())


def _write_atomic(directory: str, name: str, text: str) -> None:
    tmp = os.path.join(directory, "." + name + ".tmp")
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(text)
    os.replace(tmp, os.path.join(directory, name))


def _lines(items: Iterable[str]) -> str:
    return "".join(item + "\n" for item in items)


def write_trace_artifacts(directory: str, trace: str) -> tuple[dict[str, str], Scan | None]:
    """Write the three trace-derived files; return (missing, what the trace
    says, None when it could not be read)."""
    try:
        read = scan(trace)
    except OSError as exc:
        reason = "trace unreadable: " + exc.__class__.__name__
        return {name: reason for name in TRACE_ARTIFACTS}, None
    errors, refused = scrub_upstream_text(read, _trace_dir(trace))
    _write_atomic(directory, "fidelity.log", _lines(read.fidelity))
    _write_atomic(directory, "ingress_kinds.txt", _lines(read.tokens))
    _write_atomic(
        directory,
        "upstream_errors.jsonl",
        _lines(json.dumps(row, sort_keys=True) for row in errors),
    )
    return {}, read._replace(refused=refused)


# Matches the runner's snapshot cap, so a usage.json it kept is never too
# large to read here.
USAGE_MAX_BYTES = 8 << 20
# A request total past this is not a count any cell produces.
COUNT_MAX = 10**15


def _count(value: object) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= COUNT_MAX:
        return None
    return value


def usage_totals(text: str) -> tuple[int | None, bool]:
    """(data.totals.requests, data.observation.complete is true) of a
    /status/usage body; requests is None when the body does not carry a
    readable count."""
    try:
        doc = json.loads(text)
    except (ValueError, RecursionError):
        return None, False
    data = doc.get("data") if isinstance(doc, dict) else None
    if not isinstance(data, dict):
        return None, False
    totals = data.get("totals")
    observation = data.get("observation")
    requests = _count(totals.get("requests")) if isinstance(totals, dict) else None
    complete = isinstance(observation, dict) and observation.get("complete") is True
    return requests, complete


def usage_verdict(path: str, traced: int) -> str | None:
    """Why the usage.json at `path` cannot stand for the cell's use, or None
    when its request total equals the `traced` count and its observation is
    complete."""
    try:
        with open(path, "rb") as fh:
            raw = fh.read(USAGE_MAX_BYTES + 1)
    except OSError as exc:
        return "usage unreadable: " + exc.__class__.__name__
    if len(raw) > USAGE_MAX_BYTES:
        return "usage unreadable: oversize"
    ledger, complete = usage_totals(raw.decode("utf-8", "replace"))
    if ledger is None:
        return "usage unreadable: no request total"
    if ledger != traced:
        return f"unsettled {traced}/{ledger}"
    if not complete:
        return "usage incomplete"
    return None


def _int_or_none(value: str | None) -> int | None:
    if value is None or value == "":
        return None
    try:
        return int(value)
    except ValueError:
        return None


def _json_bytes(value: str) -> int:
    return len(json.dumps(value))


def _check_caps(opts: dict[str, str], snapshots: dict[str, str]) -> None:
    """Refuse any value over its cap. An int field's encoding is never
    longer than its argument text, so capping the text caps the output."""
    for key in RESULT_STR_FIELDS:
        if _json_bytes(opts.get(key, "")) > FIELD_MAX_JSON_BYTES:
            raise ValueError("field-too-long: --" + key.replace("_", "-"))
    for key in RESULT_INT_FIELDS:
        if len(opts.get(key, "")) > INT_MAX_CHARS:
            raise ValueError("field-too-long: --" + key.replace("_", "-"))
    for name, status in snapshots.items():
        if _json_bytes(status) > STATUS_MAX_JSON_BYTES:
            raise ValueError("field-too-long: --snapshot " + name)
    if _json_bytes(opts.get("daemon_stop", "")) > STATUS_MAX_JSON_BYTES:
        raise ValueError("field-too-long: --daemon-stop")


def _parse_finalize(argv: list[str]) -> tuple[dict[str, str], dict[str, str]]:
    """Return (single-valued options, snapshot name -> fetch status)."""
    opts: dict[str, str] = {}
    snapshots: dict[str, str] = {}
    singles = {
        "--dir", "--trace", "--exit", "--driver-rc", "--rig-rc", "--lane",
        "--case", "--expected-ingress", "--connection-mode", "--turns", "--daemon-stop",
        "--rig-skipped",
    }
    i = 0
    while i < len(argv):
        flag = argv[i]
        if flag == "--trace-live":
            opts["trace_live"] = "1"
            i += 1
            continue
        if i + 1 >= len(argv):
            raise ValueError(flag + " requires a value")
        value = argv[i + 1]
        if flag == "--snapshot":
            name, sep, status = value.partition("=")
            if not sep or name not in ("health", "usage"):
                raise ValueError("--snapshot takes health=STATUS or usage=STATUS")
            snapshots[name] = status
        elif flag in singles:
            opts[flag[2:].replace("-", "_")] = value
        else:
            raise ValueError("unknown flag " + flag)
        i += 2
    for required in ("dir", "trace", "exit"):
        if required not in opts:
            raise ValueError("--" + required + " is required")
    _check_caps(opts, snapshots)
    return opts, snapshots


def _result_text(
    opts: dict[str, str], missing: dict[str, str], truncated: list[str], refused: list[dict[str, object]] | None
) -> str:
    result = {
        "schema": SCHEMA,
        **{key: opts.get(key, "") for key in RESULT_STR_FIELDS},
        **{key: _int_or_none(opts.get(key)) for key in RESULT_INT_FIELDS},
        "missing": dict(sorted(missing.items())),
        "truncated": truncated,
        "refused_replies": refused,
    }
    return json.dumps(result, indent=2, sort_keys=True) + "\n"


def _max_result_bytes() -> int:
    """The size of the largest client_result.json finalize can write: every
    field at its cap, every artifact named missing with a reason at the
    status cap, every trace artifact truncated, every refusal row at its cap."""
    longest_int = "-" + "9" * (INT_MAX_CHARS - 1)
    opts = {key: "x" * (FIELD_MAX_JSON_BYTES - 2) for key in RESULT_STR_FIELDS}
    opts.update({key: longest_int for key in RESULT_INT_FIELDS})
    reason = "x" * (STATUS_MAX_JSON_BYTES - 2)
    missing = {name: reason for name in TRACE_ARTIFACTS + SNAPSHOT_ARTIFACTS}
    refused: list[dict[str, object]] = [
        {"reason": "x" * (refused_replies.REASON_MAX_JSON_BYTES - 2), "count": 10**INT_MAX_CHARS - 1}
    ] * refused_replies.MAX_ROWS
    return len(_result_text(opts, missing, list(TRACE_ARTIFACTS), refused).encode("ascii"))


RESULT_MAX_BYTES = _max_result_bytes()


DAEMON_STOPPED_CLEAN = "clean"


def usage_untrusted(opts: dict[str, str], traced: int | None, truncated: list[str]) -> str | None:
    """Why no usage snapshot can stand for the cell's use whatever it
    counts: a request still open when the daemon stopped any other way than
    a clean exit, or a trace that was not read whole, can be missing from
    both the trace's count and the snapshot. None when the stop was clean
    and the trace complete. A stop not stated is not a clean one."""
    stop = opts.get("daemon_stop", "")
    if stop != DAEMON_STOPPED_CLEAN:
        return stop or "daemon stop unknown"
    if traced is None:
        return "trace not read"
    if truncated:
        return "trace artifacts truncated"
    return None


def finalize(argv: list[str]) -> None:
    opts, statuses = _parse_finalize(argv)
    directory = opts["dir"]
    if opts.get("trace_live"):
        missing, read = {name: "daemon still running" for name in TRACE_ARTIFACTS}, None
    else:
        missing, read = write_trace_artifacts(directory, opts["trace"])
    traced, truncated = (None, []) if read is None else (read.requests, read.truncated)
    refused = None if read is None else read.refused
    for name in ("health", "usage"):
        status = statuses.get(name, "not fetched")
        if status != "ok" or not os.path.isfile(os.path.join(directory, name + ".json")):
            missing[name + ".json"] = status if status != "ok" else "absent after fetch"
    if "usage.json" not in missing:
        reason = usage_untrusted(opts, traced, truncated)
        if reason is None and traced is not None:
            reason = usage_verdict(os.path.join(directory, "usage.json"), traced)
        if reason is not None:
            missing["usage.json"] = reason
    _write_atomic(directory, "client_result.json", _result_text(opts, missing, truncated, refused))


SETTLE_POLL_SECONDS = 0.05
SETTLE_GET_SECONDS = 2.0
SETTLE_CAP_MAX_SECONDS = 600.0
USAGE_PATH = "/status/usage?window=all"


class LiveTraceCount:
    """The request-row count of a trace the daemon is still writing. Each
    call reads only what was appended since the last one; a line without
    its newline yet is held back until it is complete."""

    def __init__(self, path: str) -> None:
        self._fh = open(path, "rb")
        self._tail = b""
        self.count = 0

    def update(self) -> int:
        chunk = self._fh.read()
        if chunk:
            lines = (self._tail + chunk).split(b"\n")
            self._tail = lines.pop()
            for raw in lines:
                if counts_as_request_row(raw.decode("utf-8", "replace").rstrip("\r")):
                    self.count += 1
        return self.count

    def close(self) -> None:
        self._fh.close()


def _usage_endpoint(base: str) -> tuple[str, int]:
    import urllib.parse

    parts = urllib.parse.urlsplit(base)
    if parts.scheme != "http" or not parts.hostname or parts.path not in ("", "/"):
        raise ValueError("--url must be http://<host>:<port>")
    try:
        port = parts.port or 80
    except ValueError:
        raise ValueError("--url must be http://<host>:<port>") from None
    return parts.hostname, port


class UsageUnserved(Exception):
    """The endpoint gave an answer that waiting will not change."""


def fetch_usage_requests(host: str, port: int, deadline: float) -> int | None:
    """data.totals.requests from one GET, or None when it could not be read
    before `deadline` (monotonic) within the snapshot size cap. Raises
    UsageUnserved on a refused connection or a non-200 status."""
    # Imported here, not at module level: importing this module must load
    # no network module, since the wire-watch runner imports it.
    import http.client

    budget = min(SETTLE_GET_SECONDS, deadline - time.monotonic())
    if budget <= 0:
        return None
    conn = http.client.HTTPConnection(host, port, timeout=budget)
    try:
        conn.request("GET", USAGE_PATH)
        resp = conn.getresponse()
        if resp.status != 200:
            raise UsageUnserved(f"http {resp.status}")
        body = bytearray()
        while len(body) <= USAGE_MAX_BYTES:
            if time.monotonic() >= deadline:
                return None
            chunk = resp.read(65536)
            if not chunk:
                break
            body += chunk
        if len(body) > USAGE_MAX_BYTES:
            return None
    except ConnectionRefusedError:
        raise UsageUnserved("connection refused") from None
    except (OSError, http.client.HTTPException):
        return None
    finally:
        conn.close()
    return usage_totals(body.decode("utf-8", "replace"))[0]


def _parse_settle(argv: list[str]) -> tuple[str, str, float]:
    opts: dict[str, str] = {}
    if len(argv) % 2:
        raise ValueError("settle takes --trace T --url BASE --cap-seconds N")
    for flag, value in zip(argv[::2], argv[1::2]):
        if flag not in ("--trace", "--url", "--cap-seconds") or flag in opts:
            raise ValueError("settle takes --trace T --url BASE --cap-seconds N")
        opts[flag] = value
    if len(opts) != 3:
        raise ValueError("settle takes --trace T --url BASE --cap-seconds N")
    try:
        cap = float(opts["--cap-seconds"])
    except ValueError:
        cap = -1.0
    if not 0 < cap <= SETTLE_CAP_MAX_SECONDS:
        raise ValueError(f"--cap-seconds must be in (0, {SETTLE_CAP_MAX_SECONDS:g}]")
    return opts["--trace"], opts["--url"], cap


def settle(argv: list[str]) -> int:
    """0 once /status/usage counts every request row the live trace names,
    1 (with one warning line) when that does not happen within the cap."""
    trace, url, cap = _parse_settle(argv)
    host, port = _usage_endpoint(url)
    deadline = time.monotonic() + cap
    try:
        counter = LiveTraceCount(trace)
    except OSError as exc:
        print("cell_evidence: usage not settled: trace unreadable: " + exc.__class__.__name__, file=sys.stderr)
        return 1
    ledger: int | None = None
    try:
        while True:
            traced = counter.update()
            read = fetch_usage_requests(host, port, deadline)
            if read is not None:
                if read == traced:
                    return 0
                ledger = read
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(SETTLE_POLL_SECONDS, remaining))
    except UsageUnserved as exc:
        print(f"cell_evidence: usage not settled: {exc}", file=sys.stderr)
        return 1
    finally:
        counter.close()
    shown = "unread" if ledger is None else str(ledger)
    print(f"cell_evidence: usage not settled within {cap:g}s: traced {traced}, ledger {shown}", file=sys.stderr)
    return 1


def extract_lines(kind: str, trace: str) -> None:
    read = scan(trace)
    if kind == "requests":
        sys.stdout.write(f"{read.requests}\n")
        return
    if kind == "fidelity":
        out = read.fidelity
    elif kind == "ingress":
        out = read.tokens
    elif kind == "errors":
        out = [json.dumps(row, sort_keys=True) for row in scrub_excerpts(read.rows, _trace_dir(trace))]
    else:
        raise ValueError("unknown extractor " + kind)
    sys.stdout.write(_lines(out))


def main(argv: list[str]) -> int:
    # Set explicitly: a runner in cleanup has INT/TERM/HUP ignored, and that
    # disposition is inherited, so without a handler the outer bound's
    # SIGTERM would be lost and only its SIGKILL would land -- which cannot
    # take the checker group with it.
    for signum in TERMINATING:
        signal.signal(signum, _on_terminate)
    try:
        if len(argv) == 3 and argv[0] == "extract-lines":
            extract_lines(argv[1], argv[2])
        elif argv and argv[0] == "finalize":
            finalize(argv[1:])
        elif argv and argv[0] == "settle":
            return settle(argv[1:])
        else:
            raise ValueError("usage: see the module docstring")
    except ValueError as exc:
        print("cell_evidence: " + str(exc), file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
