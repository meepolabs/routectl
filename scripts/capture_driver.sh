#!/usr/bin/env bash
# Boot a HERMETIC routectl, let a driver client talk to it, and hand the
# resulting trace to scripts/capture_fixtures.sh in driver mode.
#
# The trace sink is `serve 2> "$RUN/trace.log"`. That redirect IS the
# capture sink: `init_tracing` writes to stderr, the driven daemon is not
# a service unit so its stderr never reaches a journal, and the rig's
# `--log` already consumes a file path. There is deliberately no new env
# var and no new subcommand for this.
#
# Usage:
#   scripts/capture_driver.sh --lane <lane> --case <case-id> \
#                             --expected-ingress <dialect> \
#                             [--connection-mode <mode>] \
#                             [--out <dir>] [--out-root <dir>] \
#                             [--work <dir>] [--timeout <seconds>] \
#                             [--keep] \
#                             -- <driver-command> [args...]
#
#   --lane             which committed lane config to boot under; reads
#                      scripts/drivers/config/<lane>.toml, with no
#                      special-casing of any kind.
#
#                      THE VARIANT CONVENTION. A lane that needs a second
#                      deployment shape of the same provider spells it
#                      `<lane>.<variant>` and commits
#                      `config/<lane>.<variant>.toml` --
#                      `anthropic-api.front-proxy` beside
#                      `anthropic-api`. The dot is not a separator this
#                      script knows about: it is part of the lane name,
#                      which is why a contributor who writes
#                      `config/<lane>-<variant>.toml` and passes the
#                      dotted name gets a usage error here instead of a
#                      silent boot against the base lane.
#
#                      The variant is a FILENAME ONLY. It is not a path
#                      segment (a fixture lands under the lane the TRACE
#                      reports, derived from `provider_kind`, so both
#                      twins land under the same `anthropic-api/`), not a
#                      `meta.json` field, and not a flag. A per-deployment
#                      value that changes the wire lives INSIDE the file,
#                      where `config_sha` already covers it -- one hash
#                      over the bytes that booted is what identifies the
#                      exact config, and a second record naming the
#                      variant could only drift from it.
#   --case             scenario id, e.g. `tools-multiturn-01`. Names the
#                      landing directory, so it must be a path-safe
#                      scenario name and must never be derived from the
#                      environment (a hostname or a real path in it is
#                      personal data the scrub gate refuses).
#   --expected-ingress which ingress dialect the driven client is expected
#                      to reach routectl on -- `anthropic`, `openai`, or
#                      `openai-responses` (the vocabulary in
#                      scripts/drivers/lib/ingress_kinds.sh). REQUIRED,
#                      with no default, and enforced against the TRACED
#                      dialect at both promotion boundaries. See "WHY THIS
#                      ONE ARRIVES ON ARGV" below.
#   --connection-mode  how the driver reaches routectl. Default
#                      `base-url`; pass `front-proxy` for a MITM run.
#                      The mode and the lane config must agree, both
#                      directions, before any daemon boots: front-proxy
#                      requires the lane config to carry a `[mitm]`
#                      block, and base-url refuses a config that carries
#                      one -- a `[mitm]` block on a base-url boot binds a
#                      listener nobody drives, on a port nobody probed.
#   --out              where the fixture lands. Default:
#                      `.routectl-driver-scratch/` at the repo root,
#                      which is gitignored. Deliberately NOT the
#                      committed driver corpus -- an exploratory rerun of
#                      a case would replace a reviewed fixture in place.
#                      Promotion into the corpus is
#                      scripts/promote_fixture.sh.
#   --out-root         the confinement root --out must live under, chosen
#                      from a CLOSED SET (the gitignored scratch root, or
#                      ROUTECTL_DRIVER_OUT_ROOT when a run sets it). It is
#                      a parameter rather than a constant because a run
#                      that mounts this repo read-only cannot land
#                      fixtures inside it, so no repo-relative constant
#                      can name the destination. It is confined rather
#                      than trusted: a root accepted from argv unchecked
#                      would leave --out compared against a path the same
#                      caller chose, which confines nothing.

#   --work             parent for the run workspace, created if absent; the
#                      run makes its own 0700 directory in it. Default: the
#                      system temp dir. On a managed-login lane the
#                      workspace holds the run's login file, with a live
#                      access token. The run removes that file as it exits,
#                      under --keep too, but a SIGKILL skips the removal: the
#                      file then stays until someone deletes it, unless its
#                      filesystem goes with the capture cell, as the cell's
#                      own /tmp does and its /scratch does not.
#   --timeout          seconds to wait for /health. Default 20.
#   --keep             keep the run workspace (trace log included) for
#                      debugging instead of removing it on exit.
#   --aws-config       an AWS shared-config file for the DAEMON alone. The
#                      daemon is started with AWS_CONFIG_FILE set to it and
#                      AWS_SHARED_CREDENTIALS_FILE set to /dev/null, so a
#                      `aws://profile/<name>` lane resolves only that file; the
#                      driven client never sees either variable. Given at
#                      most once (the capture-cell wrapper passes it).
#
# THE DRIVER CONTRACT. The command after `--` runs with cwd set to the
# run's throwaway git repo and with these variables exported:
#
#   ROUTECTL_BASE_URL                 http://127.0.0.1:<port>
#   ROUTECTL_DRIVER_PORT              <port>
#   ROUTECTL_DRIVER_RUN               the run workspace root
#   ROUTECTL_DRIVER_WORK              the throwaway git repo (also cwd)
#   HOME                              throwaway home, empty at boot
#   XDG_CONFIG_HOME                   the client's own throwaway config
#                                     root, EMPTY at boot. The daemon
#                                     runs on a separate one (lane
#                                     config, MITM CA, and the run's
#                                     login file on a managed-login
#                                     lane; see THE CELL LOGIN below)
#   ROUTECTL_FIXTURE_CASE_ID          the five driver-mode pins, so a
#   ROUTECTL_FIXTURE_CONFIG_SHA       driver can echo them into its own
#   ROUTECTL_FIXTURE_CONNECTION_MODE  logs and read them back
#   ROUTECTL_FIXTURE_WIRE_PATTERN
#   ROUTECTL_FIXTURE_EXPECTED_INGRESS
#
# In front-proxy mode only, two more:
#
#   ROUTECTL_DRIVER_PROXY_URL         http://127.0.0.1:<mitm-port>
#   ROUTECTL_DRIVER_PROXY_CA          the CA pem the client must trust
#
# And REMOVED: every upstream credential in the caller's environment
# (any name shaped like a key, token, secret or credentials file, every
# AWS_* name, and ANTHROPIC_PROFILE). The daemon already
# holds the lane's credential; a driver presents only the local-client
# placeholders, which are the one exemption.
#
# The MITM port is a SECOND probed port, distinct from the HTTP one
# (`validate_mitm_config` refuses a collision at startup), passed as
# `serve --mitm-port` so the committed config bytes -- and their sha --
# stay untouched. The CA path points into the daemon's throwaway config
# root: the daemon mints that CA itself at listener start, so no pre-mint
# step exists and no host CA is ever consumed.
#
# The wire pattern is DERIVED from the case file, never taken on argv: a
# flag would let a caller declare a pattern the case does not claim, and
# the recorded claim is the only on-disk evidence of which wire shape a
# fixture was captured for.
#
# WHY THIS ONE ARRIVES ON ARGV. `--expected-ingress` is the exception to
# the derive-rather-than-accept rule above, because nothing this script
# reads names the value:
#
#   * the lane config declares the EGRESS provider (`format`,
#     `credential`, `auth`) and says nothing about which dialect a
#     client speaks INBOUND -- a translation lane exists precisely so the
#     two differ;
#   * a case describes an INTERACTION and is deliberately
#     dialect-agnostic: the same turns and knobs are driven through
#     different clients on different dialects, which is what makes two
#     lanes' fixtures comparable at all;
#   * the DRIVER does know its client's dialect, but it runs downstream of
#     the pin export -- the rig reads the pins from this script's
#     environment, and there is no channel back up from a driver -- so a
#     driver-owned pin would arrive after the only reader needed it.
#
# So the pin is a property of the (driver, lane) PAIRING the caller
# chooses, and the caller is the only layer that holds it. It is required
# rather than defaulted: a default of `anthropic` would be silently wrong
# for exactly the non-Anthropic client this check exists to catch, which
# is the empty claim wearing a plausible value.
#
# THE CLIENT VERSION CROSSES BACK, in the other direction: a driver DOES
# hold this one, and it reaches the rig through the run workspace rather
# than through argv. A driver writes the version it read off the running
# BINARY into `<run>/client.txt`, and this script reads it back after the
# driver exits and forwards it to the rig as
# `ROUTECTL_FIXTURE_CLIENT_BINARY_VERSION`. That read has to happen here
# and not later: the run workspace is removed on exit unless `--keep`, so a
# version left in it would die with it -- which is exactly what used to
# happen, leaving `meta.client.version` (parsed from the CLIENT-CONTROLLED
# user-agent) as the only statement about the client, with nothing to check
# it against. An absent record forwards an EMPTY value; nothing invents one.
#
# The same record names the DRIVER: its `name=` line is the driver
# script's basename, forwarded as `ROUTECTL_FIXTURE_DRIVER`. With
# `ROUTECTL_FIXTURE_CONFIG_VARIANT` (the `--lane` config stem) it keys the
# landing directory, `<out>/<lane>/<case>__<driver>__<lane config stem>`,
# so two drivers or two configs that normalize to one lane land side by
# side. The rig refuses a run whose record names no driver. Beside it,
# `ROUTECTL_FIXTURE_CLIENT_CONFIG_SHA` is the sha256 of the committed
# `scripts/drivers/<name>.sh` (the script only, not lib/), or EMPTY with a
# warning when no such script exists.
#
# A driver maps ROUTECTL_BASE_URL onto whatever variable its client
# reads; this script stays client-agnostic on purpose.
#
# HERMETICITY IS THE POINT, not tidiness. A driven client runs tools and
# reads their output back into its own request bodies, so anything
# personal reachable from its cwd or its HOME lands in a fixture. Fresh
# HOME, fresh cwd, and a synthetic git identity mean there is nothing
# personal to read in the first place; the scrub gate is the proof half
# of the same story, not a substitute for it.
#
# The daemon this script starts is killed by the pid captured from its
# own `$!` and nothing else -- never by name. It is never launched under
# `setsid`, because the captured pid would then be the wrapper and the
# real daemon would outlive the run.
#
# Exit codes:
#   0  the driver ran and the rig landed the fixture, or the case's wire
#      pattern cannot appear on this dialect from this driver
#      (scripts/drivers/lib/pattern_applicability.tsv), so the rig did not
#      run and client_result.json records `rig_skipped` with `rig_rc` null.
#      "This driver" is the scripts/drivers/<name>.sh the command after
#      `--` runs (directly or behind `env NAME=VALUE ...`), and the run
#      record must name the same driver; anything else is checked
#   1  the run would have exited 0, but a file that holds a credential could
#      not be removed from the run workspace; also a step of this script that
#      failed and has no code of its own. stderr says which
#   2  usage error (unknown flag, missing lane config, no driver command,
#      a mode/config mismatch, an expected-ingress dialect outside the
#      vocabulary, or a `--out` this script refuses to write to)
#   3  the hermetic daemon never became healthy
#   4  the driver command exited non-zero
#   5  the capture rig refused the fixture (see its own message)
#   6  no free port in the search window
#   7  the rig ran clean but landed NO fixture -- the case produced no
#      completed request. Distinct from 5 on purpose: this one is
#      retryable, a refusal is a defect in what the case produced
#   8  front-proxy only: the daemon is healthy but its MITM front-proxy
#      listener never became ready -- no structured listening line for
#      the selected MITM port in the trace within the timeout, a proxy
#      startup-error line in the trace, or a CA unreadable at the path
#      this script exports. Distinct from 3 on purpose: MITM startup
#      failure is non-fatal to the daemon, so /health stays green while
#      the proxied CONNECT has nothing to hit, and an operator sent to
#      the health layer would debug the wrong thing
#   9  the daemon was still alive after SIGTERM, the grace period, SIGKILL
#      and a second bounded wait (a process stuck in uninterruptible
#      sleep keeps SIGKILL pending). Takes precedence over any other code,
#      a signal's included. The rig never runs on a trace the daemon may
#      still be writing, and the trace evidence is reported missing rather
#      than parsed
#
# PER-CELL EVIDENCE. Once the daemon is healthy, every exit path leaves
# `<out>/.cell-evidence/` beside the fixture: the daemon's /status/health and
# /status/usage snapshots (read after the driver exits, before the daemon
# stops; usage once its request total has caught up with the trace, waited
# for at most 10 s), what the trace says about fidelity, ingress dialects and upstream
# errors (read after it stops, before the workspace goes), and
# client_result.json naming the step codes, the exit code, and any artifact
# that could not be produced (usage.json among them whenever the daemon had
# to be killed or did not exit 0, since a request it dropped is in neither
# count). A run that never became healthy leaves none. A run stopped by a
# signal takes the same snapshots, after ending the client, and also leaves
# `stopped_trace.log`, the end of the daemon's trace.
# The exit codes above are unaffected by it. Layout: docs/DEVELOPMENT.md
# "Per-cell evidence". Give each cell its own `--out`: a second run into the
# same landing root replaces the first run's evidence.
#
# `ROUTECTL_BIN` overrides the daemon binary (default `routectl`). It sits
# outside the driver namespace below on purpose: it names the DAEMON, not
# anything a driver reads.
#
# THE ROUTECTL_DRIVER_* SURFACE: STABLE vs INTERNAL TUNING.
#
# This namespace is public the moment a stranger can contribute a driver,
# so every name in it is classified below and the two lists are asserted
# against the scripts by scripts/capture_driver.test.sh. A name that
# appears in a script and in neither list is a red test rather than a
# silent third category.
#
# The fixture pins are a THIRD stable list, in their own
# `ROUTECTL_FIXTURE_*` namespace, and stable for the same reason the pins
# are mandatory -- a driver echoes them and the rig refuses a run that is
# missing one, so a rename breaks both ends at once:
#   ROUTECTL_FIXTURE_CASE_ID
#   ROUTECTL_FIXTURE_CONFIG_SHA
#   ROUTECTL_FIXTURE_CONNECTION_MODE
#   ROUTECTL_FIXTURE_WIRE_PATTERN
#   ROUTECTL_FIXTURE_EXPECTED_INGRESS
#   ROUTECTL_FIXTURE_CLIENT_BINARY_VERSION
#   ROUTECTL_FIXTURE_DRIVER
#   ROUTECTL_FIXTURE_CONFIG_VARIANT
#   ROUTECTL_FIXTURE_CLIENT_CONFIG_SHA
#
# STABLE -- a contributor codes against these. Renaming one breaks a
# driver, or changes what a landed fixture MEANS, so it moves only behind
# a deprecation path:
#   ROUTECTL_DRIVER_PORT                  the run's exported contract: the
#   ROUTECTL_DRIVER_RUN                   port, the workspace roots, and
#   ROUTECTL_DRIVER_WORK                  the front-proxy carriers a
#   ROUTECTL_DRIVER_PROXY_URL             driver maps onto its client
#   ROUTECTL_DRIVER_PROXY_CA
#   ROUTECTL_DRIVER_CLAUDE_BIN            which binary a driver drives
#   ROUTECTL_DRIVER_CODEX_BIN
#   ROUTECTL_DRIVER_AGENT_BIN
#   ROUTECTL_DRIVER_AGENT_ONESHOT_FLAG    the generic-agent argv mapping:
#   ROUTECTL_DRIVER_AGENT_VERSION_FLAG    a third-party CLI is drivable
#   ROUTECTL_DRIVER_AGENT_CONTINUE_FLAG   through external-agent-cli.sh
#   ROUTECTL_DRIVER_AGENT_MODEL_FLAG      only by these names
#   ROUTECTL_DRIVER_AGENT_REASONING_FLAG
#   ROUTECTL_DRIVER_AGENT_REASONING_LEVEL
#   ROUTECTL_DRIVER_AGENT_EXTRA_ARGS
#   ROUTECTL_DRIVER_AGENT_NAME            the client name the run records
#   ROUTECTL_DRIVER_CLIENT_API_KEY        the PLACEHOLDER credential the
#   ROUTECTL_DRIVER_CLIENT_BEARER         client holds locally, which
#                                         never reaches an upstream
#   ROUTECTL_DRIVER_ANTHROPIC_API_KEY     the REAL upstream credentials,
#   ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT  (with the anthropic token's
#                                         expiry, which the cell login
#                                         needs),
#   ROUTECTL_DRIVER_OPENAI_API_KEY        under the per-provider
#   ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID     convention
#   ROUTECTL_DRIVER_OLLAMA_API_KEY
#                                         ROUTECTL_DRIVER_<PROVIDER>_API_KEY
#                                         (plus _ACCOUNT_ID where the
#                                         provider's auth surface needs
#                                         one) -- keyed on the PROVIDER,
#                                         never on the lane, and already
#                                         committed in the lane configs
#                                         and the capture-cell wrapper,
#                                         which is their one resolver.
#                                         The daemon reads them; the
#                                         driver never sees them (see
#                                         Drive below)
#   ROUTECTL_DRIVER_REQUEST_MODEL         both change the captured wire
#   ROUTECTL_DRIVER_THINKING_TOKENS       (the `model` field, the thinking
#                                         shape), so they are stable by
#                                         the same rule: a rename would
#                                         change what a corpus means
#
# INTERNAL TUNING -- these change only HOW a run executes on one box. No
# landed fixture's wire shape depends on any of them, so they may be
# renamed or dropped without notice and nothing outside this repo should
# name them:
#   ROUTECTL_DRIVER_PORT_MIN              the port search window, narrowed
#   ROUTECTL_DRIVER_PORT_MAX              so the self-test can drive the
#                                         boot path without a real daemon
#   ROUTECTL_DRIVER_TURN_SECONDS          pty pacing for the interactive
#   ROUTECTL_DRIVER_SETTLE_SECONDS        driver; matrix-wide "set once,
#   ROUTECTL_DRIVER_EXIT_SECONDS          never varied"
#   ROUTECTL_DRIVER_SUBMIT_SECONDS
#   ROUTECTL_DRIVER_EXIT_GRACE_SECONDS    how long a session may outlive
#                                         its /exit before it is ended
#   ROUTECTL_DRIVER_OUT_ROOT              the landing-root seam a run that
#                                         mounts this repo read-only needs
#   ROUTECTL_DRIVER_SESSION_ID            the print driver's resume id,
#                                         otherwise derived from the case
# --- END USAGE ---

# set -e so a failed boot step aborts instead of driving a daemon that
# is not there. set -u catches a typo'd variable before it silently
# empties a path. pipefail is off for the same reason the rig has it off:
# `... | head -1` pipelines terminate their producer on purpose.
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RIG="$ROOT/scripts/capture_fixtures.sh"
DRIVERS_DIR="$ROOT/scripts/drivers"
CONFIG_DIR="$DRIVERS_DIR/config"
CASES_DIR="$ROOT/scripts/drivers/cases"
VALIDATE_CASE="$ROOT/scripts/drivers/lib/validate_case.py"
VERIFY_PATTERN="$ROOT/scripts/drivers/lib/verify_pattern.py"

# The single owner of path confinement, shared with the rig and the
# promote script. An absent library is a hard failure, never an
# unconfined run: `--out` is caller-supplied and fixtures carry RAW
# headers (auth included, since the daemon here runs with
# ROUTECTL_TRACE_HEADERS on), so a run whose destination went unchecked
# would be a write primitive aimed at whatever the caller named.
CONFINE_LIB="$ROOT/scripts/drivers/lib/confine.sh"
if [ ! -r "$CONFINE_LIB" ]; then
  echo "capture_driver: confinement library not found at $CONFINE_LIB; refusing to run" >&2
  exit 2
fi
# shellcheck source=scripts/drivers/lib/confine.sh
. "$CONFINE_LIB"

# The single owner of the ingress-dialect vocabulary, shared with the rig
# and the promote script. Absent library is a hard failure, never an
# unvalidated `--expected-ingress`: the pin is enforced against a traced
# token downstream, so an unchecked typo would fail every capture with a
# dialect-mismatch message instead of naming the flag that was wrong.
INGRESS_KINDS_LIB="$ROOT/scripts/drivers/lib/ingress_kinds.sh"
if [ ! -r "$INGRESS_KINDS_LIB" ]; then
  echo "capture_driver: ingress vocabulary not found at $INGRESS_KINDS_LIB; refusing to run" >&2
  exit 2
fi
# shellcheck source=scripts/drivers/lib/ingress_kinds.sh
. "$INGRESS_KINDS_LIB"

# The default landing root: a gitignored scratch tree, NOT the committed
# driver corpus. A rerun of a case overwrites that case's fixture, so a
# corpus default means every exploratory run replaces a reviewed fixture
# in place; promotion into the corpus is a separate, scrub-gated step
# (scripts/promote_fixture.sh).
DEFAULT_SCRATCH="$ROOT/.routectl-driver-scratch"

# Roots a caller may widen `--out` to, as a closed set. A run that mounts
# the repo read-only cannot land fixtures inside it, so the set cannot be
# "under the repo" -- but it must not be "anywhere either", or the
# containment check below degenerates into comparing two caller-chosen
# paths. `ROUTECTL_DRIVER_OUT_ROOT` names the one env seam a mounted run
# needs; it is read here rather than accepted as a second free path so the
# allowed set stays enumerable by reading this file.
ALLOWED_OUT_ROOTS="$DEFAULT_SCRATCH${ROUTECTL_DRIVER_OUT_ROOT:+
$ROUTECTL_DRIVER_OUT_ROOT}"

# Refuse an `--out-root` outside the closed set. Exact match only: a
# PREFIX test would accept `<allowed>-evil` beside `<allowed>`, and a
# suffix-stripped compare would accept a parent. The candidate is already
# lexically absolute here, and `confine_out_under` below still walks it
# for symlink components, so this check owns membership and nothing else.
confine_out_root() {
  local _cand="$1" _allowed
  while IFS= read -r _allowed; do
    [ -n "$_allowed" ] || continue
    [ "$_cand" = "$(abspath_lexical "$_allowed")" ] && return 0
  done <<EOF
$ALLOWED_OUT_ROOTS
EOF
  echo "capture_driver: refusing --out-root '$_cand': not an allowed landing root." >&2
  echo "allowed: the gitignored scratch root, or the value of" >&2
  echo "ROUTECTL_DRIVER_OUT_ROOT when the run sets it." >&2
  echo "a root taken on trust would make the --out check compare two" >&2
  echo "caller-chosen paths, which confines nothing." >&2
  exit 2
}


# Daemon binary, overridable so the self-test can inject a stub. A real
# boot needs credentials and CI has none.
ROUTECTL_BIN="${ROUTECTL_BIN:-routectl}"

# Ephemeral-range window the run picks its port from. High and fixed so a
# driven daemon never lands on a port a conventionally-configured local
# service would be listening on; the `ss` probe below is what actually
# decides, this only bounds the search.
PORT_MIN="${ROUTECTL_DRIVER_PORT_MIN:-19000}"
PORT_MAX="${ROUTECTL_DRIVER_PORT_MAX:-19999}"
PORT_TRIES=64

LANE=""
CASE_ID=""
CONNECTION_MODE="base-url"
EXPECTED_INGRESS=""
DRIVER_OUT=""
OUT_ROOT=""
WORK_PARENT=""
HEALTH_TIMEOUT=20
KEEP=0
DAEMON_AWS_CONFIG=""

# Print the header block as usage, sentinel-delimited: a magic line range
# starts silently cutting content the moment the header grows, and the
# driver contract is exactly the part a caller needs to read.
usage() {
  sed -n '2,/^# --- END USAGE ---$/p' "$0" | sed '$d'
}

die() {
  echo "capture_driver: $1" >&2
  exit "$2"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --lane) [ $# -ge 2 ] || die "--lane requires a value" 2; LANE="$2"; shift 2 ;;
    --case) [ $# -ge 2 ] || die "--case requires a value" 2; CASE_ID="$2"; shift 2 ;;
    --connection-mode)
      [ $# -ge 2 ] || die "--connection-mode requires a value" 2
      CONNECTION_MODE="$2"; shift 2 ;;
    --expected-ingress)
      [ $# -ge 2 ] || die "--expected-ingress requires a value" 2
      EXPECTED_INGRESS="$2"; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out requires a value" 2; DRIVER_OUT="$2"; shift 2 ;;
    --out-root)
      [ $# -ge 2 ] || die "--out-root requires a value" 2
      OUT_ROOT="$2"; shift 2 ;;
    --work) [ $# -ge 2 ] || die "--work requires a value" 2; WORK_PARENT="$2"; shift 2 ;;
    --timeout) [ $# -ge 2 ] || die "--timeout requires a value" 2; HEALTH_TIMEOUT="$2"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    --aws-config)
      [ $# -ge 2 ] && [ -n "$2" ] || die "--aws-config requires a value" 2
      [ -z "$DAEMON_AWS_CONFIG" ] || die "--aws-config given twice; the daemon reads exactly one AWS config" 2
      DAEMON_AWS_CONFIG="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    --) shift; break ;;
    *) die "unknown arg: $1" 2 ;;
  esac
done

[ -n "$LANE" ] || die "--lane is required" 2
[ -n "$CASE_ID" ] || die "--case is required" 2

# Required with NO default, and validated against the closed vocabulary
# before any daemon boots. A default would be silently wrong for exactly
# the non-Anthropic client the downstream check exists to catch, and an
# out-of-vocabulary value can never equal a traced token -- so an
# unvalidated one would turn every run into a dialect-mismatch refusal
# that names the wrong fault. See "WHY THIS ONE ARRIVES ON ARGV" above.
[ -n "$EXPECTED_INGRESS" ] ||
  die "--expected-ingress is required (one of: $(ingress_kinds_list)); it is the pin the promotion gates check the traced dialect against" 2
ingress_kind_is_known "$EXPECTED_INGRESS" ||
  die "unsupported --expected-ingress '$EXPECTED_INGRESS' (one of: $(ingress_kinds_list))" 2

[ $# -ge 1 ] || die "no driver command given (pass it after \`--\`)" 2

# A RELATIVE DRIVER PATH resolves against the directory this script was
# INVOKED from, not the run workspace. The driver is exec'd with cwd set
# to the throwaway repo, and a slashed relative name is not PATH-searched,
# so without this the documented `-- scripts/drivers/<driver>.sh` form
# names a file that does not exist there and the run dies as a driver
# failure before any client starts. A bare name (no slash) is left alone:
# that one IS a PATH lookup, and anchoring it would break `-- true`-style
# commands.
case "$1" in
  /*|'') ;;
  */*)
    driver_cmd="$(abspath_lexical "$1")"
    shift
    set -- "$driver_cmd" "$@"
    ;;
esac
[ "${1#/}" = "$1" ] || [ -x "$1" ] ||
  die "driver command '$1' is not an executable file" 2

# The committed driver this run launches, read off the caller's command
# before any client runs: the command itself, or the one an `env NAME=VALUE
# ...` prefix runs. `<run>/client.txt` is written inside the client's reach,
# so only this name can decide that a pattern is not checked. Empty when
# the command is not a script in scripts/drivers/.
launched_driver_name() {
  local cmd path name
  cmd="$1"
  if [ "${cmd##*/}" = env ]; then
    shift
    while [ $# -gt 0 ]; do
      case "$1" in
        *=*) shift ;;
        *) break ;;
      esac
    done
    cmd="${1:-}"
  fi
  case "$cmd" in */*) ;; *) return 0 ;; esac
  path="$(abspath_lexical "$cmd")"
  name="${path#"$DRIVERS_DIR"/}"
  case "$name" in
    "$path"|*/*|.*|'') return 0 ;;
    *.sh) name="${name%.sh}" ;;
    *) return 0 ;;
  esac
  [ -f "$path" ] || return 0
  printf '%s\n' "$name"
}
LAUNCHED_DRIVER="$(launched_driver_name "$@")"

# An inverted window makes `RANDOM % (MAX - MIN + 1)` a modulo by a
# non-positive number, which yields a candidate OUTSIDE the window -- so
# the caller gets a port it did not ask for instead of an error.
[ "$PORT_MAX" -ge "$PORT_MIN" ] ||
  die "port window $PORT_MIN-$PORT_MAX is inverted" 2

LANE_CONFIG="$CONFIG_DIR/$LANE.toml"
[ -r "$LANE_CONFIG" ] || die "no committed config for lane '$LANE' at $LANE_CONFIG" 2

# MODE/CONFIG COHERENCE, both directions, before any daemon boots. Each
# committed config means exactly one mode: front-proxy without `[mitm]`
# has no listener for the client's CONNECT, and base-url WITH `[mitm]`
# binds a listener nobody drives on the config's placeholder port --
# which this script never probed, so it can collide with anything. The
# match is anchored to the table header alone; the twin configs are
# hand-reviewed TOML where `[mitm]` starts its own line.
lane_has_mitm=0
grep -q '^\[mitm\]$' "$LANE_CONFIG" && lane_has_mitm=1
case "$CONNECTION_MODE" in
  front-proxy)
    [ "$lane_has_mitm" = 1 ] ||
      die "connection mode front-proxy requires a [mitm] block in $LANE_CONFIG, which has none" 2
    ;;
  base-url)
    [ "$lane_has_mitm" = 0 ] ||
      die "connection mode base-url refuses $LANE_CONFIG: it carries a [mitm] block, so it is a front-proxy lane" 2
    ;;
  *)
    die "unsupported --connection-mode '$CONNECTION_MODE' (base-url or front-proxy)" 2
    ;;
esac

# THE CELL LOGIN. A lane config whose credential is the managed login
# `oauth://anthropic` (the anthropic-api twins) boots against a one-entry
# routectl login file this script writes into the DAEMON's throwaway
# config root (never the driven client's) before the daemon starts: the
# access token and its expiry, both forwarded by NAME (the capture-cell
# wrapper resolves them on the host), and an EMPTY refresh token, so
# nothing in the run can rotate or sign out the seat the token came from.
# Both values are checked here, before any daemon boots, and an absent or
# malformed one refuses the run by name. The file is written owner-only
# (0600), never logged, never on argv, and removed by `cleanup` with the
# workspace (even under --keep). That removal runs from the exit trap,
# which SIGKILL skips. Inside the capture cell that costs nothing in the
# default workspace: it is on the cell's /tmp tmpfs, which is discarded with
# the cell (the capture-cell wrapper's THE CELL LOGIN). With `--work` on the
# cell's host mount (/scratch), and in any run of this script directly on a
# host, a SIGKILLed run leaves the 0600 file in its workspace until someone
# deletes it.
CELL_LOGIN_TOKEN_VAR="ROUTECTL_DRIVER_ANTHROPIC_API_KEY"
CELL_LOGIN_EXPIRY_VAR="ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT"
CELL_LOGIN_SEAT="anthropic"
# Twelve digits reach past the year 33000; anything longer is not an
# expiry.
CELL_LOGIN_EXPIRY_MAX_DIGITS=12
lane_uses_cell_login=0
grep -Eq '^credential[[:space:]]*=[[:space:]]*"oauth://anthropic"[[:space:]]*$' "$LANE_CONFIG" &&
  lane_uses_cell_login=1
if [ "$lane_uses_cell_login" = 1 ]; then
  [ -n "${ROUTECTL_DRIVER_ANTHROPIC_API_KEY:-}" ] ||
    die "lane '$LANE' runs on the managed anthropic login, and \$$CELL_LOGIN_TOKEN_VAR is unset or empty; there is no access token to write into the run's login file" 2
  cell_login_expiry="${ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT:-}"
  case "$cell_login_expiry" in
    ""|0*|*[!0123456789]*) cell_login_expiry="" ;;
  esac
  [ -n "$cell_login_expiry" ] && [ "${#cell_login_expiry}" -le "$CELL_LOGIN_EXPIRY_MAX_DIGITS" ] ||
    die "lane '$LANE' runs on the managed anthropic login, and \$$CELL_LOGIN_EXPIRY_VAR is missing or not a unix time in seconds; the run's login file needs the token's real expiry" 2
  unset cell_login_expiry
fi

# The sha is of the COMMITTED lane config, not of the copy the run boots
# from. The two differ only by the port the run selected, and hashing the
# patched copy would give every run a unique sha -- which would make
# `meta.config_sha` unable to tell a config change from a fresh run, the
# one question it exists to answer. (This build passes the port on the
# serve command line instead of patching, so the bytes happen to match
# today; hashing the committed file keeps that true if that ever changes.)
CONFIG_SHA="$(sha256sum "$LANE_CONFIG" | cut -d' ' -f1)"

# The wire pattern the fixture will CLAIM, read out of the case file the
# drivers read. Same shape as the lane-config check above: fail closed,
# before any daemon boots, because a run that cannot name its pattern
# would land a fixture whose claim is empty -- and an empty claim is
# worse than none, since nothing downstream can tell it from a pattern
# nobody recorded. `validate_case.py` validates the field against its
# closed set on the way out, so a value that arrives here is a member of
# that set; the exit status is what proves it arrived.
CASE_FILE="$CASES_DIR/$CASE_ID.json"
[ -r "$CASE_FILE" ] || die "no case file for '$CASE_ID' at $CASE_FILE" 2
WIRE_PATTERN="$(python3 "$VALIDATE_CASE" --field wire_pattern "$CASE_FILE")" ||
  die "case '$CASE_ID' declares no valid wire_pattern (see $CASE_FILE)" 2
[ -n "$WIRE_PATTERN" ] ||
  die "case '$CASE_ID' declares an empty wire_pattern (see $CASE_FILE)" 2

# ---------------------------------------------------------------------
# Landing root
# ---------------------------------------------------------------------

# `--out` is CALLER-SUPPLIED, so this script owns a confinement check of
# its own -- it does not inherit one from the rig. It hands the rig
# `--allow-unsafe-out` below (the driver landing root is not the rig's
# `captured/` tree, so the rig's own check would refuse every driver run),
# which means the rig performs NO containment on this path. Without the
# check here the runner would be an unconfined write primitive that lands
# raw fixture headers -- auth included, since the daemon boots with
# ROUTECTL_TRACE_HEADERS -- wherever the caller pointed it.
#
# `--out-root` WIDENS the allowed root, which is why it is itself confined
# to ALLOWED_OUT_ROOTS rather than taken on trust. A root accepted from
# argv unchecked would reduce the containment below to "the path is under
# a path the same caller also chose", which is no containment at all --
# `--out /anywhere/x --out-root /anywhere` would pass. The promote script
# looks similar but is not: the caller-supplied root there governs only
# what it READS, while its write destination is confined to a constant.
#
# Both paths resolve LEXICALLY first and are quoted at every use:
# `$(...)` strips trailing newlines, so an unquoted substitution used as a
# path can word-split into arguments a later command would act on.
[ -n "$DRIVER_OUT" ] || DRIVER_OUT="$DEFAULT_SCRATCH"
[ -n "$OUT_ROOT" ] || OUT_ROOT="$DEFAULT_SCRATCH"
DRIVER_OUT="$(abspath_lexical "$DRIVER_OUT")"
OUT_ROOT="$(abspath_lexical "$OUT_ROOT")"
confine_out_root "$OUT_ROOT"
confine_out_under "$DRIVER_OUT" "$OUT_ROOT"

# Per-cell evidence lands beside the fixture, under the same confined root,
# and is checked by the same walk so a symlinked evidence dir is refused
# rather than followed. A previous run's evidence is removed BEFORE boot:
# a run that dies early must not leave an older run's snapshot looking like
# its own. The directory itself is created only once the daemon is healthy,
# so a run that never got that far lands no evidence at all.
EVIDENCE_DIR="$DRIVER_OUT/.cell-evidence"
confine_out_under "$EVIDENCE_DIR" "$OUT_ROOT"
{ rm -rf "$EVIDENCE_DIR" 2>/dev/null && [ ! -e "$EVIDENCE_DIR" ] && [ ! -L "$EVIDENCE_DIR" ]; } ||
  die "could not remove the previous evidence at $EVIDENCE_DIR" 2
CELL_EVIDENCE="$ROOT/scripts/drivers/lib/cell_evidence.py"
[ -r "$CELL_EVIDENCE" ] || die "cell evidence writer not found at $CELL_EVIDENCE" 2
KEPT_TRACE="$ROOT/scripts/drivers/lib/kept_trace.py"
[ -r "$KEPT_TRACE" ] || die "stopped-run trace writer not found at $KEPT_TRACE" 2
CASE_TURNS="$(python3 "$VALIDATE_CASE" --turns "$CASE_FILE" | wc -l | tr -d ' ')"


# ---------------------------------------------------------------------
# Run workspace
# ---------------------------------------------------------------------

if [ -n "$WORK_PARENT" ]; then
  mkdir -p "$WORK_PARENT"
  RUN="$(mktemp -d "$WORK_PARENT/routectl-driver.XXXXXX")"
else
  RUN="$(mktemp -d)"
fi

# `client-home`, not `home`: the driven client reads $HOME back into its
# request bodies (its memory-dir path lands in the system prompt), and a
# segment literally named `home` makes that echoed path match the scrub
# gate's `/home/<name>` deny class mid-string. The gate is deliberately
# over-approximate; the runner's job is to keep the string out of the
# fixture, not to carve an exception through the gate.
RUN_HOME="$RUN/client-home"
# Two config roots. The daemon's holds what it reads and writes (the lane
# config, the MITM CA it mints, and on a managed-login lane the login
# file); the driven client's is a separate one, empty at boot, so none of
# that sits in the client's own config tree.
DAEMON_XDG="$RUN/daemon-xdg"
CLIENT_XDG="$RUN/client-xdg"
CELL_LOGIN="$DAEMON_XDG/routectl/credentials.json"
RUN_WORK="$RUN/work"
TRACE="$RUN/trace.log"

# The run record `driver_record_client` writes: the client name, the
# version READ OFF THE BINARY, and the case and mode pins. A REPLICA of
# `DRIVER_CLIENT_RECORD` in scripts/drivers/lib/common.sh, because the
# runner does not source the driver library; the drivers self-test asserts
# the two spellings agree.
#
# It lives inside the run workspace, which `cleanup` removes unless
# `--keep`, so the binary-side version has to be read back out of it
# BEFORE the capture step -- otherwise the read dies with the workspace and
# `meta.client.version` is left as the client's own user-agent claim with
# nothing to check it against.
CLIENT_RECORD="$RUN/client.txt"

DAEMON_PID=""

# Evidence state the cleanup trap reports. Empty rc = that step never ran.
EVIDENCE_ACTIVE=0
DRIVER_RC=""
RIG_RC=""
RIG_SKIPPED=""
HEALTH_SNAPSHOT="not fetched"
USAGE_SNAPSHOT="not fetched"

# The daemon's own view of the cell, read while it is still up and before
# any exit -- a failed driver is exactly the cell whose health rows matter.
# Each fetch is bounded in time and size and lands through a temp file, so a
# hung or oversized endpoint costs at most the cap and never leaves a
# partial snapshot. A failure is recorded (client_result.json names the
# missing file) and never fatal. Serving /status/health is also what makes
# the daemon emit the fidelity line the cleanup trap extracts.
SNAPSHOT_MAX_BYTES=8388608
SNAPSHOT_FETCH_SECONDS=10
fetch_snapshot() {
  local path="$1" dest="$EVIDENCE_DIR/$2" tmp code curl_rc=0
  tmp="$EVIDENCE_DIR/.$2.tmp"
  code="$(curl -sS -m "$SNAPSHOT_FETCH_SECONDS" --max-filesize "$SNAPSHOT_MAX_BYTES" -o "$tmp" \
    -w '%{http_code}' "$BASE_URL$path" 2>/dev/null)" || curl_rc=$?
  # A transfer curl aborted (time or size cap) can still report 200 and
  # leave a partial body, so its own status gates before the HTTP code.
  if [ "$curl_rc" != 0 ]; then
    rm -f "$tmp"
    printf 'curl exit %s\n' "$curl_rc"
  elif [ "$code" != 200 ] || [ ! -s "$tmp" ]; then
    rm -f "$tmp"
    printf 'http %s\n' "$code"
  elif mv "$tmp" "$dest"; then
    printf 'ok\n'
  else
    rm -f "$tmp"
    printf 'write failed\n'
  fi
}

# The daemon writes a request's `request finished` trace line before it
# queues the request's usage row, and its usage writer persists that row
# later, so a snapshot taken at once can miss the cell's last requests.
# Wait (bounded) until the usage total equals the trace's count. A miss is
# only a warning here: finalize compares the complete trace with the
# snapshot after the daemon stops and names usage.json missing if they
# still differ.
USAGE_SETTLE_CAP_SECONDS=10
take_snapshots() {
  HEALTH_SNAPSHOT="$(fetch_snapshot /status/health health.json)" ||
    HEALTH_SNAPSHOT="fetch failed"
  timeout --kill-after=5s "$((USAGE_SETTLE_CAP_SECONDS + 5))s" \
    python3 "$CELL_EVIDENCE" settle --trace "$TRACE" --url "$BASE_URL" \
    --cap-seconds "$USAGE_SETTLE_CAP_SECONDS" ||
    echo "capture_driver: WARN the usage snapshot is taken unsettled" >&2
  USAGE_SNAPSHOT="$(fetch_snapshot '/status/usage?window=all' usage.json)" ||
    USAGE_SNAPSHOT="fetch failed"
}

# A run stopped by a signal. The driven client can ignore SIGTERM, so every
# process group still descended from it gets SIGTERM, a short grace, then
# SIGKILL (a driver can put its client in a session of its own). A process
# that detached itself is not found; in a cell it ends with the cell. Only
# then are the snapshots taken, because the daemon finishes the client's open
# requests once their connections close. The caps are shorter than on the normal
# path: with the daemon stop, the evidence write and the kept trace they
# must all fit the grace the caller allows before SIGKILL
# (test_run.py in scripts/wire_watch/tests adds them up).
CLIENT_PID=""
CLIENT_STOP_GRACE_POLLS=20
STOP_SNAPSHOT_FETCH_SECONDS=5
STOP_USAGE_SETTLE_CAP_SECONDS=5
STOP_EVIDENCE_WRITE_SECONDS=45
client_groups() {
  ps -eo pid=,ppid=,pgid= | awk -v root="$CLIENT_PID" -v self="$$" '
    { parent[$1] = $2; group[$1] = $3 }
    END {
      for (pid in parent) {
        up = pid
        for (n = 0; n < 64 && up != root && (up in parent); n++) up = parent[up]
        if (up == root && group[pid] != group[self]) seen[group[pid]] = 1
      }
      for (g in seen) print g
    }'
}
signal_client() {
  local group
  # The pid itself too: a client still short of its setsid leads no group.
  kill "-$1" "$CLIENT_PID" 2>/dev/null || true
  for group in $2; do
    kill "-$1" -- "-$group" 2>/dev/null || true
  done
}
stop_client() {
  [ -n "$CLIENT_PID" ] || return 0
  local i=0 groups
  # Its own group is named outright, so a failed listing still ends that.
  groups="$CLIENT_PID $(client_groups)" || groups="$CLIENT_PID"
  signal_client TERM "$groups"
  while [ "$i" -lt "$CLIENT_STOP_GRACE_POLLS" ] && kill -0 "$CLIENT_PID" 2>/dev/null; do
    sleep 0.1
    i=$((i + 1))
  done
  signal_client KILL "$groups"
  CLIENT_PID=""
}
snapshot_stopped_run() {
  [ "$EVIDENCE_ACTIVE" = 1 ] && [ "$USAGE_SNAPSHOT" = "not fetched" ] || return 0
  [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null || return 0
  SNAPSHOT_FETCH_SECONDS="$STOP_SNAPSHOT_FETCH_SECONDS"
  USAGE_SETTLE_CAP_SECONDS="$STOP_USAGE_SETTLE_CAP_SECONDS"
  take_snapshots
}

# Keep a stopped run's trace beside its evidence: what the client was
# waiting on is in the trace and nowhere else.
TRACE_KEEP_SECONDS=10
TRACE_KEEP_KILL_AFTER_SECONDS=2
keep_stopped_trace() {
  [ "$EVIDENCE_ACTIVE" = 1 ] || return 0
  timeout --kill-after="${TRACE_KEEP_KILL_AFTER_SECONDS}s" "${TRACE_KEEP_SECONDS}s" \
    python3 "$KEPT_TRACE" --dir "$EVIDENCE_DIR" --trace "$TRACE" \
    --aws-config "$DAEMON_AWS_CONFIG" ||
    echo "capture_driver: could not keep the stopped run's trace" >&2
}

# Write the trace-derived evidence and the client result. Runs from the
# cleanup trap, after the daemon is stopped (so the trace is complete) and
# before the workspace removal (which takes the trace with it). A failure
# here is reported and never changes the run's exit code: evidence is a
# record of the run, not a gate on it.
#
# The writer inherits cleanup's ignored INT/TERM, so timeout's own SIGTERM
# cannot end it; --kill-after escalates to SIGKILL, which can.
EVIDENCE_WRITE_SECONDS=60
EVIDENCE_KILL_AFTER_SECONDS=5
finalize_evidence() {
  local rc="$1"
  [ "$EVIDENCE_ACTIVE" = 1 ] || return 0
  local -a live=()
  [ "$DAEMON_UNSTOPPABLE" = 0 ] || live=(--trace-live)
  timeout --kill-after="${EVIDENCE_KILL_AFTER_SECONDS}s" "${EVIDENCE_WRITE_SECONDS}s" \
    python3 "$CELL_EVIDENCE" finalize "${live[@]+"${live[@]}"}" \
    --daemon-stop "$DAEMON_STOP" \
    --dir "$EVIDENCE_DIR" --trace "$TRACE" \
    --snapshot "health=$HEALTH_SNAPSHOT" --snapshot "usage=$USAGE_SNAPSHOT" \
    --exit "$rc" --driver-rc "$DRIVER_RC" --rig-rc "$RIG_RC" --rig-skipped "$RIG_SKIPPED" \
    --lane "$LANE" --case "$CASE_ID" --expected-ingress "$EXPECTED_INGRESS" \
    --connection-mode "$CONNECTION_MODE" --turns "$CASE_TURNS" ||
    echo "capture_driver: could not write the cell evidence under $EVIDENCE_DIR" >&2
}

# Stop ONLY the pid this run captured: SIGTERM, then SIGKILL once the
# grace period runs out, then a second bounded wait for the SIGKILL to
# land. Bounded on every path, because a daemon stuck in shutdown would
# otherwise hold the run (and its port) indefinitely. `wait` runs only
# once the pid is observed gone: on a process in uninterruptible sleep the
# SIGKILL stays pending and `wait` would block forever. Returns non-zero,
# with DAEMON_UNSTOPPABLE set, when the daemon is still alive at the end.
#
# DAEMON_STOP records how the stop ended, for finalize: `clean` only when
# SIGTERM alone ended the daemon and it exited 0. A daemon killed, or one
# that exited non-zero, can have ended with a request still open, which
# then has neither a `request finished` line nor a usage row, so finalize
# names usage.json missing rather than read the counts as settled.
#
# The SIGTERM grace stays below the daemon's own 20 s drain deadline: past
# that deadline the daemon abandons its open requests and still exits 0,
# which would read here as a clean stop.
DAEMON_STOP_GRACE_POLLS=40
DAEMON_KILL_GRACE_POLLS=40
DAEMON_UNSTOPPABLE=0
DAEMON_STOP=""
daemon_gone_within() {
  local i=0
  while [ "$i" -lt "$1" ] && kill -0 "$DAEMON_PID" 2>/dev/null; do
    sleep 0.1
    i=$((i + 1))
  done
  ! kill -0 "$DAEMON_PID" 2>/dev/null
}
stop_daemon() {
  [ -n "$DAEMON_PID" ] || return 0
  local killed=0 status=0
  kill "$DAEMON_PID" 2>/dev/null || true
  if ! daemon_gone_within "$DAEMON_STOP_GRACE_POLLS"; then
    echo "capture_driver: daemon pid $DAEMON_PID ignored SIGTERM; sending SIGKILL" >&2
    kill -9 "$DAEMON_PID" 2>/dev/null || true
    killed=1
    if ! daemon_gone_within "$DAEMON_KILL_GRACE_POLLS"; then
      echo "capture_driver: daemon pid $DAEMON_PID survived SIGKILL; its trace is not read" >&2
      DAEMON_UNSTOPPABLE=1
      DAEMON_STOP="daemon survived SIGKILL"
      DAEMON_PID=""
      return 1
    fi
  fi
  wait "$DAEMON_PID" 2>/dev/null || status=$?
  if [ "$killed" = 1 ]; then
    DAEMON_STOP="daemon killed after the stop grace"
  elif [ "$status" != 0 ]; then
    DAEMON_STOP="daemon exited $status"
  else
    DAEMON_STOP="clean"
  fi
  DAEMON_PID=""
}

# Stop the daemon, then take the workspace down. Registered before the
# daemon starts so every exit path -- a failed health poll, a driver
# crash, a SIGINT from the terminal -- runs it; an aborted run that leaked
# a daemon would hold its port and its hermetic state directory for the
# rest of the session.
#
# A signal arrives with $? holding the interrupted command's status, which
# can be 0, so a signal entry passes its own conventional code (128 + the
# signal number) instead. Bash runs a trap handler inside a running one, so
# a second signal would re-enter cleanup and replace the first status: the
# signal traps ignore INT, TERM and HUP before calling it, cleanup does the
# same as its first trap change on the EXIT path, and a re-entry that still
# got through returns at once. Every step it runs is time-bounded, so ignoring
# signals cannot wedge the runner.
#
# No failed step ends it early, a message that cannot be written to stderr
# included: that is what `set +e` and the ignored PIPE are for. The exit code is
# the run's own, with two exceptions: 9 for a daemon that is still alive, and 1
# in place of 0 when a file that holds a credential could not be removed.
CLEANUP_STARTED=0
cleanup() {
  local rc=$?
  set +e
  trap '' INT TERM HUP PIPE
  [ "$CLEANUP_STARTED" = 0 ] || return 0
  CLEANUP_STARTED=1
  [ $# -eq 0 ] || rc="$1"
  trap - EXIT
  if [ $# -gt 0 ]; then
    EVIDENCE_WRITE_SECONDS="$STOP_EVIDENCE_WRITE_SECONDS"
    stop_client
    snapshot_stopped_run
  fi
  # Survival overrides whatever status brought the run here: a daemon still
  # holding its port and writing its trace is the fault the caller must see.
  stop_daemon || rc=9
  finalize_evidence "$rc"
  [ $# -eq 0 ] || keep_stopped_trace
  # The login file holds a live access token, so it never outlives the run,
  # not even in a workspace kept for debugging. SIGKILL skips this trap;
  # see THE CELL LOGIN for where that leaves the file. The same goes for
  # the environment listings of a run stopped while it made them.
  rm -f "$CELL_LOGIN" "$RUN"/env-dump.* "$RUN"/env-names.* || [ "$rc" != 0 ] || rc=1
  if [ "$KEEP" = 1 ]; then
    echo "capture_driver: run workspace kept at $RUN" >&2
  else
    rm -rf "$RUN"
  fi
  exit "$rc"
}
trap cleanup EXIT
trap "trap '' INT TERM HUP; cleanup 130" INT
trap "trap '' INT TERM HUP; cleanup 143" TERM
trap "trap '' INT TERM HUP; cleanup 129" HUP

mkdir -p "$RUN_HOME" "$RUN_WORK" "$CLIENT_XDG" "$DAEMON_XDG/routectl"

# The config path the daemon resolves is
# `$XDG_CONFIG_HOME/routectl/config.toml` -- the `routectl/` SUBDIR is
# part of it, and an XDG root without it boots against the caller's real
# config instead of the lane's.
cp "$LANE_CONFIG" "$DAEMON_XDG/routectl/config.toml"

# The values come from this process's environment, never from argv, and
# the file is created 0600 and exclusive, so no other mode ever exists on
# disk. The format is routectl's own login file (schema 1, one record).
write_cell_login() {
  python3 -I -c '
import json, os, sys, time
path, seat = sys.argv[1], sys.argv[2]
record = {
    "access_token": os.environ["ROUTECTL_DRIVER_ANTHROPIC_API_KEY"],
    "refresh_token": "",
    "token_type": "Bearer",
    "expires_at_unix": int(os.environ["ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT"]),
    "scopes": [],
    "account": {},
    "obtained_at_unix": int(time.time()),
}
body = json.dumps({"schema_version": 1, "providers": {seat: record}})
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as handle:
    handle.write(body)
' "$CELL_LOGIN" "$CELL_LOGIN_SEAT"
}
if [ "$lane_uses_cell_login" = 1 ]; then
  write_cell_login 2>/dev/null ||
    die "could not write the run's login file under the throwaway config root" 2
fi

# A synthetic git identity, in a throwaway repo, under a throwaway HOME:
# a client that shells out to `git` sees this and nothing else. The values
# are obviously fake by design -- `.invalid` is reserved and can never
# resolve.
#
# The init itself runs under the throwaway HOME too. Otherwise `git init`
# reads the CALLER's global config, and an `include` directive or a
# templatedir in it would seed the throwaway repo with the caller's own
# settings -- the one thing this repo exists not to have.
(
  cd "$RUN_WORK"
  export HOME="$RUN_HOME"
  export XDG_CONFIG_HOME="$CLIENT_XDG"
  git init -q -b main .
  git config user.name "Fixture Driver"
  git config user.email "driver@fixtures.invalid"
  git config commit.gpgsign false
)

# ---------------------------------------------------------------------
# Port selection
# ---------------------------------------------------------------------

# True when something is already listening on the candidate port. `ss`
# reports the local address as `<addr>:<port>` in its fourth column, so
# the match is anchored on the trailing `:<port>` to keep 19001 from
# matching 190010.
port_in_use() {
  ss -ltn 2>/dev/null | awk -v p=":$1" 'NR > 1 && index($4, p) == length($4) - length(p) + 1 { found = 1 } END { exit !found }'
}

# Pick a port AFTER probing, never by assumption. A fixed "probably free"
# port collides with a previous run's daemon or with another checkout's,
# and a bind failure on an occupied port is the worst outcome: the other
# listener keeps answering /health, so the run proceeds against someone
# else's daemon.
pick_port() {
  local i=0 candidate
  while [ "$i" -lt "$PORT_TRIES" ]; do
    candidate=$((PORT_MIN + RANDOM % (PORT_MAX - PORT_MIN + 1)))
    if ! port_in_use "$candidate"; then
      printf '%s\n' "$candidate"
      return 0
    fi
    i=$((i + 1))
  done
  return 1
}

PORT="$(pick_port)" || die "no free port found in $PORT_MIN-$PORT_MAX after $PORT_TRIES tries" 6
BASE_URL="http://127.0.0.1:$PORT"

# front-proxy needs a SECOND port for the MITM listener, drawn through
# the same probe and additionally rejecting equality with the first:
# `validate_mitm_config` refuses a listen_port that collides with the
# HTTP port, so handing it a collision would turn a random draw into a
# startup failure. Exhausting the window stays the same exit code as the
# first draw -- it is the same scarcity.
MITM_PORT=""
PROXY_URL=""
PROXY_CA=""
if [ "$CONNECTION_MODE" = "front-proxy" ]; then
  pick_distinct_port() {
    local i=0 candidate
    while [ "$i" -lt "$PORT_TRIES" ]; do
      candidate="$(pick_port)" || return 1
      if [ "$candidate" != "$PORT" ]; then
        printf '%s\n' "$candidate"
        return 0
      fi
      i=$((i + 1))
    done
    return 1
  }
  MITM_PORT="$(pick_distinct_port)" ||
    die "no free MITM port distinct from $PORT found in $PORT_MIN-$PORT_MAX after $PORT_TRIES tries" 6
  [ "$MITM_PORT" != "$PORT" ] ||
    die "internal error: MITM port draw returned the HTTP port $PORT" 6
  PROXY_URL="http://127.0.0.1:$MITM_PORT"
  # The daemon mints this CA itself at listener start, under its own
  # fresh config root -- there is no pre-mint step and no host CA is ever
  # consumed. The `current` segment is the generation symlink the cert
  # store swaps atomically on re-mint. The client reaches it through this
  # path alone, never through its own config root.
  PROXY_CA="$DAEMON_XDG/routectl/mitm-certs/current/mitm-ca-cert.pem"
fi

# ---------------------------------------------------------------------
# Boot
# ---------------------------------------------------------------------

# The trace knobs the rig needs: body traces at TRACE on the log_safe
# target, header tracing on, and a body cap large enough that a real
# multi-turn body is not truncated mid-escape (the replay loader refuses
# a cap-truncated body).
#
# Every attempt is wire-checked, not the 1-in-100 sample a production
# daemon uses: a driven run is a few dozen attempts per cell, so the
# default rate would leave most of them unchecked and a wire loss would
# surface only by luck. Set here for every lane rather than in a lane
# config (routectl has no config key for it), and assigned rather than
# inherited so a caller's own value cannot lower the rate.
#
# Both ports arrive on the command line rather than as a rewrite of the
# copied config: the committed bytes stay the identity the sha names, and
# there is one less file mutation between the hash and the boot.
serve_args=(serve --host 127.0.0.1 --port "$PORT")
if [ -n "$MITM_PORT" ]; then
  serve_args+=(--mitm-port "$MITM_PORT")
fi
# NO_COLOR is unset because the evidence extractors anchor on the styled
# event target: styling is the only boundary a span value (the client's
# model name) cannot forge, since the sink escapes ESC inside field text.
# The AWS variables are set inside this subshell only, so the daemon is the
# one process that holds them; the driver below starts from this script's
# own environment, which never carries them.
(
  cd "$RUN_WORK"
  unset NO_COLOR
  if [ -n "$DAEMON_AWS_CONFIG" ]; then
    export AWS_CONFIG_FILE="$DAEMON_AWS_CONFIG"
    export AWS_SHARED_CREDENTIALS_FILE=/dev/null
  fi
  HOME="$RUN_HOME" \
  XDG_CONFIG_HOME="$DAEMON_XDG" \
  ROUTECTL_LOG="routectl=info,routectl_core::log_safe=trace" \
  ROUTECTL_TRACE_HEADERS=1 \
  ROUTECTL_TRACE_BODY_BYTES=2097152 \
  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 \
    exec "$ROUTECTL_BIN" "${serve_args[@]}"
) 2> "$TRACE" &
DAEMON_PID=$!

# /health is a PRECONDITION, and "something answers" is not the
# condition: an occupied port leaves a stale listener answering while our
# own process is already dead. Both halves are required on every poll --
# the pid this run captured is alive AND the endpoint answers.
health_ok() {
  kill -0 "$DAEMON_PID" 2>/dev/null || return 1
  curl -fsS -m 2 "$BASE_URL/health" >/dev/null 2>&1
}

deadline_polls=$((HEALTH_TIMEOUT * 4))
healthy=0
i=0
while [ "$i" -lt "$deadline_polls" ]; do
  if health_ok; then
    healthy=1
    break
  fi
  sleep 0.25
  i=$((i + 1))
done

if [ "$healthy" = 0 ]; then
  echo "capture_driver: hermetic daemon on port $PORT never became healthy within ${HEALTH_TIMEOUT}s" >&2
  echo "--- tail of $TRACE ---" >&2
  tail -n 20 "$TRACE" >&2 || true
  exit 3
fi

mkdir -p "$EVIDENCE_DIR"
EVIDENCE_ACTIVE=1

# ---------------------------------------------------------------------
# MITM readiness (front-proxy only)
# ---------------------------------------------------------------------

# /health proves the DAEMON, not the proxy: MITM startup failure is
# non-fatal in serve.rs (the daemon logs and keeps serving), so a healthy
# daemon can carry a dead front-proxy listener -- and the driven client's
# proxied CONNECT would hit nothing, surfacing as a client error nobody
# can attribute. The gate is the structured listening line for the
# SELECTED MITM port in the trace plus a readable CA at the path this run
# exports; a startup-error line in the trace is already a terminal
# verdict, so it fails immediately instead of waiting out the deadline.
#
# Both matches anchor on the emitter and the event, never on a phrase a
# request body could contain, and the trace lines carry ANSI escapes --
# stripped here before any anchored match, because the escapes sit inside
# the `addr=` field the port anchor reads.
if [ "$CONNECTION_MODE" = "front-proxy" ]; then
  MITM_EMITTER="routectl_cli::server::serve"
  mitm_trace() {
    sed 's/\x1b\[[0-9;]*m//g' "$TRACE" 2>/dev/null || true
  }
  mitm_listening() {
    mitm_trace | grep -Eq \
      "${MITM_EMITTER}.*MITM front-proxy listening.*addr=127\.0\.0\.1:${MITM_PORT}([^0-9]|$)"
  }
  mitm_startup_error() {
    mitm_trace | grep -Eq "${MITM_EMITTER}.*MITM proxy failed to start"
  }
  mitm_fail() {
    echo "capture_driver: $1" >&2
    echo "--- tail of $TRACE ---" >&2
    tail -n 20 "$TRACE" >&2 || true
    exit 8
  }

  mitm_ready=0
  i=0
  while [ "$i" -lt "$deadline_polls" ]; do
    if mitm_startup_error; then
      mitm_fail "MITM front-proxy listener failed to start (startup error in the trace); the daemon is healthy on port $PORT, the proxy layer on port $MITM_PORT is down"
    fi
    if mitm_listening; then
      mitm_ready=1
      break
    fi
    sleep 0.25
    i=$((i + 1))
  done
  if [ "$mitm_ready" = 0 ]; then
    mitm_fail "MITM front-proxy listener on port $MITM_PORT never became ready within ${HEALTH_TIMEOUT}s; the daemon is healthy, the proxy layer is not"
  fi
  [ -r "$PROXY_CA" ] ||
    mitm_fail "MITM front-proxy CA is not readable at $PROXY_CA; the listener is up but a client cannot trust it"
fi

# ---------------------------------------------------------------------
# Drive
# ---------------------------------------------------------------------

# UPSTREAM CREDENTIALS ARE STRIPPED FROM THE DRIVEN CLIENT'S ENVIRONMENT.
# The daemon resolved its lane's credential at boot from its own
# environment; the client talks only to that daemon and holds a
# placeholder. The clients read provider keys natively (claude, codex, pi
# and hermes each pick up names such as ANTHROPIC_API_KEY, OPENAI_API_KEY,
# CODEX_API_KEY, GEMINI_API_KEY, OLLAMA_API_KEY and the AWS_* Bedrock
# family), so a real key left in the client's environment would be put on
# the hermetic daemon's wire and into a fixture. Keeping it out of that
# environment is the property this strip enforces.
#
# It is NOT an isolation boundary against a client that deliberately
# looks. This script (PID 1 in a capture cell) and the daemon run under
# the same uid in the same capture cell as the client, so their
# /proc/<pid>/environ still holds every forwarded upstream credential,
# including the seat access token on anthropic and openai cells, and a
# shell tool in the driven agent can read it. The same holds for the
# daemon's login file on a managed-login lane: it sits in the daemon's
# config root, not in the client's (which is a separate, empty root), so
# a client looking through its own config tree does not come across it,
# but the client shares the uid and can still open it by absolute path
# under ROUTECTL_DRIVER_RUN. That is accepted: a cell
# runs fixed project prompts, with the access the operator's own client
# already has. Stronger isolation would need a separate uid for the
# client, or key delivery that never enters a process environment.
#
# Matched by NAME SHAPE rather than listed, because the clients' own lists
# are long and grow every release: any environment name ending in a
# credential suffix (`_KEY` and `_KEYS` among them), or carrying a
# token/secret/credentials component, is removed. The two local-client
# placeholders are the only exemption -- they are what a driver presents to
# the local daemon. A plural `_TOKENS` is a budget knob, not a credential,
# and is deliberately not a suffix here.
# ANTHROPIC_PROFILE selects a stored credential without matching any
# suffix, so it is named outright. A forwarded token's expiry
# (`ROUTECTL_DRIVER_<PROVIDER>_EXPIRES_AT`) is not a secret, but it belongs
# to the daemon's login file alone, so it goes with its token. Every AWS_* name is removed: the AWS SDKs
# the clients embed read profile, config-file and region selectors under
# that prefix (AWS_PROFILE, AWS_DEFAULT_PROFILE, AWS_CONFIG_FILE, ...), and
# a client talking only to the local daemon needs none of them.
is_upstream_credential_name() {
  case "$1" in
    ROUTECTL_DRIVER_CLIENT_API_KEY|ROUTECTL_DRIVER_CLIENT_BEARER) return 1 ;;
    AWS_*|ANTHROPIC_PROFILE) return 0 ;;
    API_KEY|TOKEN|*_KEY|*_KEYS|*_ACCOUNT_ID|*_ACCESS_KEY_ID) return 0 ;;
    ROUTECTL_DRIVER_*_EXPIRES_AT) return 0 ;;
    *_TOKEN|*_TOKEN_*|*_SECRET|*_SECRET_*|*_BEARER|*_PASSWORD|*_PASSPHRASE) return 0 ;;
    *CREDENTIALS*) return 0 ;;
  esac
  return 1
}

# Enumerated from `env -0`, not `compgen -e`: bash hides an inherited name
# it cannot represent as a variable (one carrying `-` or `.`) yet still
# passes it to every child, so a shell-side `unset` cannot reach it. The
# removal is therefore `env -u` at exec time, which works on any name. A
# failed enumeration stops the driver rather than running it unstripped. The
# dump holds the credentials, so it is made in the workspace, where cleanup
# removes it even under --keep, and is gone before the client starts.
upstream_credential_unset_args() {
  local entry name dump
  dump="$(mktemp "$RUN/env-dump.XXXXXX")" || return 1
  if ! env -0 >"$dump"; then
    rm -f "$dump"
    return 1
  fi
  while IFS= read -r -d '' entry; do
    name="${entry%%=*}"
    if is_upstream_credential_name "$name"; then
      printf '%s\0' "$name"
    fi
  done <"$dump"
  rm -f "$dump"
}

# The client runs in the background, in a session of its own, and the runner
# waits for it: bash holds a trap back until a FOREGROUND command ends, so a
# client that hangs would hold back the cleanup until the runner is killed.
# Its own process group is what lets stop_client end the client's children
# and leave the daemon up for the snapshots. A background subshell ignores
# INT and QUIT, so both are set back first.
driver_rc=0
(
  trap - INT QUIT
  credential_unsets=()
  unset_list="$(mktemp "$RUN/env-names.XXXXXX")" || die "could not enumerate the driver environment; refusing to drive with upstream credentials in reach" 4
  upstream_credential_unset_args >"$unset_list" ||
    { rm -f "$unset_list"; die "could not enumerate the driver environment; refusing to drive with upstream credentials in reach" 4; }
  while IFS= read -r -d '' name; do
    credential_unsets+=(-u "$name")
  done <"$unset_list"
  rm -f "$unset_list"
  cd "$RUN_WORK"
  # The proxy carriers exist only in front-proxy mode: a base-url driver
  # that saw them could route through a listener this run never started,
  # and the drivers' own mode check treats their presence as intent. The
  # unset side matters as much as the export side -- the runner forwards
  # the caller's environment, so an inherited carrier would survive a
  # base-url run without it.
  if [ "$CONNECTION_MODE" = "front-proxy" ]; then
    export ROUTECTL_DRIVER_PROXY_URL="$PROXY_URL"
    export ROUTECTL_DRIVER_PROXY_CA="$PROXY_CA"
  else
    unset ROUTECTL_DRIVER_PROXY_URL ROUTECTL_DRIVER_PROXY_CA
  fi
  HOME="$RUN_HOME" \
  XDG_CONFIG_HOME="$CLIENT_XDG" \
  ROUTECTL_BASE_URL="$BASE_URL" \
  ROUTECTL_DRIVER_PORT="$PORT" \
  ROUTECTL_DRIVER_RUN="$RUN" \
  ROUTECTL_DRIVER_WORK="$RUN_WORK" \
  ROUTECTL_FIXTURE_CASE_ID="$CASE_ID" \
  ROUTECTL_FIXTURE_CONFIG_SHA="$CONFIG_SHA" \
  ROUTECTL_FIXTURE_CONNECTION_MODE="$CONNECTION_MODE" \
  ROUTECTL_FIXTURE_WIRE_PATTERN="$WIRE_PATTERN" \
  ROUTECTL_FIXTURE_EXPECTED_INGRESS="$EXPECTED_INGRESS" \
    exec setsid env ${credential_unsets[@]+"${credential_unsets[@]}"} -- "$@"
) >"$RUN/driver.log" 2>&1 </dev/null &
CLIENT_PID=$!
wait "$CLIENT_PID" || driver_rc=$?
CLIENT_PID=""
DRIVER_RC="$driver_rc"

# ---------------------------------------------------------------------
# Snapshots
# ---------------------------------------------------------------------

take_snapshots

if [ "$driver_rc" != 0 ]; then
  echo "capture_driver: driver command exited $driver_rc" >&2
  echo "--- tail of driver output ---" >&2
  tail -n 20 "$RUN/driver.log" >&2 || true
  exit 4
fi

# ---------------------------------------------------------------------
# Capture
# ---------------------------------------------------------------------

# The client version the driver read OFF THE BINARY, recovered from the run
# record before `cleanup` removes the workspace. Empty when the driver
# wrote no record or recorded no version: the pin is forwarded as absent
# rather than substituted, because a value invented here would be a third
# statement about the client that no read produced.
#
# `head -1` bounds the read to one line; the record is written one
# `key=value` per line by the driver library.
CLIENT_BINARY_VERSION=""
DRIVER_NAME=""
if [ -r "$CLIENT_RECORD" ]; then
  CLIENT_BINARY_VERSION="$(sed -n 's/^version=//p' "$CLIENT_RECORD" | head -1)"
  DRIVER_NAME="$(sed -n 's/^name=//p' "$CLIENT_RECORD" | head -1)"
fi
[ -n "$DRIVER_NAME" ] ||
  echo "capture_driver: WARN the driver recorded no client name in $CLIENT_RECORD; the rig will refuse the fixture" >&2

# The driver script's own bytes, hashed from the committed tree rather than
# from the command that ran: the name is what keys the fixture, so the
# hash has to describe the script that name means. A name with a path
# separator or a leading dot names no committed script and is not
# resolved; the rig refuses it as a landing token anyway.
CLIENT_CONFIG_SHA=""
DRIVER_SCRIPT="$DRIVERS_DIR/$DRIVER_NAME.sh"
case "$DRIVER_NAME" in
  ''|*/*|.*) ;;
  *)
    if [ -f "$DRIVER_SCRIPT" ] && [ -r "$DRIVER_SCRIPT" ]; then
      CLIENT_CONFIG_SHA="$(sha256sum "$DRIVER_SCRIPT" | cut -d' ' -f1)"
    fi
    ;;
esac
if [ -n "$DRIVER_NAME" ] && [ -z "$CLIENT_CONFIG_SHA" ]; then
  echo "capture_driver: WARN no committed driver script for client name '$DRIVER_NAME' at $DRIVER_SCRIPT; recording an empty client_config_sha" >&2
fi

# Stop the daemon BEFORE the rig reads the trace: a still-running daemon
# can append mid-read, and the shutdown path is also where the last
# response's trace lines are flushed.
stop_daemon || exit 9

# `--force`: the run's trace is a fresh file, so the rig's resume marker
# (which lives in the landing root, across runs) would otherwise skip a
# rerun of the same case whose timestamps predate the marker -- and a
# rerun landing no fixture is exactly the drift signal this whole path
# exists to produce.
#
# `--allow-unsafe-out`: the rig confines a caller-supplied `--out` to its
# OWN `captured/` tree, and every driver landing root is outside it, so
# the rig's check would refuse every driver run. The flag lifts the rig's
# check only -- it does not lift this script's, which ran above against
# `--out-root` before any daemon booted. Deleting that check would make
# this line an unconfined write.
# A pattern the case claims that this cell's dialect, or this driver's
# client, can never put on the wire is not checked at all: the rig would
# refuse every such capture and the refusal would say nothing about the
# client. The cell records why and exits as if the rig had landed
# nothing to refuse; its outcome still comes from the daemon's evidence.
# Every pair the table does not list goes through the rig as before, and
# so does a run whose trace shows any dialect but the expected one (or
# none): the rig's refusal of a client on the wrong dialect is not a
# pattern check and is never skipped.
applies_rc=0
if [ -z "$LAUNCHED_DRIVER" ]; then
  :
elif [ "$DRIVER_NAME" != "$LAUNCHED_DRIVER" ]; then
  echo "capture_driver: WARN the run record names driver '$DRIVER_NAME' but the run launched '$LAUNCHED_DRIVER'; the wire pattern is checked" >&2
else
  not_applicable="$(python3 "$VERIFY_PATTERN" --applies "$WIRE_PATTERN" "$EXPECTED_INGRESS" "$LAUNCHED_DRIVER")" ||
    applies_rc=$?
  case "$applies_rc" in
    0|4) ;;
    *) die "cannot read the pattern applicability table (verify_pattern.py --applies exited $applies_rc)" 1 ;;
  esac
fi
# Bounded: an unread trace leaves the list empty, which never matches, so
# the rig runs.
traced_dialects=""
TRACED_DIALECTS_SECONDS=20
if [ "$applies_rc" = 4 ]; then
  traced_dialects="$(timeout --kill-after=5s "${TRACED_DIALECTS_SECONDS}s" \
    python3 "$CELL_EVIDENCE" extract-lines ingress "$TRACE" | sort -u)" || traced_dialects=""
fi
if [ "$applies_rc" = 4 ] && [ "$traced_dialects" = "$EXPECTED_INGRESS" ]; then
  RIG_SKIPPED="pattern-not-applicable:$WIRE_PATTERN/$EXPECTED_INGRESS/$LAUNCHED_DRIVER"
  echo "capture_driver: case '$CASE_ID' claims '$WIRE_PATTERN', which driver '$LAUNCHED_DRIVER' on dialect '$EXPECTED_INGRESS' cannot show ($not_applicable); the capture rig did not run and no fixture landed" >&2
  exit 0
fi

# In the background and waited for, like the client: a signal ends it at
# once instead of waiting for it.
rig_rc=0
ROUTECTL_FIXTURE_CASE_ID="$CASE_ID" \
ROUTECTL_FIXTURE_CONFIG_SHA="$CONFIG_SHA" \
ROUTECTL_FIXTURE_CONNECTION_MODE="$CONNECTION_MODE" \
ROUTECTL_FIXTURE_WIRE_PATTERN="$WIRE_PATTERN" \
ROUTECTL_FIXTURE_EXPECTED_INGRESS="$EXPECTED_INGRESS" \
ROUTECTL_FIXTURE_CLIENT_BINARY_VERSION="$CLIENT_BINARY_VERSION" \
ROUTECTL_FIXTURE_DRIVER="$DRIVER_NAME" \
ROUTECTL_FIXTURE_CONFIG_VARIANT="$LANE" \
ROUTECTL_FIXTURE_CLIENT_CONFIG_SHA="$CLIENT_CONFIG_SHA" \
  setsid bash "$RIG" --driver-mode --force \
    --log "$TRACE" \
    --out "$DRIVER_OUT" \
    --allow-unsafe-out </dev/null &
CLIENT_PID=$!
wait "$CLIENT_PID" || rig_rc=$?
CLIENT_PID=""
RIG_RC="$rig_rc"

# The mapping is explicit rather than a blanket non-zero -> 5, because the
# rig distinguishes a REFUSAL (exit 1: it produced a fixture and rejected
# it -- never retry) from a ZERO LANDING (exit 3: the case produced no
# completed request -- retryable). Collapsing them here would make the
# rig's distinction unobservable to any caller of this script.
if [ "$rig_rc" = 3 ]; then
  echo "capture_driver: case '$CASE_ID' on lane '$LANE' landed no fixture (see the rig's message)" >&2
  exit 7
fi
if [ "$rig_rc" != 0 ]; then
  echo "capture_driver: capture rig refused the fixture for case '$CASE_ID' on lane '$LANE'" >&2
  exit 5
fi

echo "capture_driver: lane=$LANE case=$CASE_ID port=$PORT${MITM_PORT:+ mitm_port=$MITM_PORT} config_sha=$CONFIG_SHA driver=$DRIVER_NAME client_config_sha=$CLIENT_CONFIG_SHA expected_ingress=$EXPECTED_INGRESS out=$DRIVER_OUT"
