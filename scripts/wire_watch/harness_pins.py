"""Harness pins: the client versions the capture image builds, read from source.

Stdlib only. The capture image's Dockerfile ARG defaults and pi's
committed lock are the one record of which harness versions a tree
builds and tests. This module reads them the same way
scripts/container/build.sh does, so a run can record the versions it
tested: each ARG value is the rest of the first line that begins
`ARG NAME=`, and pi's version is the one its lock resolves.
PINS_AS_OF, the date the pins were last refreshed, is read beside them.

A pin with no default, a version build.sh would refuse, a hermes commit
that is not 40 lowercase hex, an as-of date that is not a real
YYYY-MM-DD date, or a lock that cannot be read raises HarnessPinsError.

Public API
  KEYS                    the keys of read()'s result, in order
  CONTAINER_DIR           scripts/container relative to a repo root
  PI_PACKAGE              pi's entry in the lock's `packages`
  HarnessPinsError        refusal: a pin missing or malformed
  read(repo_root)         {claude, codex, pi, hermes, hermes_commit, as_of}
"""

from __future__ import annotations

import datetime
import json
import os
import re
from typing import Dict, Tuple

CONTAINER_DIR = os.path.join("scripts", "container")
DOCKERFILE = "Dockerfile"
PI_LOCK = os.path.join("pi", "package-lock.json")
PI_PACKAGE = "node_modules/@earendil-works/pi-coding-agent"

VERSION_ARGS: Tuple[Tuple[str, str], ...] = (
    ("claude", "CLAUDE_VERSION"),
    ("codex", "CODEX_VERSION"),
    ("hermes", "HERMES_VERSION"),
)
KEYS = ("claude", "codex", "pi", "hermes", "hermes_commit", "as_of")

# build.sh's valid_pin: a pin becomes part of the derived image tag.
_PIN = re.compile(r"[A-Za-z0-9][A-Za-z0-9.-]*")
_DATE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
_COMMIT = re.compile(r"[0-9a-f]{40}")


class HarnessPinsError(Exception):
    pass


def _arg_default(dockerfile: str, lines: Tuple[str, ...], name: str) -> str:
    prefix = f"ARG {name}="
    for line in lines:
        if line.startswith(prefix):
            value = line[len(prefix):]
            if value:
                return value
            break
    raise HarnessPinsError(f"{dockerfile}: declares no default for ARG {name}")


def _checked_pin(source: str, client: str, value: str) -> str:
    if not _PIN.fullmatch(value):
        raise HarnessPinsError(f"{source}: {client} version {value!r} is not a valid pin")
    return value


def _checked_commit(dockerfile: str, value: str) -> str:
    if not _COMMIT.fullmatch(value):
        raise HarnessPinsError(
            f"{dockerfile}: HERMES_COMMIT {value!r} is not a 40-character lowercase hex commit"
        )
    return value


def _checked_date(dockerfile: str, value: str) -> str:
    try:
        if not _DATE.fullmatch(value):
            raise ValueError(value)
        datetime.date.fromisoformat(value)
    except ValueError:
        raise HarnessPinsError(
            f"{dockerfile}: PINS_AS_OF {value!r} is not a YYYY-MM-DD date"
        ) from None
    return value


def _read_dockerfile(path: str) -> Tuple[str, ...]:
    try:
        with open(path, encoding="utf-8") as handle:
            return tuple(handle.read().split("\n"))
    except (OSError, UnicodeDecodeError) as exc:
        raise HarnessPinsError(f"{path}: cannot read the Dockerfile: {exc}") from None


def _lock_pi_version(path: str) -> str:
    try:
        with open(path, encoding="utf-8") as handle:
            version = json.load(handle)["packages"][PI_PACKAGE]["version"]
    except (OSError, UnicodeDecodeError, ValueError, KeyError, TypeError) as exc:
        raise HarnessPinsError(
            f"{path}: cannot read the pi version: {type(exc).__name__}: {exc}"
        ) from None
    if not isinstance(version, str):
        raise HarnessPinsError(f"{path}: the pi version is not a string")
    return _checked_pin(path, "pi", version)


def read(repo_root: str) -> Dict[str, str]:
    container = os.path.join(repo_root, CONTAINER_DIR)
    dockerfile = os.path.join(container, DOCKERFILE)
    lines = _read_dockerfile(dockerfile)
    pins = {
        client: _checked_pin(dockerfile, client, _arg_default(dockerfile, lines, arg))
        for client, arg in VERSION_ARGS
    }
    pins["pi"] = _lock_pi_version(os.path.join(container, PI_LOCK))
    pins["hermes_commit"] = _checked_commit(
        dockerfile, _arg_default(dockerfile, lines, "HERMES_COMMIT")
    )
    pins["as_of"] = _checked_date(dockerfile, _arg_default(dockerfile, lines, "PINS_AS_OF"))
    return {key: pins[key] for key in KEYS}
