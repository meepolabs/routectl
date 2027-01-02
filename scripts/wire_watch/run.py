#!/usr/bin/env python3
"""Execute the wire-watch matrix, one capture container per cell, under bounds.

Stdlib only. Expands the committed denominator through matrix.py, writes
run.json before anything launches, then runs each PENDING cell through
scripts/container/run_capture.sh and records every move in run.json
(atomically, after each transition). No cell is ever retried: a cell's
first result is its result.

Usage
  run.py --report-dir D --commit SHA --binary-sha256 HEX [--seat-label L]
         [--key-dir K] [--image TAG] [--concurrency N]
         [--cell-timeout S] [--deadline S] [--cell-cap-bytes N]
         [--run-cap-bytes N] [--seat FILE] [--only GLOB]...
         [--run-capture PATH] [--kill-grace S] [--poll-seconds S]
         [--size-poll-seconds S]
         [--paid-lanes FILE] [--token-budget LANE=TOKENS]...
         [--hold LANE=TOKEN]...
         [--aws-profile NAME --aws-config FILE --aws-credential-file FILE]
  run.py --plan [--estimate-from RUN_JSON] [--report-dir D] --commit SHA
         --binary-sha256 HEX [the run flags above]

  --report-dir   where run.json, run.lock and cells/<cell-id>/ go. Created
                 0700 when absent; must be owned by this user, writable by
                 no one else, outside this repo, and hold no earlier run.
                 Required for a run; --plan ignores it
  --plan         print the plan and exit; see Plan below
  --estimate-from  with --plan: an earlier run's run.json (schema 1, 2 or 3)
                 to estimate this plan's requests, tokens and dollars from
  --commit       the commit under test, 40 lowercase hex digits (required)
  --binary-sha256  sha256 of the routectl binary built from it, 64 lowercase
                 hex digits (required); a different binary exits 5
  --seat-label   the labelled Claude login seat the cells read
                 ([A-Za-z0-9._-]+); default is the unlabelled seat
  --key-dir      the key directory cells.tsv's key_file names resolve in.
                 Default $XDG_CONFIG_HOME/routectl-wire-watch, with
                 ~/.config standing in for an unset XDG_CONFIG_HOME
  --image        capture image tag, passed to run_capture.sh and recorded
                 as run.json inputs.image
  --concurrency  cells running at once (default 2)
  --cell-timeout seconds one cell may run before it is stopped -> TIMEOUT
                 (default 600); recorded as run.json cell_timeout_s
  --deadline     seconds after the run starts past which no cell starts;
                 every cell still PENDING then is CAP_REACHED(deadline)
  --cell-cap-bytes  a cell whose scratch tree plus cells/<id>.runner.log
                 grows past this is stopped -> CAP_REACHED(size)
  --run-cap-bytes   once every cell's scratch tree plus runner.log together
                 reach this, no further cell starts -> CAP_REACHED(run-size)
  --seat         seat file run_capture.sh reads OAuth tokens from
                 (ROUTECTL_CAPTURE_CELL_SEAT); default is its own lookup
  --only         run only cells whose id matches this fnmatch glob
                 (repeatable); the others are not in run.json at all, whose
                 inputs.only records the globs. An empty glob exits 2
  --aws-profile, --aws-config, --aws-credential-file
                 the AWS shared-config profile the Bedrock cells sign with,
                 the config file holding it, and the file its
                 credential_process (`/bin/cat <file>`) reads. All three or
                 none; passed to run_capture.sh for cells whose providers
                 include bedrock and for no other cell. Without them every
                 such cell is NOT_RUN(credential), detail no-aws-profile
  --paid-lanes   the paid-lanes table (default: the committed
                 paid_lanes.tsv); a lane with a row is paid, and its
                 admission is required or opt-in
  --token-budget billed tokens (input + output + cache read) after which a
                 paid lane launches no further cell; LANE=TOKENS, TOKENS a
                 positive integer, repeatable, one per lane. Every
                 required paid lane with a cell left to launch after holds
                 needs one (a held paid lane needs none), and each must
                 name a paid lane; otherwise the run exits 2 before
                 run.json. An opt-in paid lane without one is planned but
                 never launched: the budget is the opt-in
  --hold         hold a lane for this run: LANE=TOKEN, LANE a cells.tsv
                 lane, TOKEN a NOT_RUN detail token (lowercase letters
                 and digits in `-`-separated words, at most 64 chars),
                 repeatable, one per lane. Every cell of the lane is
                 NOT_RUN(held) with detail TOKEN. A lane held in the
                 committed held_lanes.tsv keeps its committed detail
                 whatever the flag says. A malformed flag, a lane given
                 twice or a lane cells.tsv does not name exits 2
  --run-capture  the runner to launch per cell (self-test seam)
  --kill-grace, --poll-seconds, --size-poll-seconds
                 tuning: the SIGTERM -> SIGKILL grace (default 120 s; a
                 shorter one can cut off a stopped cell's evidence), and
                 how often the children and the scratch sizes are polled

The binary. Before run.json is written and before any cell, the routectl
binary is resolved as run_capture.sh resolves it (ROUTECTL_BIN, else
<repo>/target/release/routectl), opened once, and copied through that one
descriptor to <report-dir>/routectl.bin (mode 0500, at most 256 MiB) while
its bytes are hashed. A hash other than --binary-sha256, or a binary that
is missing, not a regular file or over the cap, exits 5 and leaves no
run.json, no cells/ and no routectl.bin. Every cell's child gets
ROUTECTL_BIN=<report-dir>/routectl.bin, never the caller's ROUTECTL_BIN, so
a rebuild during the run cannot reach a cell; with --seat-label it also
gets ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=<label>. run.json's identity
records the commit, the hash and the label.

Before launch. After --only, the cells that will not launch are marked in
this order, each step over the cells the earlier ones left PENDING:
  1. holds: every cell of a lane held in held_lanes.tsv or by --hold is
     NOT_RUN(held) with the hold's detail (matrix.apply_holds)
  2. the token-budget refusal, over the lanes with a cell still PENDING:
     a required paid lane without --token-budget exits 2, a held paid
     lane needs none (budget.check)
  3. every cell of an opt-in paid lane without --token-budget is
     NOT_RUN(token-budget) with detail not-opted-in
     (budget.mark_not_opted_in)
  4. the driver and key file checks (matrix.preflight)
  5. the AWS profile check for Bedrock cells
A held or not-opted-in cell is never launched and its driver, key file and
AWS inputs are never looked at. Such cells stay in run.json, so the run is
not partial.

The seat token. When a cell that reads the Claude seat (provider anthropic)
is still PENDING after those steps, the seat record's expires_at_unix is
read once on the host, from the file run_capture.sh will read (--seat,
else $XDG_CONFIG_HOME, else ~/.config) under the key --seat-label selects;
the token is never read. One seat cell needs the token to outlast its
whole life (seat_horizon.cell_life: run_capture.sh's start margin, the
cell bound, its kill-after grace and the refresh lead, plus a small
admission slack). When the token cannot cover even one cell the run exits
6 before run.json ("renew the seat or shorten the run"). When it covers
less than --deadline, the deadline is shortened to what it covers and one
`deadline-shortened` line names the new value; cells left unstarted at it
are CAP_REACHED(deadline), so the run is INCOMPLETE. An expiry that cannot
be read is logged as `seat-expiry-unread` and the deadline is kept; each
cell's runner then refuses by name (exit 20).

Paid lanes. run.json records token_budgets with identity before the first
cell. A paid lane runs one cell at a time (its next cell waits while one
is in flight; free lanes keep --concurrency). Right before a paid cell
launches, its lane's billed use so far (lane_use.py) is read: at or over
the budget, that cell and the lane's other unstarted cells are
NOT_RUN(token-budget) with detail budget-reached; when a started cell of
the lane ended with no usage record (exited without one, timed out, hit
its size cap or was interrupted) they are stopped with detail
lane-use-unknown. The budget stops launches, it is not a ceiling: a lane
overshoots it by at most the one cell that crossed it (budget.py).

Plan. --plan builds the run exactly as a run would (--only, the steps in
Before launch, the same exit 2 for each refusal), hashes the binary
without copying it (a hash other than --binary-sha256 exits 5 and prints
no plan), prints on stdout the image, the harness pins with their as_of,
the compiled-vs-harness line per client, "models refreshed: N of M lanes"
and one model-sources row per lane (NOT REFRESHED on a lane that is not
refreshed), the same values the report shows, then the cell time limit
(--cell-timeout, the value run.json records), the cells planned and to
launch per lane, and exits 0. It creates nothing (no report dir, run.lock, run.json or
routectl.bin) and starts no cell. With --estimate-from, each lane also
shows the earlier run's per-cell average times the cells planned here,
rounded half up, for requests and each token field (requests unknown
from a schema 1 run; "no estimate" for a lane that run has no usage
for); a paid lane also shows its budget, estimated dollars and a warning
when the estimate exceeds the budget (estimate.py). An unreadable or
refused --estimate-from exits 2.

Per cell. The cell gets its own scratch directory, <report-dir>/cells/<id>,
created 0700 here and passed as run_capture.sh's --scratch (the runner's
stdout and stderr go to cells/<id>.runner.log, 0600, beside it); evidence is
read from that HOST path only, never from a path the container named. The
container is named routectl-cell-<run-id>-<n>, n the cell's index in
run.json. Each cell also carries its own wall-clock bound: run_capture.sh
gets --max-seconds ceil(--cell-timeout + --kill-grace + 180), enforced by
`timeout` as the container's PID 1, so a cell ends even if this script is
SIGKILLed, while this script's own TIMEOUT stop always fires first.
A cell with a key file has its key re-checked and read through
matrix.open_key_file at launch and exported to the child as
ROUTECTL_DRIVER_<PROVIDER>_API_KEY; the child's environment is built from
an allowlist, so no other credential reaches it. The key is never placed
in an argument vector or in run.py's own log. cells/<id>.runner.log is
untrusted container output and may contain the cell's key: it is 0600, must
not be shared, and must not be printed to a terminal. A cell whose providers
include bedrock gets the --aws-* inputs as run_capture.sh flags (paths and a
profile name, no secret); without them it is NOT_RUN(credential) before
launch.

Stop sequence (timeout, size cap, interrupt), in cell_process.py: SIGTERM
to the cell's process group, grace, SIGKILL, `docker rm -f <name>`, then a
bounded reap. The runner uses the grace to end the client, take the daemon's
snapshots, write the cell's evidence and keep the end of the daemon's trace
as .cell-evidence/stopped_trace.log (capture_driver.sh); it exits as soon as
that is done, normally within seconds. A cell being stopped holds back no
other: the loop goes on, and a signal asks every running cell at once. A runner that ended on its own other than cleanly (0, 2-21)
also has its container removed. However the run ends (normally, on a
signal, or on an exception) one sweep removes every container named
routectl-cell-<run-id>-* and records "leftover-containers" or
"sweep-failed" as run_stop; the first run_stop stands, later ones are
logged. A signal received at any point gives that signal's exit code.

Exit code -> state, in precedence order:
  9 (the daemon survived SIGKILL)  EXITED(9); a stop this script made
                                   rides in detail
  stopped here                     TIMEOUT | CAP_REACHED(size) | INTERRUPTED
  leader not reaped                INTERRUPTED, detail unreaped
  20 (credential refused by name)  NOT_RUN(credential)
  21 (seat token too near expiry)  CAP_REACHED(seat-expiry), which makes the
                                   run and its report INCOMPLETE
  129 / 130 / 143, or a signal     INTERRUPTED (signalled by someone else)
  anything else                    EXITED(rc), recorded as is
An EXITED(5) cell whose traced ingress tokens lack its expected ingress
marks every PENDING cell of the same (driver, lane, connection mode)
NOT_RUN(ingress). An EXITED cell's token counts come from its usage
snapshot (run.json `tokens`, null when its evidence is incomplete).

Caps: each cell is charged its scratch tree plus cells/<id>.runner.log. A
stopped cell's kept trace counts toward the run cap and not the cell cap.
Sizes are polled, not enforced per write, so a cell can overshoot a cap by
about its write rate times --size-poll-seconds. Every running cell is
re-measured before a launch; once the total reaches --run-cap-bytes, every unstarted cell is CAP_REACHED(run-size); when
none is left to carry that, the next cell to exit cleanly is recorded with
detail run-size, which ledger.bound_stopped counts. Either way the first
crossing sets run.json's top-level run_stop to "run-size".

Exit status: 0 when every cell is terminal, none was stopped by a bound or
a signal and run_stop is null; 1 otherwise; 2 usage; 3 another run holds
the lock; 4 the report dir is refused; 5 the binary is refused (its hash
is not --binary-sha256, or it cannot be read); 6 the seat token
cannot outlast one seat cell (see The seat token); 128 + signum on SIGHUP, SIGINT,
SIGQUIT, SIGUSR1, SIGUSR2, SIGALRM or SIGTERM (e.g. 129 / 130 / 131 / 143),
each of which stops every running cell and sweeps first.
"""

from __future__ import annotations

import argparse
import errno
import fcntl
import fnmatch
import logging
import math
import os
import re
import secrets
import signal
import stat
import subprocess
import sys
import time
from dataclasses import dataclass, replace
from types import MappingProxyType
from typing import Callable, Dict, List, Mapping, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)

import binary_snapshot  # noqa: E402
import budget  # noqa: E402
import cell_process  # noqa: E402
import estimate  # noqa: E402
import evidence  # noqa: E402
import launch_key  # noqa: E402
import ledger  # noqa: E402
import matrix  # noqa: E402
import paid_lanes  # noqa: E402
import scratch_size  # noqa: E402
import seat_horizon  # noqa: E402
from ledger import CapReason, CellSpec, CellState, NotRunReason, RunIdentity, RunLedger  # noqa: E402

LOG = logging.getLogger("wire_watch.run")

EXIT_OK = 0
EXIT_INCOMPLETE = 1
EXIT_USAGE = 2
EXIT_LOCKED = 3
EXIT_REPORT_DIR = 4
EXIT_BINARY = 5
EXIT_SEAT_HORIZON = 6
# Every signal whose default action would end run.py without its sweep.
EXIT_FOR_SIGNAL = {
    sig: 128 + int(sig)
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGQUIT, signal.SIGUSR1, signal.SIGUSR2, signal.SIGALRM, signal.SIGTERM)
}

DEFAULT_RUN_CAPTURE = os.path.join(REPO, "scripts", "container", "run_capture.sh")
DEFAULT_IMAGE = "routectl-capture:default"
KEY_DIR_NAME = "routectl-wire-watch"
DEFAULT_CONCURRENCY = 2
# Set from measured cell times: over 2138 completed cells of three earlier
# full runs, timed from the cell directory's creation to its client result
# file, p50 4.4 s, p90 29 s, p99 150 s, max 220 s (one codex mcp-tools
# cell). 600 s is about 2.7x that max and 4x the p99. NVIDIA NIM was not in
# those runs; a slow lane is re-run with --only and a longer --cell-timeout.
DEFAULT_CELL_TIMEOUT_S = 600
DEFAULT_DEADLINE_S = 12 * 60 * 60
DEFAULT_CELL_CAP_BYTES = 256 * 1024 * 1024
DEFAULT_RUN_CAP_BYTES = 8 * 1024 * 1024 * 1024
# A stopped cell's runner writes its evidence before it exits, which its own
# bounds hold under run_capture.sh's KILL_AFTER_SECONDS; test_run adds them up.
DEFAULT_KILL_GRACE_S = 120.0
DEFAULT_POLL_S = 0.2
DEFAULT_SIZE_POLL_S = 2.0
# Added to cell timeout + kill grace for the in-container bound, so this
# script's own stop and its `docker rm -f` land well before it.
CELL_BOUND_MARGIN_S = 180

RUN_JSON = "run.json"
RUN_LOCK = "run.lock"
CELLS_DIR = "cells"
IN_CONTAINER_DRIVERS = "/workspace/scripts/drivers"

# run_capture.sh's --name grammar; a name outside it is a usage error there.
CELL_NAME_PREFIX = "routectl-cell-"
CELL_NAME_RE = re.compile(r"^routectl-cell-[a-z0-9][a-z0-9_.-]{0,62}$")

# Exit codes with a fixed meaning (capture_driver.sh / run_capture.sh).
RC_DAEMON_SURVIVED = 9
RC_INGRESS_OR_REFUSAL = 5
RC_CREDENTIAL_REFUSED = 20
RC_SEAT_EXPIRING = 21
RC_SIGNALLED = frozenset({129, 130, 143})
# The codes a runner that ended on its own returns after its container is
# gone (or before it ever started): capture_driver.sh's 0 and 2-9 and
# run_capture.sh's pre-docker refusals 10-21. Any other end, a signal from
# outside included, may have left the container running.
RC_CLEAN_EXIT = frozenset({0, *range(2, 22)})

# What the child (run_capture.sh, then docker) may inherit: docker's own
# client settings. Everything else, credentials and the caller's
# ROUTECTL_BIN included, is dropped; a cell gets its binary from cell_vars.
CHILD_ENV_ALLOW = (
    "PATH",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_RUNTIME_DIR",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "DOCKER_HOST",
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
)
SEAT_ENV = "ROUTECTL_CAPTURE_CELL_SEAT"
SEAT_LABEL_ENV = "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL"
AWS_PROFILE_PROVIDER = matrix.AWS_PROFILE_PROVIDER
AWS_PROFILE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
NO_AWS_PROFILE = "no-aws-profile"


class Refused(Exception):
    def __init__(self, code: int, message: str) -> None:
        super().__init__(message)
        self.code = code


@dataclass(frozen=True)
class AwsProfile:
    """The operator's AWS profile inputs: a name and two host paths."""

    profile: str
    config: str
    credential_file: str


@dataclass(frozen=True)
class Options:
    report_dir: Optional[str]
    key_dir: str
    image: str
    concurrency: int
    cell_timeout: float
    deadline: float
    cell_cap_bytes: int
    run_cap_bytes: int
    seat: Optional[str]
    only: Tuple[str, ...]
    run_capture: str
    kill_grace: float
    poll: float
    size_poll: float
    identity: RunIdentity
    aws: Optional[AwsProfile] = None
    paid_lanes: str = paid_lanes.DEFAULT_PATH
    token_budgets: Mapping[str, int] = MappingProxyType({})
    holds: Mapping[str, str] = MappingProxyType({})
    plan_only: bool = False
    estimate_from: Optional[str] = None


@dataclass
class Running:
    """One launched cell. Mutable: only the run loop owns it."""

    spec: CellSpec
    name: str
    scratch: str
    proc: "subprocess.Popen[bytes]"
    started: float
    size: int = 0
    cap_checked: float = 0.0
    # Why the runner was asked to stop, and when, by the monotonic clock.
    stopping: Optional[str] = None
    stop_asked: float = 0.0


def default_key_dir(environ: Dict[str, str]) -> str:
    base = environ.get("XDG_CONFIG_HOME") or os.path.join(os.path.expanduser("~"), ".config")
    return os.path.join(base, KEY_DIR_NAME)


def new_run_id() -> str:
    """Lowercase UTC timestamp plus a nonce: [0-9a-z-] only, 22 chars."""
    return time.strftime("%Y%m%dt%H%M%S", time.gmtime()) + "-" + secrets.token_hex(3)


def container_name(run_id: str, index: int) -> str:
    name = f"{CELL_NAME_PREFIX}{run_id}-{index}"
    if not CELL_NAME_RE.fullmatch(name):
        raise ValueError(f"container name {name!r} is outside run_capture.sh's --name grammar")
    return name


def key_env_name(provider: str) -> str:
    return "ROUTECTL_DRIVER_%s_API_KEY" % provider.upper().replace("-", "_")


def child_env(
    base: Dict[str, str], seat: Optional[str], key: Optional[Tuple[str, str]], extra: Optional[Dict[str, str]] = None
) -> Dict[str, str]:
    env = {name: base[name] for name in CHILD_ENV_ALLOW if name in base}
    if seat is not None:
        env[SEAT_ENV] = seat
    if key is not None:
        env[key[0]] = key[1]
    env.update(extra or {})
    return env


def cell_vars(binary: str, seat_label: Optional[str]) -> Dict[str, str]:
    """What every cell's runner is told beyond the allowlist: the snapshot
    to mount, and the labelled seat when one was named."""
    env = {binary_snapshot.BINARY_ENV: binary}
    if seat_label is not None:
        env[SEAT_LABEL_ENV] = seat_label
    return env


def cell_bound_seconds(opts: Options) -> int:
    """run_capture.sh's --max-seconds for every cell of this run."""
    return math.ceil(opts.cell_timeout + opts.kill_grace + CELL_BOUND_MARGIN_S)


def capture_argv(opts: Options, spec: CellSpec, name: str, scratch: str) -> List[str]:
    max_seconds = cell_bound_seconds(opts)
    argv = [
        opts.run_capture, "--scratch", scratch, "--image", opts.image, "--name", name,
        "--max-seconds", str(max_seconds),
    ]
    for provider in spec.providers:
        argv += ["--provider", provider]
    if opts.aws is not None and AWS_PROFILE_PROVIDER in spec.providers:
        argv += [
            "--aws-profile", opts.aws.profile,
            "--aws-config", opts.aws.config,
            "--aws-credential-file", opts.aws.credential_file,
        ]
    argv += [
        "--",
        "--lane", spec.lane,
        "--case", spec.case,
        "--expected-ingress", spec.expected_ingress,
        "--connection-mode", spec.connection_mode,
        "--",
        "env", f"ROUTECTL_DRIVER_REQUEST_MODEL={spec.model}",
        f"{IN_CONTAINER_DRIVERS}/{spec.driver}",
    ]
    return argv


# ---------------------------------------------------------------------
# Exit classification
# ---------------------------------------------------------------------

STOP_TIMEOUT = "timeout"
STOP_SIZE = "size"
STOP_INTERRUPT = "interrupted"
OVER_RUN_CAP = CapReason.RUN_SIZE.value


@dataclass(frozen=True)
class Verdict:
    state: CellState
    rc: Optional[int] = None
    reason: Optional[str] = None
    detail: Optional[str] = None


def classify(rc: Optional[int], stopped: Optional[str]) -> Verdict:
    """The ledger move for a cell whose runner ended with `rc` (None when
    its leader could not be reaped), given the stop this script made (None
    when it ended on its own)."""
    if rc == RC_DAEMON_SURVIVED:
        return Verdict(CellState.EXITED, rc=rc, detail=stopped)
    if stopped == STOP_TIMEOUT:
        return Verdict(CellState.TIMEOUT)
    if stopped == STOP_SIZE:
        return Verdict(CellState.CAP_REACHED, reason=CapReason.SIZE.value)
    if stopped == STOP_INTERRUPT:
        return Verdict(CellState.INTERRUPTED)
    if rc is None:
        return Verdict(CellState.INTERRUPTED, detail="unreaped")
    if rc == RC_CREDENTIAL_REFUSED:
        return Verdict(CellState.NOT_RUN, reason=NotRunReason.CREDENTIAL.value, detail="refused")
    if rc == RC_SEAT_EXPIRING:
        return Verdict(CellState.CAP_REACHED, reason=CapReason.SEAT_EXPIRY.value)
    if rc < 0:
        return Verdict(CellState.INTERRUPTED, detail=f"signal-{-rc}")
    if rc in RC_SIGNALLED:
        return Verdict(CellState.INTERRUPTED, detail=f"rc-{rc}")
    return Verdict(CellState.EXITED, rc=rc)


def ingress_mismatch(scratch: str, expected: str) -> bool:
    """True only when the cell's traced ingress tokens are readable and lack
    the expected one; unreadable evidence proves nothing either way."""
    kinds = evidence.read_ingress_kinds(os.path.join(scratch, evidence.EVIDENCE_DIRNAME))
    return kinds is not None and expected not in kinds


def cell_tokens(scratch: str) -> Optional[ledger.Tokens]:
    result = evidence.read_cell(scratch)
    if isinstance(result, evidence.Incomplete):
        return None
    return ledger.tokens_from_totals(result.usage_totals)


# ---------------------------------------------------------------------
# The run
# ---------------------------------------------------------------------

SWEEP_STOPS = {
    cell_process.SWEEP_FAILED: ledger.RunStop.SWEEP_FAILED,
    cell_process.SWEEP_LEFTOVERS: ledger.RunStop.LEFTOVER_CONTAINERS,
}


class Signals:
    """The first EXIT_FOR_SIGNAL signal received. The handler only records
    it; the run loop acts on it, so no transition is ever cut in half."""

    def __init__(self) -> None:
        self.received: Optional[int] = None

    def install(self) -> None:
        for signum in EXIT_FOR_SIGNAL:
            signal.signal(signum, self._handle)

    def _handle(self, signum: int, frame: object) -> None:
        del frame
        if self.received is None:
            self.received = signum


class Run:
    def __init__(
        self, opts: Options, led: RunLedger, run_id: str, environ: Dict[str, str], signals: Signals, binary: str
    ) -> None:
        self.opts = opts
        self.cell_vars = cell_vars(binary, opts.identity.seat_label)
        self.admission = budget.Admission(opts.token_budgets)
        self.led = led
        self.run_id = run_id
        self.environ = environ
        self.path = os.path.join(opts.report_dir, RUN_JSON)
        self.cells_dir = os.path.join(opts.report_dir, CELLS_DIR)
        self.index = {e.spec.id: i for i, e in enumerate(led.entries)}
        self.pending = [e.spec.id for e in led.entries if e.state is CellState.PENDING]
        self.running: Dict[str, Running] = {}
        self.done_bytes = 0
        self.signals = signals
        self.run_cap_marked_on_cell = False
        self.run_cap_crossed = False

    def move(self, cell_id: str, verdict: Verdict) -> None:
        self.led = self.led.transition(
            cell_id, verdict.state, rc=verdict.rc, reason=verdict.reason, detail=verdict.detail
        )
        ledger.write_atomic(self.path, self.led)
        entry = self.led.entry(cell_id)
        LOG.info(
            "event=cell-state cell=%s state=%s rc=%s reason=%s detail=%s",
            cell_id, entry.state.value, entry.rc, entry.reason, entry.detail,
        )

    def cap_pending(self, reason: CapReason) -> None:
        for cell_id in self.pending:
            self.move(cell_id, Verdict(CellState.CAP_REACHED, reason=reason.value))
            if reason is CapReason.RUN_SIZE:
                self.run_cap_marked_on_cell = True
        self.pending = []

    def note_run_size(self) -> bool:
        """Whether the cells' scratch trees together have reached the run
        cap, from the sizes as last measured. The first crossing is written
        to run.json as run_stop, so it is on record whatever any cell says."""
        if self.run_cap_crossed:
            return True
        used = self.done_bytes + sum(r.size for r in self.running.values())
        if used < self.opts.run_cap_bytes:
            return False
        self.run_cap_crossed = True
        LOG.error("event=run-cap-crossed run=%s used=%d cap=%d", self.run_id, used, self.opts.run_cap_bytes)
        self.record_run_stop(ledger.RunStop.RUN_SIZE)
        return True

    def record_run_stop(self, stop: ledger.RunStop) -> None:
        """Write the run-level stop to run.json now. The first one stands;
        a later one is only logged."""
        if self.led.run_stop is not None:
            LOG.error(
                "event=run-stop-not-recorded run=%s kept=%s also=%s", self.run_id, self.led.run_stop.value, stop.value
            )
            return
        self.led = self.led.with_run_stop(stop)
        ledger.write_atomic(self.path, self.led)

    def measure(self, run: Running) -> int:
        """The cell's scratch bytes plus its runner log, bounded only by the
        larger cap, so the figure that feeds the run total is never the cell
        cap's sentinel. The log is run.py's own file, out of the container's
        reach, so a plain lstat of it is trusted."""
        bound = max(self.opts.cell_cap_bytes, self.opts.run_cap_bytes) + scratch_size.KEPT_TRACE_MAX_CHARGE
        run.size = scratch_size.tree_size(run.scratch, bound) + scratch_size.runner_log_bytes(self.cells_dir, run.spec.id)
        return run.size

    def over_cell_cap(self, run: Running) -> bool:
        """As last measured. A stopped run's kept trace is left out: it is
        written after the stop, and must not turn it into a size stop."""
        return run.size - scratch_size.kept_trace_bytes(run.scratch) > self.opts.cell_cap_bytes

    def refresh_sizes(self) -> None:
        for run in self.running.values():
            self.measure(run)

    def admission_closed(self, deadline: float) -> bool:
        """Read at the last moment before a runner starts: a signal leaves
        the pending cells to interrupt(), a passed deadline caps them."""
        if self.signals.received is not None:
            return True
        if time.monotonic() >= deadline:
            self.cap_pending(CapReason.DEADLINE)
            return True
        return False

    def launch(self, spec: CellSpec, deadline: float) -> None:
        """Start one cell, or decline to. Every preparation step (key read,
        scratch dir, runner log) comes first. Then the handled signals are
        blocked, admission_closed() is checked a final time, the runner is
        spawned and the cell registered in self.running, and the mask is
        restored. That final check is the linearization point: a cell is
        never started after a deadline or a signal observable there, and a
        signal arriving after it is delivered only once the cell is
        tracked, so interrupt() stops it and the sweep removes its
        container. RUNNING is recorded only after the runner started."""
        key: Optional[Tuple[str, str]] = None
        if spec.key_file is not None:
            value, problem = launch_key.read_key(self.opts.key_dir, spec.key_file)
            if value is None:
                self.move(spec.id, Verdict(CellState.NOT_RUN, reason=NotRunReason.CREDENTIAL.value, detail=problem))
                return
            key = (key_env_name(spec.providers[0]), value)
        scratch = os.path.join(self.cells_dir, spec.id)
        name = container_name(self.run_id, self.index[spec.id])
        os.mkdir(scratch, 0o700)
        log_fd: Optional[int] = None
        try:
            log_fd = cell_process.open_runner_log(self.cells_dir, spec.id)
            argv = capture_argv(self.opts, spec, name, scratch)
            env = child_env(self.environ, self.opts.seat, key, self.cell_vars)
            if not self.spawn_admitted(spec, name, scratch, argv, env, log_fd, deadline):
                return
        except OSError as exc:
            LOG.error("event=launch-failed cell=%s error=%s", spec.id, exc.__class__.__name__)
            self.move(spec.id, Verdict(CellState.NOT_RUN, reason=NotRunReason.DRIVER.value, detail="launch-failed"))
            return
        finally:
            self.close_runner_log(spec.id, log_fd)
        self.move(spec.id, Verdict(CellState.RUNNING))
        LOG.info("event=launch cell=%s name=%s pid=%d", spec.id, name, self.running[spec.id].proc.pid)

    def spawn_admitted(
        self, spec: CellSpec, name: str, scratch: str, argv: List[str], env: Dict[str, str], log_fd: int,
        deadline: float,
    ) -> bool:
        """The final check, the spawn and the registration, with the handled
        signals deferred across all three. False when admission is closed:
        the cell is left PENDING for interrupt() or capped by the deadline."""
        blocked = signal.pthread_sigmask(signal.SIG_BLOCK, EXIT_FOR_SIGNAL)
        try:
            self.pending.insert(0, spec.id)
            if self.admission_closed(deadline):
                return False
            self.pending.pop(0)
            proc = cell_process.spawn_runner(argv, env, log_fd, EXIT_FOR_SIGNAL)
            self.running[spec.id] = Running(spec=spec, name=name, scratch=scratch, proc=proc, started=time.monotonic())
            return True
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)

    @staticmethod
    def close_runner_log(cell_id: str, log_fd: Optional[int]) -> None:
        if log_fd is None:
            return
        try:
            os.close(log_fd)
        except OSError as exc:
            LOG.error("event=runner-log-close-failed cell=%s error=%s", cell_id, exc.__class__.__name__)

    def finish(self, run: Running, stopped: Optional[str]) -> None:
        if stopped is None:
            rc = cell_process.end_exited(run.proc)
            if rc not in RC_CLEAN_EXIT:
                cell_process.remove_container(run.name, child_env(self.environ, None, None))
        else:
            rc = self.stop_cell(run)
        del self.running[run.spec.id]
        self.done_bytes += self.measure(run)
        if stopped is None and self.over_cell_cap(run) and rc != RC_DAEMON_SURVIVED:
            stopped = STOP_SIZE
        verdict = classify(rc, stopped)
        if (
            self.note_run_size()
            and not self.run_cap_marked_on_cell
            and not self.pending
            and verdict.state is CellState.EXITED
            and verdict.detail is None
        ):
            verdict = replace(verdict, detail=OVER_RUN_CAP)
            self.run_cap_marked_on_cell = True
        self.move(run.spec.id, verdict)
        if verdict.state is not CellState.EXITED:
            return
        tokens = cell_tokens(run.scratch)
        if tokens is not None:
            self.led = self.led.with_tokens(run.spec.id, tokens)
            ledger.write_atomic(self.path, self.led)
        if rc == RC_INGRESS_OR_REFUSAL and ingress_mismatch(run.scratch, run.spec.expected_ingress):
            self.mark_pairing_not_run(run.spec)

    def stop_cell(self, run: Running) -> Optional[int]:
        return cell_process.stop(
            run.proc, self.opts.kill_grace, self.opts.poll, run.name, child_env(self.environ, None, None),
            run.stop_asked,
        )

    @staticmethod
    def begin_stop(run: Running, why: str) -> None:
        """Ask the runner to stop. The loop finishes the cell once the runner
        has exited or its grace is over, and watches the others meanwhile."""
        if run.stopping is None:
            run.stopping, run.stop_asked = why, cell_process.request_stop(run.proc)

    def mark_pairing_not_run(self, spec: CellSpec) -> None:
        pairing = (spec.driver, spec.lane, spec.connection_mode)
        keep = []
        for cell_id in self.pending:
            other = self.led.entry(cell_id).spec
            if (other.driver, other.lane, other.connection_mode) == pairing:
                self.move(cell_id, Verdict(CellState.NOT_RUN, reason=NotRunReason.INGRESS.value, detail="mismatch"))
            else:
                keep.append(cell_id)
        self.pending = keep

    def poll_running(self) -> None:
        """The clock and the signal flag are re-read before each cell: one
        cell's size walk must not delay another's timeout or a signal."""
        for run in list(self.running.values()):
            if self.signals.received is not None:
                return
            now = time.monotonic()
            if cell_process.leader_exited(run.proc):
                self.finish(run, run.stopping)
                continue
            if run.stopping is not None:
                if now - run.stop_asked >= self.opts.kill_grace:
                    self.finish(run, run.stopping)
                continue
            if now - run.started >= self.opts.cell_timeout:
                self.begin_stop(run, STOP_TIMEOUT)
                continue
            # fill_slots re-measures every cell on each pass without checking
            # the cell cap, so this clock is kept apart from measure().
            if now - run.cap_checked >= self.opts.size_poll:
                run.cap_checked = now
                self.measure(run)
                if self.over_cell_cap(run):
                    self.begin_stop(run, STOP_SIZE)
        self.note_run_size()

    def fill_slots(self, deadline: float) -> None:
        while self.pending and len(self.running) < self.opts.concurrency:
            if self.admission_closed(deadline):
                return
            # The walk (and the key read in launch) can take long enough for
            # the deadline to pass or a signal to arrive; launch() decides
            # admission again right before the runner starts.
            self.refresh_sizes()
            if self.note_run_size():
                self.cap_pending(CapReason.RUN_SIZE)
                return
            spec = self.next_admissible()
            if spec is None:
                return
            if self.stop_paid_lane(spec):
                continue
            self.launch(spec, deadline)

    def next_admissible(self) -> Optional[CellSpec]:
        """The first pending cell whose lane is not held, taken out of
        pending; a held cell keeps its place. While a cell is held its lane
        has one running, so the loop still ends once that one finishes."""
        running_lanes = {r.spec.lane for r in self.running.values()}
        for i, cell_id in enumerate(self.pending):
            spec = self.led.entry(cell_id).spec
            if not self.admission.held(spec.lane, running_lanes):
                del self.pending[i]
                return spec
        return None

    def stop_paid_lane(self, spec: CellSpec) -> bool:
        """Stop the cell's lane when its budget says so: this cell and
        every unstarted cell of the lane become NOT_RUN(token-budget)."""
        detail = self.admission.stop_detail(self.led, spec.lane)
        if detail is None:
            return False
        LOG.info("event=lane-stopped lane=%s detail=%s", spec.lane, detail)
        stopped = [spec.id] + [c for c in self.pending if self.led.entry(c).spec.lane == spec.lane]
        self.pending = [c for c in self.pending if c not in stopped]
        for cell_id in stopped:
            self.move(cell_id, Verdict(CellState.NOT_RUN, reason=NotRunReason.TOKEN_BUDGET.value, detail=detail))
        return True

    def interrupt(self) -> None:
        """Every cell is asked before any is waited for, so their graces run
        together."""
        for run in self.running.values():
            self.begin_stop(run, STOP_INTERRUPT)
        for run in list(self.running.values()):
            self.finish(run, run.stopping)
        for cell_id in self.pending:
            self.move(cell_id, Verdict(CellState.INTERRUPTED, detail=ledger.UNSTARTED))
        self.pending = []

    def execute(self) -> int:
        """Run the loop, then, on every way out of it (normal, signal or
        exception), stop what is still running and sweep this run's
        containers exactly once. A failure while closing out is logged and
        never replaces an exception the loop raised."""
        try:
            self._execute()
        finally:
            closed_clean = self.close_out()
        if self.signals.received is not None:
            return EXIT_FOR_SIGNAL.get(signal.Signals(self.signals.received), EXIT_INCOMPLETE)
        status = self.exit_status()
        return status if closed_clean else EXIT_INCOMPLETE

    def close_out(self) -> bool:
        """True only when the sweep confirmed no container of this run."""
        prefix = f"{CELL_NAME_PREFIX}{self.run_id}-"
        result = cell_process.close_out(self.abandon_running, prefix, child_env(self.environ, None, None))
        stop = SWEEP_STOPS.get(result)
        if stop is None:
            return True
        LOG.error("event=run-end run=%s status=incomplete why=%s", self.run_id, stop.value)
        try:
            self.record_run_stop(stop)
        except Exception as exc:
            # Best effort: the write can fail as the loop did (a full disk),
            # and the loop's own exception must be the one that propagates.
            LOG.error("event=run-stop-write-failed run=%s stop=%s error=%s", self.run_id, stop.value, exc.__class__.__name__)
        return False

    def abandon_running(self) -> None:
        """Stop any cell the loop left running, without touching run.json."""
        for run in self.running.values():
            self.begin_stop(run, STOP_INTERRUPT)
        for run in list(self.running.values()):
            self.stop_cell(run)
            del self.running[run.spec.id]
            LOG.error("event=cell-abandoned cell=%s", run.spec.id)

    def _execute(self) -> None:
        deadline = time.monotonic() + self.opts.deadline
        LOG.info("event=run-start run=%s cells=%d pending=%d", self.run_id, len(self.led.entries), len(self.pending))
        while (self.pending or self.running) and self.signals.received is None:
            self.fill_slots(deadline)
            self.poll_running()
            if self.pending or self.running:
                time.sleep(self.opts.poll)
        if self.signals.received is not None:
            self.interrupt()

    def exit_status(self) -> int:
        entries = self.led.entries
        if self.led.run_stop is not None:
            LOG.info("event=run-end run=%s status=incomplete run_stop=%s", self.run_id, self.led.run_stop.value)
            return EXIT_INCOMPLETE
        if all(e.state in ledger.TERMINAL for e in entries) and not any(ledger.bound_stopped(e) for e in entries):
            LOG.info("event=run-end run=%s status=complete", self.run_id)
            return EXIT_OK
        LOG.info("event=run-end run=%s status=incomplete", self.run_id)
        return EXIT_INCOMPLETE


# ---------------------------------------------------------------------
# Report dir and lock
# ---------------------------------------------------------------------


def prepare_report_dir(path: str) -> str:
    absolute = os.path.abspath(path)
    real = os.path.realpath(absolute)
    repo = os.path.realpath(REPO)
    if real == repo or real.startswith(repo + os.sep):
        raise Refused(EXIT_REPORT_DIR, "the report dir is inside this repo, which the capture cell mounts read-only")
    try:
        os.makedirs(absolute, mode=0o700, exist_ok=True)
        info = os.lstat(absolute)
    except OSError as exc:
        raise Refused(EXIT_REPORT_DIR, f"the report dir cannot be created: {exc.strerror}") from None
    if not stat.S_ISDIR(info.st_mode):
        raise Refused(EXIT_REPORT_DIR, "the report dir is not a directory (or is a symlink)")
    if info.st_uid != os.geteuid() or info.st_mode & 0o022:
        raise Refused(EXIT_REPORT_DIR, "the report dir must be owned by this user and writable by no one else")
    return absolute


def take_lock(report_dir: str) -> int:
    flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
    try:
        fd = os.open(os.path.join(report_dir, RUN_LOCK), flags, 0o600)
    except OSError as exc:
        raise Refused(EXIT_REPORT_DIR, f"the run lock cannot be opened: {exc.strerror}") from None
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as exc:
        os.close(fd)
        if exc.errno in (errno.EWOULDBLOCK, errno.EAGAIN):
            raise Refused(EXIT_LOCKED, "another run holds this report dir") from None
        raise Refused(EXIT_REPORT_DIR, f"the run lock cannot be taken: {exc.strerror}") from None
    return fd


def refuse_earlier_run(report_dir: str) -> None:
    for name in (RUN_JSON, CELLS_DIR, binary_snapshot.SNAPSHOT_NAME):
        if os.path.lexists(os.path.join(report_dir, name)):
            raise Refused(EXIT_REPORT_DIR, f"the report dir already holds {name}; a paid cell is never re-run")


def plan(opts: Options) -> RunLedger:
    paths = matrix.Paths.from_root(REPO)
    specs = matrix.expand(paths, matrix.load_rows(paths))
    if opts.only:
        specs = tuple(s for s in specs if any(fnmatch.fnmatchcase(s.id, g) for g in opts.only))
        if not specs:
            raise Refused(EXIT_USAGE, "--only matches no cell")
    holds = matrix.add_flag_holds(paths, matrix.read_holds(paths), opts.holds)
    led = RunLedger.new(matrix.run_inputs(paths, specs), specs).with_image(opts.image).with_only(opts.only)
    led = matrix.apply_holds(led, holds)
    paid = load_paid_lanes(opts, paths)
    check_budgets(opts, paid, [e.spec for e in led.entries if e.state is CellState.PENDING])
    opt_in = paid_lanes.lanes_admitted(paid, paid_lanes.OPT_IN)
    led = budget.mark_not_opted_in(led, opt_in, opts.token_budgets).with_token_budgets(opts.token_budgets)
    led = led.with_cell_timeout(opts.cell_timeout)
    return refuse_without_aws_profile(matrix.preflight(led, paths, opts.key_dir), opts.aws)


def load_paid_lanes(opts: Options, paths: matrix.Paths) -> Dict[str, paid_lanes.PaidLane]:
    try:
        return paid_lanes.load(opts.paid_lanes, paths.cells_tsv)
    except paid_lanes.PaidLanesError as exc:
        raise Refused(EXIT_USAGE, "the paid-lanes table is refused: " + "; ".join(exc.failures)) from None
    except OSError as exc:
        raise Refused(EXIT_USAGE, f"the paid-lanes table cannot be read: {exc.strerror}") from None


def check_budgets(opts: Options, paid: Mapping[str, paid_lanes.PaidLane], specs: Sequence[CellSpec]) -> None:
    required = paid_lanes.lanes_admitted(paid, paid_lanes.REQUIRED)
    try:
        budget.check((s.lane for s in specs), required, frozenset(paid), opts.token_budgets)
    except budget.BudgetError as exc:
        raise Refused(EXIT_USAGE, str(exc)) from None


def snapshot_binary(opts: Options, environ: Dict[str, str]) -> str:
    source = binary_snapshot.resolve(environ, REPO)
    try:
        return binary_snapshot.snapshot(source, opts.report_dir, opts.identity.binary_sha256)
    except binary_snapshot.BinaryRefused as exc:
        raise Refused(EXIT_BINARY, str(exc)) from None


def check_binary_hash(opts: Options, environ: Dict[str, str]) -> None:
    source = binary_snapshot.resolve(environ, REPO)
    try:
        actual = binary_snapshot.digest(source)
    except binary_snapshot.BinaryRefused as exc:
        raise Refused(EXIT_BINARY, str(exc)) from None
    if actual != opts.identity.binary_sha256:
        raise Refused(
            EXIT_BINARY, f"the routectl binary {source!r} has sha256 {actual}, not --binary-sha256 {opts.identity.binary_sha256}"
        )


def print_plan(opts: Options, environ: Dict[str, str]) -> int:
    led = plan(opts)
    check_binary_hash(opts, environ)
    try:
        source = None if opts.estimate_from is None else estimate.load_source(opts.estimate_from)
    except estimate.EstimateSourceError as exc:
        raise Refused(EXIT_USAGE, str(exc)) from None
    paid = load_paid_lanes(opts, matrix.Paths.from_root(REPO))
    sys.stdout.write(estimate.render(led, source, paid, opts.token_budgets))
    sys.stdout.flush()
    return EXIT_OK


def refuse_without_aws_profile(led: RunLedger, aws: Optional[AwsProfile]) -> RunLedger:
    """Without the AWS profile inputs every still-PENDING cell that needs
    them is NOT_RUN(credential): none is launched to fail at the upstream."""
    if aws is not None:
        return led
    needing = [
        e.spec.id
        for e in led.entries
        if e.state is CellState.PENDING and AWS_PROFILE_PROVIDER in e.spec.providers
    ]
    for cell_id in needing:
        led = led.transition(cell_id, CellState.NOT_RUN, reason=NotRunReason.CREDENTIAL.value, detail=NO_AWS_PROFILE)
    if needing:
        LOG.warning(
            "event=no-aws-profile cells=%d hint=%r",
            len(needing),
            "pass --aws-profile, --aws-config and --aws-credential-file to run the bedrock cells",
        )
    return led


# ---------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------


def _positive(kind: type):
    def parse(text: str):
        value = kind(text)
        # nan compares false with everything, so finiteness is checked first.
        if not math.isfinite(value) or value <= 0:
            raise argparse.ArgumentTypeError("must be a finite positive number")
        return value

    return parse


def parse_holds(values: Sequence[str]) -> Dict[str, str]:
    """{lane: detail} from --hold LANE=TOKEN strings; ValueError on a
    malformed one or a lane given twice. Whether the lane is a cells.tsv
    lane is matrix.add_flag_holds' check."""
    holds: Dict[str, str] = {}
    for value in values:
        lane, sep, token = value.partition("=")
        if (not sep or not ledger.LANE_RE.fullmatch(lane) or len(token) > ledger.DETAIL_MAX
                or not ledger.DETAIL_RE.fullmatch(token)):
            raise ValueError(f"--hold {value!r} is not LANE=TOKEN (TOKEN matching {ledger.DETAIL_RE.pattern})")
        if lane in holds:
            raise ValueError(f"--hold names lane {lane!r} twice")
        holds[lane] = token
    return holds


def parse_args(argv: Sequence[str], environ: Dict[str, str]) -> Options:
    p = argparse.ArgumentParser(prog="run.py", description="Run the wire-watch matrix under bounds.")
    p.add_argument("--report-dir", default=None)
    p.add_argument("--plan", action="store_true")
    p.add_argument("--estimate-from", default=None)
    p.add_argument("--commit", required=True)
    p.add_argument("--binary-sha256", required=True)
    p.add_argument("--seat-label", default=None)
    p.add_argument("--key-dir", default=None)
    p.add_argument("--image", default=DEFAULT_IMAGE)
    p.add_argument("--concurrency", type=_positive(int), default=DEFAULT_CONCURRENCY)
    p.add_argument("--cell-timeout", type=_positive(float), default=DEFAULT_CELL_TIMEOUT_S)
    p.add_argument("--deadline", type=_positive(float), default=DEFAULT_DEADLINE_S)
    p.add_argument("--cell-cap-bytes", type=_positive(int), default=DEFAULT_CELL_CAP_BYTES)
    p.add_argument("--run-cap-bytes", type=_positive(int), default=DEFAULT_RUN_CAP_BYTES)
    p.add_argument("--seat", default=None)
    p.add_argument("--only", action="append", default=[])
    p.add_argument("--run-capture", default=DEFAULT_RUN_CAPTURE)
    p.add_argument("--kill-grace", type=_positive(float), default=DEFAULT_KILL_GRACE_S)
    p.add_argument("--poll-seconds", type=_positive(float), default=DEFAULT_POLL_S)
    p.add_argument("--size-poll-seconds", type=_positive(float), default=DEFAULT_SIZE_POLL_S)
    p.add_argument("--aws-profile", default=None)
    p.add_argument("--aws-config", default=None)
    p.add_argument("--aws-credential-file", default=None)
    p.add_argument("--paid-lanes", default=paid_lanes.DEFAULT_PATH)
    p.add_argument("--token-budget", action="append", default=[])
    p.add_argument("--hold", action="append", default=[])
    ns = p.parse_args(list(argv))
    if ns.report_dir is None and not ns.plan:
        p.error("--report-dir is required unless --plan is given")
    if ns.estimate_from is not None and not ns.plan:
        p.error("--estimate-from goes with --plan")
    try:
        token_budgets = budget.parse_flags(ns.token_budget)
    except budget.BudgetError as exc:
        p.error(str(exc))
    try:
        holds = parse_holds(ns.hold)
    except ValueError as exc:
        p.error(str(exc))
    if not ledger.COMMIT_RE.fullmatch(ns.commit):
        p.error("--commit must be 40 lowercase hex digits")
    if not ledger.SHA256_RE.fullmatch(ns.binary_sha256):
        p.error("--binary-sha256 must be 64 lowercase hex digits")
    if not ledger.IMAGE_RE.fullmatch(ns.image):
        p.error(f"--image must match {ledger.IMAGE_RE.pattern}")
    if ns.seat_label is not None and not ledger.SEAT_LABEL_RE.fullmatch(ns.seat_label):
        p.error("--seat-label must match [A-Za-z0-9._-]+")
    run_capture = os.path.abspath(ns.run_capture)
    if not (os.path.isfile(run_capture) and os.access(run_capture, os.X_OK)):
        p.error("--run-capture is not an executable file")
    aws_inputs = (ns.aws_profile, ns.aws_config, ns.aws_credential_file)
    aws: Optional[AwsProfile] = None
    if any(v is not None for v in aws_inputs):
        if not all(aws_inputs):
            p.error("--aws-profile, --aws-config and --aws-credential-file go together: pass all three or none")
        if not AWS_PROFILE_RE.fullmatch(ns.aws_profile) or ns.aws_profile == "default":
            p.error("--aws-profile must match [A-Za-z0-9][A-Za-z0-9._-]{0,63} and not be 'default'")
        aws = AwsProfile(ns.aws_profile, os.path.abspath(ns.aws_config), os.path.abspath(ns.aws_credential_file))
    return Options(
        report_dir=ns.report_dir,
        key_dir=ns.key_dir if ns.key_dir is not None else default_key_dir(environ),
        image=ns.image,
        concurrency=ns.concurrency,
        cell_timeout=ns.cell_timeout,
        deadline=ns.deadline,
        cell_cap_bytes=ns.cell_cap_bytes,
        run_cap_bytes=ns.run_cap_bytes,
        seat=os.path.abspath(ns.seat) if ns.seat is not None else None,
        only=tuple(ns.only),
        run_capture=run_capture,
        kill_grace=ns.kill_grace,
        poll=ns.poll_seconds,
        size_poll=ns.size_poll_seconds,
        identity=RunIdentity(commit=ns.commit, binary_sha256=ns.binary_sha256, seat_label=ns.seat_label),
        aws=aws,
        paid_lanes=os.path.abspath(ns.paid_lanes),
        token_budgets=MappingProxyType(token_budgets),
        holds=MappingProxyType(holds),
        plan_only=ns.plan,
        estimate_from=ns.estimate_from,
    )


def refusal_code(step: Callable[[], int]) -> int:
    """Run `step`, mapping each refusal of an input to its exit code."""
    try:
        return step()
    except Refused as refused:
        LOG.error("event=refused code=%d why=%r", refused.code, str(refused))
        return refused.code
    except matrix.MatrixError as exc:
        for failure in exc.failures:
            LOG.error("event=matrix-refused failure=%r", failure)
        return EXIT_USAGE
    except (
        ledger.LedgerError,
        matrix.lane_configs.ParseError,
        matrix.harness_pins.HarnessPinsError,
        matrix.compiled_clients.CompiledClientsError,
    ) as exc:
        LOG.error("event=input-refused error=%r", str(exc))
        return EXIT_USAGE
    except OSError as exc:
        LOG.error("event=io-failed error=%s path=%r", exc.__class__.__name__, exc.filename)
        return EXIT_INCOMPLETE


def has_pending_seat_cell(led: RunLedger) -> bool:
    return any(
        e.state is CellState.PENDING and seat_horizon.SEAT_PROVIDER in e.spec.providers for e in led.entries
    )


def clamp_to_seat(opts: Options, led: RunLedger, environ: Dict[str, str], now: float) -> Options:
    """Options whose deadline ends seat-cell admission while the seat token
    can still outlast a cell. Unchanged when no seat cell is pending, when
    the expiry cannot be read (each cell's runner then refuses by name), or
    when --deadline already ends earlier. Refused when the token cannot
    outlast even one cell. The token itself is never read."""
    if not has_pending_seat_cell(led):
        return opts
    key = seat_horizon.seat_key(opts.identity.seat_label)
    expiry, problem = seat_horizon.read_expiry(seat_horizon.seat_path(opts.seat, environ), key)
    if expiry is None:
        LOG.warning("event=seat-expiry-unread problem=%r hint=%r", problem, "the deadline is not shortened to cover the seat")
        return opts
    life = seat_horizon.cell_life(cell_bound_seconds(opts))
    horizon = math.floor(expiry - now - life)
    if horizon <= 0:
        raise Refused(
            EXIT_SEAT_HORIZON,
            f"the seat token expires in {math.floor(expiry - now)} s, and one seat cell needs more than {life} s; "
            "renew the seat or shorten the run",
        )
    if horizon >= opts.deadline:
        return opts
    LOG.warning(
        "event=deadline-shortened deadline_s=%d requested_s=%s why=%r",
        horizon, f"{opts.deadline:g}", "the seat token must outlast every seat cell admitted; renew the seat for a longer run",
    )
    return replace(opts, deadline=float(horizon))


def start_run(opts: Options, report_dir: str, environ: Dict[str, str], signals: "Signals") -> int:
    refuse_earlier_run(report_dir)
    led = plan(opts).with_identity(opts.identity)
    opts = clamp_to_seat(opts, led, environ, time.time())
    binary = snapshot_binary(opts, environ)
    run = Run(opts, led, new_run_id(), environ, signals, binary)
    ledger.write_atomic(run.path, led)
    os.mkdir(run.cells_dir, 0o700)
    return run.execute()


def main(argv: Sequence[str]) -> int:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(name)s %(message)s", stream=sys.stderr)
    environ = dict(os.environ)
    opts = parse_args(argv, environ)
    if opts.plan_only:
        return refusal_code(lambda: print_plan(opts, environ))
    try:
        report_dir = prepare_report_dir(opts.report_dir)
        opts = replace(opts, report_dir=report_dir)
        lock_fd = take_lock(report_dir)
    except Refused as refused:
        LOG.error("event=refused code=%d why=%r", refused.code, str(refused))
        return refused.code
    signals = Signals()
    signals.install()
    try:
        return refusal_code(lambda: start_run(opts, report_dir, environ, signals))
    finally:
        os.close(lock_fd)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
