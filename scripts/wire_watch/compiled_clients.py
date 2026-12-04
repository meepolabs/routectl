"""Compiled clients: the client versions routectl presents, read from source.

Stdlib only. routectl identifies itself upstream as Claude Code and as the
Codex CLI at versions compiled into the binary. This module reads those
two constants from a routectl source tree so a run can record them beside
the harness versions it tested. It observes the constants; it never
edits them.

A constant whose declaration is not found reads UNKNOWN and logs one
warning naming the file. Two declarations of the same constant raise
CompiledClientsError: which one the binary uses cannot be told from a
regex.

Public API
  UNKNOWN                    the value of a constant not found
  CLIENTS                    {client: (relative source path, constant name)}
  CompiledClientsError       refusal: a constant declared more than once
  read(repo_root)            {client: version or UNKNOWN} for every client
"""

from __future__ import annotations

import logging
import os
import re
from typing import Dict, Tuple

LOG = logging.getLogger("wire_watch.compiled_clients")

UNKNOWN = "unknown"
IDENTITY_DIR = os.path.join("crates", "routectl-core", "src", "identity")
CLIENTS: Dict[str, Tuple[str, str]] = {
    "claude": (os.path.join(IDENTITY_DIR, "anthropic.rs"), "CLAUDE_CLI_VERSION"),
    "codex": (os.path.join(IDENTITY_DIR, "codex.rs"), "PINNED_CODEX_VERSION"),
}


class CompiledClientsError(Exception):
    pass


def _const_re(name: str) -> "re.Pattern[str]":
    return re.compile(
        r'^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?const[ \t]+'
        + re.escape(name)
        + r'[ \t]*:[ \t]*&(?:\'static[ \t]+)?str[ \t]*=[ \t]*"([^"\\\n]+)"[ \t]*;',
        re.MULTILINE,
    )


def _read_const(path: str, name: str) -> str:
    try:
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
    except FileNotFoundError:
        LOG.warning("event=compiled-version-unknown const=%s file=%s reason=missing-file", name, path)
        return UNKNOWN
    values = _const_re(name).findall(text)
    if len(values) > 1:
        raise CompiledClientsError(f"{path}: `const {name}` declared {len(values)} times")
    if not values:
        LOG.warning("event=compiled-version-unknown const=%s file=%s reason=no-declaration", name, path)
        return UNKNOWN
    return values[0]


def read(repo_root: str) -> Dict[str, str]:
    return {
        client: _read_const(os.path.join(repo_root, rel_path), name)
        for client, (rel_path, name) in CLIENTS.items()
    }
