#!/usr/bin/env python3
"""Keep the end of a stopped run's trace beside its evidence.

Called by scripts/capture_driver.sh when a signal stopped the run, after
cell_evidence.py has written its files.

  kept_trace.py --dir D --trace T [--aws-config FILE]

Writes D/stopped_trace.log, mode 0600: the last KEPT_MAX_BYTES of T from a
line start, after one line naming the bytes left out when T is longer. The
trace holds the request and reply bodies of the run's prompts, so the file
stays in the run's landing root and nothing publishes it.

The daemon redacts credentials in its trace. This checks that: when the kept
text holds a credential the run holds (its ROUTECTL_DRIVER_* keys and tokens,
and what the credential file behind --aws-config holds) in one of the
spellings() below, or the AWS credential cannot be read to look for it, the
file holds one line saying the trace was dropped, and why. An account id is
no credential and the daemon's header trace shows it, so it is masked and the
trace stays.

Not searched: a value in base64, one that a log line cut short, and any other
escaped form than those of spellings(). For these the daemon's own redaction
and the file's mode are what there is.

Exit: 0 written (a dropped trace included), 1 it could not be written, 2 usage.
"""

from __future__ import annotations

import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import cell_evidence  # noqa: E402

KEPT_NAME = "stopped_trace.log"
KEPT_MAX_BYTES = 16 << 20
DROPPED_HELD = b"[trace dropped: it holds a credential of this run]\n"
DROPPED_UNCHECKED = b"[trace dropped: the AWS credential could not be read to check it]\n"
# The one credential_process form scripts/container/aws_profile.py writes.
CREDENTIAL_PROCESS = re.compile(r"^credential_process = /bin/cat (/\S+)$", re.MULTILINE)
ACCOUNT_ID_SUFFIX = "_ACCOUNT_ID"
MASKED_ACCOUNT_ID = b"[account-id]"
AWS_SECRET_KEYS = ("AccessKeyId", "SecretAccessKey", "SessionToken")


def aws_secrets(config: str) -> list[str]:
    """The secrets of the credential file `config` names; ValueError or
    OSError when they cannot be read."""
    with open(config, encoding="utf-8") as handle:
        named = CREDENTIAL_PROCESS.search(handle.read())
    if named is None:
        raise ValueError("no credential_process")
    with open(named.group(1), encoding="utf-8") as handle:
        doc = json.load(handle)
    found = [doc[key] for key in AWS_SECRET_KEYS if doc.get(key)] if isinstance(doc, dict) else []
    if len(found) < 2 or not all(isinstance(value, str) for value in found):
        raise ValueError("no key pair")
    return found


def spellings(value: str) -> list[bytes]:
    """`value` as is, JSON-escaped (`/` plain or as `\\/`) and percent-escaped
    (hex digits in either case)."""
    # Not at module level: the wire-watch runner imports this module and must
    # load no network module, and urllib counts as one there.
    import urllib.parse

    raw = os.fsencode(value)
    in_json = json.dumps(value)[1:-1]
    percent = urllib.parse.quote(raw, safe="")
    lower = re.sub("%..", lambda escape: escape[0].lower(), percent)
    return [raw, *(form.encode("ascii") for form in (in_json, in_json.replace("/", "\\/"), percent, lower))]


def held_values() -> tuple[list[str], list[str]]:
    """(credentials, account ids) the run holds in its environment."""
    held = [(name, value) for name, value in os.environ.items()
            if value and cell_evidence.HELD_CREDENTIAL_NAME.match(name)]
    return ([value for name, value in held if not name.endswith(ACCOUNT_ID_SUFFIX)],
            [value for name, value in held if name.endswith(ACCOUNT_ID_SUFFIX)])


def trace_end(path: str) -> bytes:
    with open(path, "rb") as handle:
        size = handle.seek(0, os.SEEK_END)
        left_out = max(0, size - KEPT_MAX_BYTES)
        # One byte earlier, so a cut that falls on a line start loses no line.
        handle.seek(max(0, left_out - 1))
        text = handle.read(KEPT_MAX_BYTES + 1)
    if not left_out:
        return text[:KEPT_MAX_BYTES]
    kept = text.partition(b"\n")[2]
    return b"[%d earlier bytes left out]\n" % (size - len(kept)) + kept


def kept_text(trace: str, aws_config: str) -> bytes:
    text = trace_end(trace)
    secrets, account_ids = held_values()
    if aws_config:
        try:
            secrets += aws_secrets(aws_config)
        except (OSError, ValueError):
            return DROPPED_UNCHECKED
    if any(form in text for secret in secrets for form in spellings(secret)):
        return DROPPED_HELD
    for form in (form for account_id in account_ids for form in spellings(account_id)):
        text = text.replace(form, MASKED_ACCOUNT_ID)
    return text


def write_private(path: str, text: bytes) -> None:
    if os.path.lexists(path):
        os.unlink(path)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as handle:
        handle.write(text)


def main(argv: list[str]) -> int:
    opts = dict(zip(argv[::2], argv[1::2]))
    if len(argv) % 2 or not {"--dir", "--trace"} <= set(opts) <= {"--dir", "--trace", "--aws-config"}:
        print("kept_trace: usage: see the module docstring", file=sys.stderr)
        return 2
    try:
        text = kept_text(opts["--trace"], opts.get("--aws-config", ""))
        write_private(os.path.join(opts["--dir"], KEPT_NAME), text)
    except OSError as exc:
        print("kept_trace: not kept: " + exc.__class__.__name__, file=sys.stderr)
        return 1
    if text in (DROPPED_HELD, DROPPED_UNCHECKED):
        print("kept_trace: " + text.decode("ascii").strip(), file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
