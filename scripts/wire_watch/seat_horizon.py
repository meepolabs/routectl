"""How long the Claude seat token can keep admitting seat cells.

Stdlib only. run_capture.sh refuses a seat cell (its exit 21) when the
token expires before the cell's whole possible life is over: a start
margin, the cell's bound (--max-seconds), the kill-after grace past it,
and the refresh lead inside which routectl would refresh the login. The
rig reads the same expiry on the host, once, before any cell launches, so
it can end admission of seat cells before that refusal would start.

Only `expires_at_unix` is read from the seat record; the access token is
never read into a variable, logged or returned.

Public API
  SEAT_PROVIDER                  the provider whose cells read the seat
  START_MARGIN_S, KILL_AFTER_S, REFRESH_LEAD_S
                                 run_capture.sh's terms, by its names
  ADMISSION_SLACK_S              rig-side allowance for the time between
                                 admitting a cell and run_capture.sh's own
                                 expiry check
  cell_life(max_seconds)         seconds a seat cell admitted now needs
  seat_path(seat, environ)       the seat file run_capture.sh will read
  seat_key(label)                the seat record's key
  read_expiry(path, key)         (expiry, None) or (None, problem)
"""

from __future__ import annotations

import json
import os
from typing import Mapping, Optional, Tuple

SEAT_PROVIDER = "anthropic"
# The same three numbers as run_capture.sh's START_MARGIN_SECONDS,
# KILL_AFTER_SECONDS and REFRESH_LEAD_SECONDS; test_run welds them.
START_MARGIN_S = 60
KILL_AFTER_S = 120
REFRESH_LEAD_S = 300
ADMISSION_SLACK_S = 30
EXPIRY_MAX_DIGITS = 12
SEAT_RELATIVE = os.path.join("routectl", "credentials.json")


def cell_life(max_seconds: int) -> int:
    return START_MARGIN_S + max_seconds + KILL_AFTER_S + REFRESH_LEAD_S + ADMISSION_SLACK_S


def seat_path(seat: Optional[str], environ: Mapping[str, str]) -> str:
    """run_capture.sh's lookup for a child given --seat (as
    ROUTECTL_CAPTURE_CELL_SEAT) or the allowlisted XDG_CONFIG_HOME / HOME."""
    if seat is not None:
        return seat
    xdg = environ.get("XDG_CONFIG_HOME") or ""
    if xdg:
        return os.path.join(xdg, SEAT_RELATIVE)
    return os.path.join(environ.get("HOME") or "", ".config", SEAT_RELATIVE)


def seat_key(label: Optional[str]) -> str:
    return SEAT_PROVIDER if label is None else f"{SEAT_PROVIDER}#{label}"


def read_expiry(path: str, key: str) -> Tuple[Optional[int], Optional[str]]:
    """The record's expiry in unix seconds, or a short problem naming the
    field (never a value from the file)."""
    try:
        with open(path, encoding="utf-8") as handle:
            doc = json.load(handle)
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        return None, f"the seat file cannot be read ({exc.__class__.__name__})"
    providers = doc.get("providers") if isinstance(doc, dict) else None
    record = providers.get(key) if isinstance(providers, dict) else None
    if not isinstance(record, dict):
        return None, f"the seat file has no providers.{key} record"
    expiry = record.get("expires_at_unix")
    if isinstance(expiry, bool) or not isinstance(expiry, int) or expiry <= 0 or len(str(expiry)) > EXPIRY_MAX_DIGITS:
        return None, f"providers.{key}.expires_at_unix is missing or not a unix time in seconds"
    return expiry, None
