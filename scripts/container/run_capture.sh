#!/usr/bin/env bash
# Run ONE capture inside the capture-cell image.
#
# This is a CALLER of scripts/capture_driver.sh, never a mode of it. The
# directory boundary is the design: nothing here is reachable from the
# runner or the rig, so neither of those scripts can grow a
# container-conditional branch, and the host capture path stays the
# supported one.
#
# Everything after `--` is handed to capture_driver.sh VERBATIM inside the
# container, and the container's exit code comes back out of this script
# unchanged -- so the runner's 0/2/3/4/5/6/7/8/9 contract is what a caller
# reads, exactly as it would from a host run.
#
# Usage:
#   run_capture.sh --scratch <host-dir> [--image <tag>] \
#                  [--name <container-name>] [--provider <name>]... \
#                  [--max-seconds <n>] [--tmp-size <size>] \
#                  [--aws-profile <name> --aws-config <file> \
#                   --aws-credential-file <file>] \
#                  -- <capture_driver.sh args...>
#
#   e.g.
#   run_capture.sh --scratch /var/tmp/routectl-cell -- \
#     --lane anthropic-api --case plain-turn-01 \
#     -- /workspace/scripts/drivers/claude-code-print.sh
#
#   The repo mounts at /workspace in the cell, which is also the
#   container's working directory. The runner anchors a relative driver
#   path to the directory it was invoked from before it cds into the run's
#   throwaway repo, so the absolute form and `scripts/drivers/...` name the
#   same file.
#
#   --scratch   Host directory the fixture lands in. REQUIRED, and
#               deliberately so: a fixture carries RAW headers, and a
#               default would create a credential-bearing destination
#               under the operator's home without anyone choosing it.
#               Must be OUTSIDE this repo, because the repo is mounted
#               read-only and a landing path inside it could not be
#               written. It is the ONLY writable host mount.
#   --image     Image tag to run. Default `routectl-capture:default`,
#               which is what scripts/container/build.sh writes with no
#               --version. Never a bare `:latest`.
#   --name      Name for the container, so the caller can `docker kill`
#               or `docker rm -f` exactly this cell (an orphan left by a
#               timeout). Must be `routectl-cell-` followed by 1-63
#               characters from [a-z0-9_.-], the first of them [a-z0-9];
#               anything else is a usage error (exit 2). The fixed prefix
#               is what makes the name non-hex: `docker kill X` and
#               `docker rm -f X` try X as a container id
#               PREFIX after the exact id and name lookups, so a hex-only
#               name could resolve to some other container. Omitted, docker
#               picks a name and nothing else changes.
#   --max-seconds
#               Wall-clock bound on the whole cell, in seconds: a positive
#               integer, default 3600. The container's command is
#               `timeout --foreground --kill-after=120s <n> bash
#               capture_driver.sh ...`, so the runner gets SIGTERM at <n>
#               seconds and SIGKILL 120 seconds later. The 120 seconds
#               cover the runner's own cleanup (client stop, snapshots,
#               daemon stop, evidence write, kept trace). timeout is
#               PID 1, so the bound holds even when whatever launched this
#               script has died. A caller that runs its own timeout sets
#               this above it, so its own stop fires first.
#   --tmp-size  Size cap of the in-cell /tmp tmpfs, default 1g: digits
#               (no leading zero) and one of k, m or g, nothing else, so
#               no mount option can ride along. A ceiling, not a
#               reservation. The runner's whole workspace (trace, client
#               HOME, work dir) lives under /tmp unless its `--work` names
#               another place, so this caps a run's bulk writes.
#   --provider  A provider whose upstream credential this run needs.
#               Repeatable; default `anthropic`. Named from routectl's own
#               provider vocabulary (`anthropic`, `openai`, `gemini`,
#               `bedrock`, `ollama`, `deepseek`, `opencode`, `nvidia`,
#               `openrouter`) and
#               NEVER from a lane name -- see THE CREDENTIAL CONVENTION
#               below. The lane config decides which variables it actually
#               resolves; this flag decides which ones cross the boundary,
#               and an unresolvable one is refused here rather than after
#               a daemon boots.
#   --aws-profile, --aws-config, --aws-credential-file
#               The `bedrock` provider's credential: an AWS shared-config
#               profile whose credential_process is `/bin/cat <file>`. All
#               three are required with `--provider bedrock` and refused
#               without it. See THE AWS PROFILE below.
#
# WHAT CROSSES THE BOUNDARY, and nothing else:
#
#   this repo          -> /workspace                    READ-ONLY
#   the host binary    -> /usr/local/lib/routectl/bin   READ-ONLY
#   --scratch          -> /scratch                      writable
#   (no host path)     -> /tmp     tmpfs, capped at --tmp-size, writable,
#                                  exec (the drivers run scripts they
#                                  write under the run workspace)
#   the image's own root filesystem is READ-ONLY (`--read-only`): with
#   /scratch and /tmp the only writable paths, nothing a driven client
#   writes elsewhere (its HOME, /var/tmp) can grow outside the caps.
#   per --provider     -> ROUTECTL_DRIVER_<PROVIDER>_API_KEY (by NAME)
#                         plus ROUTECTL_DRIVER_<PROVIDER>_ACCOUNT_ID for a
#                         provider whose egress requires an account id,
#                         and ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT (the
#                         access token's expiry, unix seconds) for
#                         anthropic -- see THE CELL LOGIN below
#   with --provider bedrock only:
#     a generated one-profile config -> /etc/routectl-aws/config      READ-ONLY
#     the credential_process file    -> /etc/routectl-aws/credential  READ-ONLY
#
# A forwarded credential is stripped from the driven client's own
# environment by capture_driver.sh, but PID 1 (timeout), the runner and the
# daemon share the client's uid, so /proc/<pid>/environ inside the cell still
# holds it. That residual is accepted; see capture_driver.sh "Drive".
#
# THE READ-ONLY REPO IS LOAD-BEARING, not tidiness. A driven agent runs
# with file tools and permission prompts disabled; a writable repo mount
# would let the thing under capture edit tracked source, and a capture is
# evidence only if the tree that produced it did not move under it.
#
# NO HOST ENVIRONMENT IS FORWARDED except the credential variables named
# above. That is a property, not an omission: an inherited
# ANTHROPIC_BASE_URL is how a capture once ended up recording a daemon
# nobody meant to capture, and a container that starts from an empty
# environment cannot inherit one.
#
# THE CREDENTIAL CONVENTION -- read this before writing a lane config.
#
# The name is keyed on the PROVIDER, never on the lane:
#
#   ROUTECTL_DRIVER_<PROVIDER>_API_KEY
#
# with <PROVIDER> the upper-cased form of a name in routectl's own
# provider vocabulary (`anthropic`, `openai`, `gemini`, `ollama`,
# `deepseek`, `opencode`, `nvidia`, `openrouter`; `bedrock` authenticates
# by AWS profile instead). Both openai kinds
# -- `openai-responses` and `openai-compat` -- share the ONE `openai`
# name, because routectl's own conventional-env-var table gives them one
# variable; a lane is not a provider, so `openai-responses.toml` and
# `openai-compat.toml` both resolve `ROUTECTL_DRIVER_OPENAI_API_KEY`. A
# per-lane spelling would multiply the names a contributor has to know by
# the number of lanes and make two lanes on one credential look like two
# credentials.
#
# DO NOT CONFUSE THESE WITH THE CLIENT PLACEHOLDERS. They are one letter
# apart in intent and the confusion is the expensive one:
#
#   ROUTECTL_DRIVER_CLIENT_API_KEY / ROUTECTL_DRIVER_CLIENT_BEARER
#       PLACEHOLDERS. What the driven CLIENT presents to the LOCAL
#       daemon, which never reaches an upstream. Defaulted to obviously
#       fake values in scripts/drivers/lib/common.sh, and correctly so.
#   ROUTECTL_DRIVER_<PROVIDER>_API_KEY
#       The REAL upstream credential routectl injects on egress. A lane
#       config names it as `credential = "env://..."`, except anthropic,
#       whose token reaches the daemon through the cell login (THE CELL
#       LOGIN below). Never defaulted, never placeheld: an absent one
#       refuses the run.
#
# A provider whose egress needs more than a bearer gets ONE additional
# variable per extra field, same keying:
#
#   ROUTECTL_DRIVER_<PROVIDER>_ACCOUNT_ID
#
# Today exactly one provider needs it. `openai-responses` on the ChatGPT
# Codex `base_url` requires the seat's ChatGPT account id
# (`validate_openai_responses_account_id` in the factory refuses a static
# bearer without one, and `resolve_responses_account_id` derives it from
# the seat only for an `oauth://` ref -- which a driven run does not use,
# because the token arrives already extracted as `env://`). So a codex
# lane config pairs `credential = "env://ROUTECTL_DRIVER_OPENAI_API_KEY"`
# with `account_id_ref = "env://ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID"`.
#
# HOW A PROVIDER'S CREDENTIAL IS OBTAINED depends on whether it is an
# OAuth provider on this box, and the wrapper decides that per provider
# rather than by rule:
#
#   a seat entry exists       -> extracted HERE, on the host, from the
#                                seat file (see THE SEAT FILE below)
#   no seat entry, env var set-> passed straight through from the host
#                                environment (the gemini shape: gemini is
#                                not an OAuth provider, so its credential
#                                is an API key the operator exports;
#                                ollama, deepseek, opencode, nvidia and
#                                openrouter take the same path, e.g.
#                                ROUTECTL_DRIVER_OLLAMA_API_KEY)
#   bedrock                   -> neither: an AWS profile (THE AWS PROFILE)
#   neither                   -> REFUSED BY NAME, exit 20. Never
#                                forwarded empty: an empty credential
#                                resolves to an upstream 401, which the
#                                runner reports as a retryable exit 7 --
#                                indistinguishable from a case that
#                                produced no request at all.
#
# THE SEAT FILE IS NOT MOUNTED and no copy of it exists inside the
# container; the one login file a cell holds is the cell login (below),
# written inside the cell from forwarded values. A seat-backed credential
# is extracted HERE, on the host, and passed as an environment variable.
# Read-only mounting the seat was
# measured to make a token refresh UN-RECORDABLE rather than impossible --
# the refresh POST rotates the token upstream first and only then fails to
# persist -- so the exact harm the read-only mount existed to prevent is
# reachable through it. A plain env read has no refresh path at all, which
# keeps the seat out of reach of anything the cell runs: no refresh token
# ever crosses the boundary, so nothing inside the cell can rotate the
# seat's grant or sign it out.
#
# THE CELL LOGIN. The anthropic lane configs name the managed login
# `oauth://anthropic`, because routectl presents the Claude Code identity
# only for a managed login. So inside the cell, before the daemon starts,
# capture_driver.sh writes exactly ONE file: a one-entry routectl login
# file at `$XDG_CONFIG_HOME/routectl/credentials.json` under the DAEMON's
# throwaway config root (in the cell's /tmp tmpfs; the driven client runs
# on a separate, empty config root), mode 0600, seat key `anthropic`,
# holding the forwarded access token, its expiry and an EMPTY refresh
# token. The runner removes it with the run workspace when it exits. That
# removal is an exit trap, which a SIGKILL skips. In the default workspace
# the file still dies with the cell, because /tmp is a tmpfs and the
# container runs with --rm. A runner `--work` under /scratch has no such
# backstop: that workspace is on the host, under --scratch, and a SIGKILLed
# run leaves the file there, in its 0700 mktemp directory, until someone
# deletes it. (So does a SIGKILLed capture_driver.sh run directly on a
# host.) The file holds no refresh token and no other seat.
#
# The expiry crosses as ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT and comes
# from the SAME source as the token: the seat record's `expires_at_unix`
# for a seat token (read in the same single read of the seat as the
# token, so a refresh rewriting the seat between two reads cannot mix
# records), the host environment for an env token, never one from each.
# It must be a real one, so a missing or malformed expiry is refused
# (exit 20) by name. And because routectl refreshes a managed login
# inside its last 300 seconds (on a request, or from the daemon's
# background seat refresh), a token that expires before the cell's whole
# possible life -- a 60 s start margin, the wall-clock bound
# (--max-seconds), the 120 s kill-after grace -- plus those 300 seconds is
# refused with its own exit 21: no refresh can fall due inside a cell.
# Renew the seat on the host and rerun. An upstream 401 inside a cell still makes routectl try a
# refresh; with an empty refresh token that attempt is refused by the
# token endpoint, cannot rotate or sign out the seat, and the request
# fails like any other auth failure.
#
# Every credential is passed to `docker run` BY NAME (`-e VAR`, no
# `=value`), so no value ever appears in an argument vector --
# /proc/<pid>/cmdline is world readable and a value on a command line is
# readable by every account on the box. The wrapper writes none to a file
# (the cell login above is written inside the cell) and none is ever
# logged. The account id is handled identically: it is not a bearer, but
# it identifies an account and belongs in no log either.
#
# WHAT THIS REFUSES, each with its own exit code, before docker is
# consulted at all -- so a refusal reads identically on a box with no
# docker:
#
#   10  `--network host` / `--network=host` in the caller's argv
#   11  `--net host` / `--net=host`
#   12  `--privileged`
#   13  `--pid host` / `--pid=host`
#   14  any caller-added mount flag (-v / --volume / --mount / --tmpfs /
#       --volumes-from)
#   15  the host routectl binary is missing or not executable
#   16  the scratch root is inside this repo
#   17  docker is not installed or not on PATH
#   18  the image is not present locally
#   19  the seat file is unreadable
#   20  an asked-for provider has neither a seat entry nor its env var,
#       or (bedrock) its AWS profile inputs are absent or refused, or
#       (anthropic) the token's expiry is missing or malformed
#   21  (anthropic) the token expires too soon to outlast this cell:
#       renew the seat on the host (THE CELL LOGIN)
#
# The first four exist because each one individually dissolves the
# isolation the cell is for, and a shared exit code would let a caller who
# reads only the number confuse them. They are refused by NAME rather than
# by a passthrough-to-docker allowlist because there is no docker
# passthrough here at all: the container's shape is decided in this file
# and nowhere else.
#
# The mount refusal is deliberately an OVER-APPROXIMATION: the tokens are
# refused anywhere in the caller's argv, including inside the driver
# command. A driver that genuinely needs a `-v` of its own spells it
# differently; that cost is smaller than a mount flag reaching docker
# because it sat after the driver separator.
#
# Exit codes 0-9 are the runner's, propagated verbatim. 2 doubles as
# this script's own usage error, which is the same class of fault; a bad
# --max-seconds or --tmp-size is one, refused before docker is consulted.
#
# Two more come from the wall-clock bound (--max-seconds), as the image's
# `timeout` (uutils coreutils) reports them:
#
#   124  the bound fired and the runner exited within the 120 s grace
#   137  the runner was still alive 120 s after the bound and was killed
#
# uutils `timeout` also exits 9 when the runner itself dies of SIGKILL,
# which reads the same as the runner's own 9 (a daemon that survived
# SIGKILL). The two are not told apart here.
#
# THE AWS PROFILE. The bedrock lane configs authenticate with
# `credential = "aws://profile/routectl-cell"`: a fixed
# placeholder, so no operator's profile name is committed and the config
# bytes (and their sha) are the same for everyone. On the host, this
# script parses the whole of --aws-config (scripts/container/aws_profile.py,
# strict, fails closed), takes only the --aws-profile section, and writes a
# config holding just `[profile routectl-cell]`, its credential_process
# rewritten to `/bin/cat /etc/routectl-aws/credential`, and its region if
# set. That file and the credential file are each mounted read-only; the
# operator's config, any other profile, any shared-credentials file and
# the rest of the operator's AWS directory never cross. Only the
# `/bin/cat <absolute path>` credential_process shape is accepted, and
# --aws-credential-file must name the same file it reads. The generated
# config is staged in a 0700 directory BESIDE --scratch (never inside it,
# so neither the cell nor the evidence reader sees it) and removed on
# exit; it holds no secret. capture_driver.sh then points the DAEMON
# alone at it (AWS_CONFIG_FILE, with AWS_SHARED_CREDENTIALS_FILE at
# /dev/null); the driven client's environment carries no AWS_* name.
# The credential file is readable inside the cell by the client's uid,
# the same accepted residual as a forwarded key in /proc/<pid>/environ.
# Any problem with these inputs is refused with exit 20, by profile name
# and problem only; no value or line of either file is printed.
#
# `ROUTECTL_BIN` selects the host binary to mount (default
# `target/release/routectl`). `ROUTECTL_CAPTURE_CELL_SEAT` selects the
# seat file to read (default `$XDG_CONFIG_HOME/routectl/credentials.json`,
# falling back to `$HOME/.config/...` -- the same resolution order the
# daemon itself uses). Both exist so the self-test can exercise this
# script end to end without a real credential and without a real daemon.
#
# `ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL` reads the anthropic credential
# from the labelled seat `anthropic#<label>` instead of the default
# `anthropic` one. The label is one or more of [A-Za-z0-9._-]; a set value
# outside that, empty included, is a usage error (exit 2). A labelled seat
# with no usable token is exit 20: the default seat is never read in its
# place. It applies to anthropic only; openai keeps its `codex` seat.
# --- END USAGE ---

set -eu

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"

# The one owner of path resolution in this repo, shared with the runner,
# the rig and the promote script. Sourced rather than reimplemented: the
# resolution pair there encodes three separately-discovered subtleties
# (collapse after resolution, dangling symlinks past `cd -P`,
# per-component symlink checks before resolution), and the scratch-root
# check below is a containment question of exactly that kind.
CONFINE_LIB="$REPO_ROOT/scripts/drivers/lib/confine.sh"
if [ ! -r "$CONFINE_LIB" ]; then
    echo "run_capture: confinement library not found at $CONFINE_LIB; refusing to run" >&2
    exit 2
fi
# shellcheck source=scripts/drivers/lib/confine.sh
. "$CONFINE_LIB"

# In-container paths. Fixed rather than derived: the runner resolves its
# lane configs, its cases and its confinement root from its own location,
# so the mount point is part of this script's contract with the image and
# a caller has no business choosing it.
CELL_REPO=/workspace
CELL_SCRATCH=/scratch
CELL_BIN_DIR=/usr/local/lib/routectl/bin
CELL_BIN="$CELL_BIN_DIR/routectl"
CELL_AWS_DIR=/etc/routectl-aws
CELL_AWS_CONFIG="$CELL_AWS_DIR/config"
CELL_AWS_CREDENTIAL="$CELL_AWS_DIR/credential"
# The profile name every bedrock lane config references. Welded to the lane
# configs by scripts/wire_watch/tests/test_matrix.py.
CELL_AWS_PROFILE="routectl-cell"
AWS_PROFILE_LIB="$HERE/aws_profile.py"

DEFAULT_IMAGE="routectl-capture:default"
DEFAULT_MAX_SECONDS=3600
DEFAULT_TMP_SIZE="1g"
# Covers the runner's cleanup trap after SIGTERM. Its steps are bounded at
# 117 s together, the command a signal has to wait out included (test_run.py
# adds up capture_driver.sh's own numbers).
KILL_AFTER_SECONDS=120
# The near-expiry refusal: a usable token that cannot outlast this cell.
# Its own code, apart from 20, because the fix is "renew the seat", not
# "supply a credential", and a caller acts on the number.
EXIT_SEAT_EXPIRING=21

# The provider vocabulary, and the ONLY place a credential variable name is
# spelled. Three tables rather than one because they answer three different
# questions, and a provider can be in one without being in another:
#
#   KNOWN_PROVIDERS     which names --provider accepts. A typo must be a
#                       usage error, not a silent "no credential found":
#                       the latter reads as a missing seat and sends the
#                       operator looking in the wrong place.
#   SEAT_KEY_FOR_*      the seat-file key a provider's credential lives
#                       under, when it has one. The seat is keyed by OAUTH
#                       ID, which is not always the provider name -- the
#                       openai-responses credential is stored under
#                       `codex`. A provider absent here is not an OAuth
#                       provider and takes the env-passthrough path.
#   ACCOUNT_ID_PROVIDERS  which providers additionally need an account id.
#   EXPIRY_PROVIDERS    which providers additionally need the token's
#                       expiry (their lane runs on the cell login).
#
DEFAULT_PROVIDERS="anthropic"
KNOWN_PROVIDERS="anthropic openai gemini bedrock ollama deepseek opencode nvidia openrouter"
ACCOUNT_ID_PROVIDERS="openai"
EXPIRY_PROVIDERS="anthropic"
AWS_PROFILE_PROVIDERS="bedrock"

# `case` rather than an associative array: this script runs under `set -eu`
# in whatever bash the image and the host agree on, and a function reads
# the same on bash 3.
seat_key_for() {
    case "$1" in
        anthropic) printf 'anthropic%s' "${ANTHROPIC_SEAT_LABEL:+#$ANTHROPIC_SEAT_LABEL}" ;;
        openai)    printf 'codex' ;;
        *)         return 1 ;;
    esac
}

# A labelled seat's key is `<seat-key>#<label>`, the form routectl's own
# credential store writes. Explicit character lists rather than ranges: a
# bracket range is collated per locale.
SEAT_LABEL_VAR="ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL"
SEAT_LABEL_CHARS="ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-"

valid_seat_label() {
    case "$1" in
        ""|*[!$SEAT_LABEL_CHARS]*) return 1 ;;
    esac
}

# The upper-cased provider name the variables are keyed on. `tr` rather
# than `${1^^}` for the same portability reason.
provider_slug() {
    printf '%s' "$1" | tr '[:lower:]-' '[:upper:]_'
}

api_key_var_for() {
    printf 'ROUTECTL_DRIVER_%s_API_KEY' "$(provider_slug "$1")"
}

account_id_var_for() {
    printf 'ROUTECTL_DRIVER_%s_ACCOUNT_ID' "$(provider_slug "$1")"
}

expires_at_var_for() {
    printf 'ROUTECTL_DRIVER_%s_EXPIRES_AT' "$(provider_slug "$1")"
}

needs_expiry() {
    case " $EXPIRY_PROVIDERS " in
        *" $1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

needs_account_id() {
    case " $ACCOUNT_ID_PROVIDERS " in
        *" $1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

uses_aws_profile() {
    case " $AWS_PROFILE_PROVIDERS " in
        *" $1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

# The container name grammar, spelled as explicit character lists rather
# than ranges: a bracket range is collated per locale, and a name this
# accepts must be one docker accepts ([a-zA-Z0-9][a-zA-Z0-9_.-]+) and can
# never read as a hex id prefix.
CELL_NAME_PREFIX="routectl-cell-"
CELL_NAME_SUFFIX_MAX=63
CELL_NAME_FIRST_CHARS="abcdefghijklmnopqrstuvwxyz0123456789"
CELL_NAME_CHARS="${CELL_NAME_FIRST_CHARS}_.-"

valid_cell_name() {
    local suffix
    case "$1" in
        "$CELL_NAME_PREFIX"?*) suffix="${1#"$CELL_NAME_PREFIX"}" ;;
        *) return 1 ;;
    esac
    [ "${#suffix}" -le "$CELL_NAME_SUFFIX_MAX" ] || return 1
    case "${suffix:0:1}" in
        [$CELL_NAME_FIRST_CHARS]) ;;
        *) return 1 ;;
    esac
    case "$suffix" in
        *[!$CELL_NAME_CHARS]*) return 1 ;;
    esac
}

# Explicit digit lists rather than [0-9]: a bracket range is collated per
# locale.
valid_positive_int() {
    case "$1" in
        ""|0*|*[!0123456789]*) return 1 ;;
    esac
}

# Digits then exactly one of k, m, g. The value is spliced into docker's
# comma-separated tmpfs option string, so anything looser would let a
# caller add mount options.
valid_tmp_size() {
    local digits="${1%[kmg]}"
    [ "$digits" != "$1" ] || return 1
    valid_positive_int "$digits"
}

usage() {
    sed -n '2,/^# --- END USAGE ---$/p' "${BASH_SOURCE[0]}" | sed '$d' | sed 's/^# \{0,1\}//' >&2
}

die() {
    echo "run_capture: $1" >&2
    exit "$2"
}

SCRATCH=""
IMAGE="$DEFAULT_IMAGE"
PROVIDERS=""
CELL_NAME=""
MAX_SECONDS="$DEFAULT_MAX_SECONDS"
TMP_SIZE="$DEFAULT_TMP_SIZE"
AWS_PROFILE_NAME=""
AWS_CONFIG_SRC=""
AWS_CREDENTIAL_SRC=""

# This script's own flags stop at the FIRST `--`; everything after it is
# the runner's argv, which carries its own `--` for the driver command.
# Two separators rather than positional guessing: a caller's `--lane` must
# never be mistaken for a flag of this script, and a flag of this script
# must never be forwarded into the container.
while [ $# -gt 0 ]; do
    case "$1" in
        --scratch)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--scratch needs a non-empty value" 2
            SCRATCH="$2"
            shift 2
            ;;
        --image)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--image needs a non-empty value" 2
            IMAGE="$2"
            shift 2
            ;;
        --name)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--name needs a non-empty value" 2
            valid_cell_name "$2" ||
                die "refusing --name '$2': a cell name is ${CELL_NAME_PREFIX} followed by 1-${CELL_NAME_SUFFIX_MAX} of [a-z0-9_.-], starting with [a-z0-9]. the fixed prefix keeps it from reading as a container id prefix, which docker kill or docker rm -f would resolve to another container." 2
            CELL_NAME="$2"
            shift 2
            ;;
        --max-seconds)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--max-seconds needs a non-empty value" 2
            valid_positive_int "$2" ||
                die "refusing --max-seconds '$2': it is a whole number of seconds, 1 or more" 2
            MAX_SECONDS="$2"
            shift 2
            ;;
        --tmp-size)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--tmp-size needs a non-empty value" 2
            valid_tmp_size "$2" ||
                die "refusing --tmp-size '$2': it is digits followed by k, m or g (e.g. 512m), nothing else" 2
            TMP_SIZE="$2"
            shift 2
            ;;
        --provider)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--provider needs a non-empty value" 2
            # Validated against the vocabulary HERE, at parse time. An
            # unknown name that fell through would reach the resolution
            # loop and refuse as "no seat entry and no env var", which
            # reads as a missing credential and sends the operator looking
            # at their seat store instead of at their own typo.
            case " $KNOWN_PROVIDERS " in
                *" $2 "*) ;;
                *) die "unknown --provider '$2'; the vocabulary is routectl's own provider names ($KNOWN_PROVIDERS), never a lane name" 2 ;;
            esac
            case " $PROVIDERS " in
                *" $2 "*) ;;
                *) PROVIDERS="${PROVIDERS:+$PROVIDERS }$2" ;;
            esac
            shift 2
            ;;
        --aws-profile|--aws-config|--aws-credential-file)
            [ $# -ge 2 ] && [ -n "$2" ] || die "$1 needs a non-empty value" 2
            case "$1" in
                --aws-profile) AWS_PROFILE_NAME="$2" ;;
                --aws-config) AWS_CONFIG_SRC="$2" ;;
                --aws-credential-file) AWS_CREDENTIAL_SRC="$2" ;;
            esac
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        --)
            shift
            break
            ;;
        *)
            echo "run_capture: unknown argument: $1" >&2
            echo "run_capture: this script's own flags end at \`--\`; the runner's argv follows it" >&2
            exit 2
            ;;
    esac
done

[ -n "$SCRATCH" ] || die "--scratch is required (it is the only writable host mount, so it is never guessed)" 2
[ $# -ge 1 ] || die "no capture_driver.sh arguments given (pass them after \`--\`)" 2

PROVIDERS="${PROVIDERS:-$DEFAULT_PROVIDERS}"

# Set-but-empty is refused, not read as unset: a caller that meant a named
# seat must never silently spend the default one. The value is not echoed,
# so a stray control character cannot reach the terminal.
ANTHROPIC_SEAT_LABEL=""
if [ -n "${ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL+set}" ]; then
    valid_seat_label "$ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL" ||
        die "refusing \$$SEAT_LABEL_VAR: a seat label is one or more of [A-Za-z0-9._-]; unset it to use the default anthropic seat" 2
    ANTHROPIC_SEAT_LABEL="$ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL"
fi

# ---------------------------------------------------------------------
# Refusals decided from the caller's argv alone
# ---------------------------------------------------------------------

# One rule per exit code, and each rule matches BOTH spellings docker
# accepts (`--flag value` and `--flag=value`). A rule that saw only one
# spelling would be a guard a caller defeats with an equals sign.
refuse_isolation_flags() {
    local prev="" arg
    for arg in "$@"; do
        case "$arg" in
            --network=host)
                die "refusing '--network=host': host networking puts the container on the host's loopback, where the live daemon and its seat store are reachable. that is the isolation this cell exists to provide." 10 ;;
            --net=host)
                die "refusing '--net=host': the short spelling of --network=host, and refused for the same reason." 11 ;;
            --privileged|--privileged=true)
                die "refusing '--privileged': it hands the container the host's devices and drops confinement wholesale, so nothing else this script mounts read-only would still be read-only in effect." 12 ;;
            --pid=host)
                die "refusing '--pid=host': the host pid namespace makes every host process visible and signalable, including the live daemon this run must not touch." 13 ;;
            -v|--volume|--mount|--tmpfs|--volumes-from)
                die "refusing '$arg': the mount set is decided in this script -- repo read-only, binary read-only, one writable scratch root. a caller-added mount is how a writable repo or a seat file gets in." 14 ;;
            -v=*|--volume=*|--mount=*|--tmpfs=*|--volumes-from=*)
                die "refusing '${arg%%=*}': the mount set is decided in this script -- repo read-only, binary read-only, one writable scratch root. a caller-added mount is how a writable repo or a seat file gets in." 14 ;;
        esac
        if [ "$arg" = host ]; then
            case "$prev" in
                --network)
                    die "refusing '--network host': host networking puts the container on the host's loopback, where the live daemon and its seat store are reachable. that is the isolation this cell exists to provide." 10 ;;
                --net)
                    die "refusing '--net host': the short spelling of --network host, and refused for the same reason." 11 ;;
                --pid)
                    die "refusing '--pid host': the host pid namespace makes every host process visible and signalable, including the live daemon this run must not touch." 13 ;;
            esac
        fi
        prev="$arg"
    done
}

refuse_isolation_flags "$@"

# The daemon's AWS config is this script's to name: a caller's own
# `--aws-config` in the runner argv could point the daemon at a file this
# script never vetted.
for arg in "$@"; do
    case "$arg" in
        --aws-config|--aws-config=*)
            die "refusing '--aws-config' after \`--\`: the daemon's AWS config is generated and passed by this script only" 2 ;;
    esac
done

# ---------------------------------------------------------------------
# The scratch root
# ---------------------------------------------------------------------

# A newline defeats every containment test below and every quoting
# discipline downstream: both resolvers read their result back through
# `$(...)`, which strips trailing newlines and would leave a multi-line
# path validated only up to its first line. Refused outright, the same way
# the confinement library refuses it.
case "$SCRATCH" in
    *"
"*)
        die "--scratch contains a newline; a path that cannot survive command substitution cannot be confined" 2 ;;
esac

# Resolved PHYSICALLY on both sides, and BEFORE anything is created: a
# refusal must not leave a directory behind inside the repo it just
# refused to write to. `abspath_physical` walks up to the nearest existing
# ancestor, so it resolves a path that does not exist yet. A lexical
# compare would not see a symlink pointing back into the repo, which is
# exactly the shape that presents an in-repo destination as an outside one.
SCRATCH_ABS="$(abspath_physical "$SCRATCH")"
REPO_ABS="$(abspath_physical "$REPO_ROOT")"
[ -n "$SCRATCH_ABS" ] && [ -n "$REPO_ABS" ] ||
    die "could not physically resolve --scratch '$SCRATCH' or the repo root; an unresolved path cannot be confined" 2

case "$SCRATCH_ABS" in
    "$REPO_ABS"|"$REPO_ABS"/*)
        echo "run_capture: refusing --scratch '$SCRATCH_ABS': it is inside this repo." >&2
        echo "the repo is mounted read-only, so a fixture could not be written there --" >&2
        echo "and the read-only mount is what stops a driven agent editing tracked" >&2
        echo "source. choose a scratch root outside the repo." >&2
        exit 16
        ;;
esac

mkdir -p "$SCRATCH_ABS" 2>/dev/null ||
    die "--scratch '$SCRATCH_ABS' could not be created" 2
[ -d "$SCRATCH_ABS" ] || die "--scratch '$SCRATCH_ABS' is not a directory" 2

# ---------------------------------------------------------------------
# The host binary
# ---------------------------------------------------------------------

# No Rust in the image, by design: a toolchain layer would make the image
# a build environment and the fixture's provenance a question about which
# compiler ran where. The host-built binary is bind-mounted read-only
# instead, so the routectl under capture is the one the operator built and
# can point at.
HOST_BIN="${ROUTECTL_BIN:-$REPO_ROOT/target/release/routectl}"
[ -f "$HOST_BIN" ] && [ -x "$HOST_BIN" ] ||
    die "host routectl binary '$HOST_BIN' is missing or not executable; build it (cargo build --release) or point ROUTECTL_BIN at one. the image carries no routectl." 15

# Resolved through its DIRECTORY, then recombined. `abspath_physical`
# refuses a final component that is a symlink, and `ROUTECTL_BIN` may
# legitimately name a symlinked binary (the checks above follow it), so
# only the directory goes through the helper. The dirname is the ancestor
# that matters anyway: a symlinked directory in the path is what would
# make the mounted binary a different file from the one checked above.
HOST_BIN_DIR_ABS="$(abspath_physical "$(dirname "$HOST_BIN")")" ||
    die "could not physically resolve the directory of the host binary '$HOST_BIN'" 15
[ -n "$HOST_BIN_DIR_ABS" ] ||
    die "could not physically resolve the directory of the host binary '$HOST_BIN'" 15
HOST_BIN_ABS="$HOST_BIN_DIR_ABS/$(basename "$HOST_BIN")"
[ -f "$HOST_BIN_ABS" ] && [ -x "$HOST_BIN_ABS" ] ||
    die "host routectl binary '$HOST_BIN' does not resolve to an executable file at '$HOST_BIN_ABS'" 15

# ---------------------------------------------------------------------
# The credentials: seat-extracted HERE, or passed through, never mounted
# ---------------------------------------------------------------------

# Same resolution order the daemon uses, so a token this run carries is the
# one the operator's own routectl would resolve.
if [ -n "${ROUTECTL_CAPTURE_CELL_SEAT:-}" ]; then
    SEAT="$ROUTECTL_CAPTURE_CELL_SEAT"
elif [ -n "${XDG_CONFIG_HOME:-}" ]; then
    SEAT="$XDG_CONFIG_HOME/routectl/credentials.json"
else
    SEAT="${HOME:-}/.config/routectl/credentials.json"
fi

# Read-only, the named fields, nothing else. The seat is not rewritten,
# not locked, and no lock file is created beside it: the live daemon holds
# the same file open and this run has no business perturbing it. Errors go
# to /dev/null on purpose -- a parse failure must not spill neighbouring
# seat content into this script's stderr.
#
# Each field is addressed by a dotted path from `providers.<seat-key>`, so
# one reader serves the access token, the account id and the token's
# expiry (a positive integer, printed in decimal) and none has a second
# copy of the traversal. Every field asked for in one call comes from ONE
# open and parse of the file: the seat is rewritten by atomic rename on
# every refresh, so two reads could pair one record's token with
# another's expiry. The fields print in order, separated by SEAT_FIELD_SEP
# and ended by a newline; a field that is absent or not a non-empty
# string or positive integer prints empty, and so does a value holding
# the separator or a newline. An unreadable file or seat key exits 1.
SEAT_FIELD_SEP=$'\x1f'
read_seat_fields() {
    python3 - "$@" <<'PY' 2>/dev/null
import json, sys

SEP = "\x1f"
seat_path, seat_key, field_paths = sys.argv[1], sys.argv[2], sys.argv[3:]
try:
    with open(seat_path, encoding="utf-8") as fh:
        record = json.load(fh)["providers"][seat_key]
except Exception:
    raise SystemExit(1)


def field(path):
    node = record
    try:
        for part in path.split("."):
            node = node[part]
    except Exception:
        return ""
    if isinstance(node, int) and not isinstance(node, bool) and node > 0:
        node = str(node)
    if not isinstance(node, str) or SEP in node or "\n" in node:
        return ""
    return node


sys.stdout.write(SEP.join(field(p) for p in field_paths) + "\n")
PY
}

# Read a variable's value by name without a `declare`/nameref: this runs
# under `set -u`, so the `:-` is what keeps an unset name from aborting.
env_value_of() {
    eval "printf '%s' \"\${$1:-}\""
}

# Whether the seat has to be read at all. A provider whose credential the
# operator already exported does not need it, and a run over only non-OAuth
# providers (the gemini shape) must not fail for want of a seat file it
# never reads. Mirrors `resolve_credential`'s env-first precedence: a
# provider satisfied from the environment is not a reason to demand a seat.
seat_is_needed() {
    local provider seat_key
    for provider in $PROVIDERS; do
        seat_key="$(seat_key_for "$provider")" || continue
        [ -n "$(env_value_of "$(api_key_var_for "$provider")")" ] && continue
        return 0
    done
    return 1
}

if seat_is_needed; then
    [ -r "$SEAT" ] ||
        die "seat file '$SEAT' is unreadable; the container has no seat of its own and cannot obtain a token any other way" 19
fi

# Resolve one credential per asked-for provider and export it under the
# convention's name. Two sources, and the EXPLICIT one wins:
#
#   1. the host environment. An operator who exported the variable named it
#      deliberately; a seat read is something this script does on their
#      behalf, and the deliberate act has to be the one that takes effect.
#      It is also the only way to reach the api-key surface of a provider
#      whose seat holds an OAuth credential.
#   2. the seat, for a provider that has a seat key (an OAuth provider on
#      this box; anthropic's key carries the seat label when one is set).
#      The extracted token is what the operator's own routectl
#      would send.
#
# Neither available is a REFUSAL, by name, before docker is consulted.
# Forwarding an empty value instead would boot a daemon, 401 at the
# upstream, and surface as the runner's retryable exit 7 --
# indistinguishable from a case that produced no request.
FORWARD_VARS=""

# Which source the last `resolve_credential` read from: `env` or `seat`.
# The account-id decision below keys on it, so it is a return value rather
# than a diagnostic.
CREDENTIAL_SOURCE=""
# The token's expiry from the SAME seat read as the token, when the last
# `resolve_credential` read the seat; empty otherwise. Not a secret.
SEAT_EXPIRY=""

# Resolve ONE variable for one provider and export it, so `docker run
# -e NAME` can forward it BY NAME. `$3` is the seat field path relative to
# `providers.<seat-key>`. The value never reaches an argument vector, a
# file, or a log line -- not even on the failure path, where only the NAMES
# are printed.
resolve_credential() {
    local provider="$1" var="$2" field_path="$3"
    local seat_key value

    value="$(env_value_of "$var")"
    CREDENTIAL_SOURCE="env"
    SEAT_EXPIRY=""
    if [ -z "$value" ] && seat_key="$(seat_key_for "$provider")" && [ -r "$SEAT" ]; then
        IFS="$SEAT_FIELD_SEP" read -r value SEAT_EXPIRY \
            < <(read_seat_fields "$SEAT" "$seat_key" "$field_path" "expires_at_unix") || true
        CREDENTIAL_SOURCE="seat"
    fi
    [ -n "$value" ] || { CREDENTIAL_SOURCE=""; return 1; }

    export "$var=$value"
    FORWARD_VARS="${FORWARD_VARS:+$FORWARD_VARS }$var"
}

# The most seconds before expiry at which routectl refreshes a managed login
# (REFRESH_LEAD_SECS in the credential store). A cell must end before its
# token enters that window.
REFRESH_LEAD_SECONDS=300
# Allowance for the time between the expiry check here and the bound's
# clock starting inside the container (docker create and start).
START_MARGIN_SECONDS=60
# Twelve digits reach past the year 33000: anything longer is not an
# expiry, and shell arithmetic on it would overflow.
EXPIRY_MAX_DIGITS=12

# Resolve and export the token's expiry for `$1`, from the source its token
# came from (`$2`: env or seat; a seat expiry is the one read beside the
# token), and refuse a cell its token cannot outlast. The expiry is not a
# secret, but it crosses by name like every other forwarded variable.
#
# The cell can live, from this check on: the start margin, the bound
# (--max-seconds), and the kill-after grace past it. The token must still
# be outside routectl's refresh lead at the end of all that, so no refresh
# can fall due inside the cell.
resolve_expiry() {
    local provider="$1" source="$2" var seat_key expires_at now deadline lifetime
    var="$(expires_at_var_for "$provider")"
    if [ "$source" = "seat" ]; then
        seat_key="$(seat_key_for "$provider")"
        expires_at="$SEAT_EXPIRY"
        source="the seat file's providers.$seat_key.expires_at_unix"
    else
        expires_at="$(env_value_of "$var")"
        source="\$$var (the token came from the environment, so its expiry must too)"
    fi
    valid_positive_int "$expires_at" && [ "${#expires_at}" -le "$EXPIRY_MAX_DIGITS" ] ||
        die "provider '$provider' has a token but no usable expiry: $source is missing or not a unix time in seconds. the cell login needs the token's real expiry; refusing the cell." 20
    now="$(date +%s)"
    lifetime=$((START_MARGIN_SECONDS + MAX_SECONDS + KILL_AFTER_SECONDS + REFRESH_LEAD_SECONDS))
    deadline=$((now + lifetime))
    [ "$expires_at" -gt "$deadline" ] ||
        die "provider '$provider': the seat token is too close to expiry for this cell (it expires in $((expires_at - now)) s; a cell bounded at $MAX_SECONDS s needs more than $lifetime s so no refresh falls due inside it). renew the seat on the host (routectl refresh anthropic) and rerun." "$EXIT_SEAT_EXPIRING"
    export "$var=$expires_at"
    FORWARD_VARS="${FORWARD_VARS:+$FORWARD_VARS }$var"
}

for provider in $PROVIDERS; do
    uses_aws_profile "$provider" && continue
    api_key_var="$(api_key_var_for "$provider")"
    seat_key="$(seat_key_for "$provider")" || seat_key="$provider"
    resolve_credential "$provider" "$api_key_var" "access_token" ||
        die "provider '$provider' has no credential: \$$api_key_var is unset or empty and the seat file '$SEAT' carries no usable providers.$seat_key.access_token. refusing to forward an empty credential, which would 401 at the upstream after booting a daemon and report as a retryable exit 7." 20

    if needs_expiry "$provider"; then
        resolve_expiry "$provider" "$CREDENTIAL_SOURCE"
    fi

    # The account id rides ONLY with a SEAT token. That is the
    # chatgpt-oauth shape, which requires it; an env token is the api-key
    # surface, for which the factory REFUSES an `account_id_ref` outright
    # -- so forwarding one there would turn a working lane into a config
    # error.
    needs_account_id "$provider" || continue
    [ "$CREDENTIAL_SOURCE" = "seat" ] || continue

    account_id_var="$(account_id_var_for "$provider")"
    resolve_credential "$provider" "$account_id_var" "account.account_id" ||
        die "provider '$provider' resolved a seat access token but no account id: the seat file '$SEAT' carries no usable providers.$seat_key.account.account_id and \$$account_id_var is unset or empty. the chatgpt-oauth surface REQUIRES the account id, so a run without it is refused here rather than at the upstream." 20
done

# ---------------------------------------------------------------------
# The AWS profile: one section, extracted HERE, mounted read-only
# ---------------------------------------------------------------------

AWS_WANTED=0
for provider in $PROVIDERS; do
    uses_aws_profile "$provider" && AWS_WANTED=1
done

AWS_ANY_INPUT="$AWS_PROFILE_NAME$AWS_CONFIG_SRC$AWS_CREDENTIAL_SRC"
if [ "$AWS_WANTED" = 0 ] && [ -n "$AWS_ANY_INPUT" ]; then
    die "--aws-profile, --aws-config and --aws-credential-file serve only --provider bedrock; refusing to mount AWS files into a cell that does not use them" 2
fi

AWS_STAGE=""
AWS_MOUNT_FLAGS=()
AWS_RUNNER_FLAGS=()

# shellcheck disable=SC2329 # invoked indirectly, by the EXIT trap below
cleanup_aws_stage() {
    [ -z "$AWS_STAGE" ] || rm -rf "$AWS_STAGE"
}

if [ "$AWS_WANTED" = 1 ]; then
    [ -n "$AWS_PROFILE_NAME" ] && [ -n "$AWS_CONFIG_SRC" ] && [ -n "$AWS_CREDENTIAL_SRC" ] ||
        die "provider 'bedrock' authenticates by AWS profile: pass --aws-profile, --aws-config and --aws-credential-file. refusing to start a cell that could only fail at the upstream." 20
    trap cleanup_aws_stage EXIT
    AWS_STAGE="$(mktemp -d "$SCRATCH_ABS.aws.XXXXXX")" ||
        die "could not create the AWS config staging directory beside '$SCRATCH_ABS'" 2
    aws_credential_abs="$(python3 -I "$AWS_PROFILE_LIB" \
        --config "$AWS_CONFIG_SRC" --profile "$AWS_PROFILE_NAME" \
        --credential-file "$AWS_CREDENTIAL_SRC" \
        --cell-profile "$CELL_AWS_PROFILE" --cell-credential "$CELL_AWS_CREDENTIAL" \
        --out "$AWS_STAGE/config")" ||
        die "the AWS profile inputs were refused (reason above); no cell started" 20
    AWS_MOUNT_FLAGS=(
        -v "$AWS_STAGE/config:$CELL_AWS_CONFIG:ro"
        -v "$aws_credential_abs:$CELL_AWS_CREDENTIAL:ro"
    )
    AWS_RUNNER_FLAGS=(--aws-config "$CELL_AWS_CONFIG")
fi

# ---------------------------------------------------------------------
# Docker
# ---------------------------------------------------------------------

command -v docker >/dev/null 2>&1 ||
    die "docker is not installed or not on PATH" 17

docker image inspect "$IMAGE" >/dev/null 2>&1 ||
    die "image '$IMAGE' is not present locally; build it with scripts/container/build.sh. a run that pulled an image from a registry would capture under a layer set nobody in this repo committed." 18

# `--user` with the host uid/gid so the fixture lands owned by the
# operator rather than by root -- a root-owned fixture cannot be promoted
# or deleted without sudo, and the scrub gate would then run over a tree
# the operator cannot rewrite.
#
# `--network bridge` is EXPLICIT even though it is the daemon's default: a
# daemon whose default network was reconfigured would silently change the
# one property the isolation assertion rests on, and the assertion would
# still pass while meaning something else.
#
# EVERY CREDENTIAL is passed BY NAME (`-e VAR`, no `=value`), which forwards
# the exported value from this process's environment. `-e VAR=value` would
# put the value in this process's argv, which /proc exposes to every account
# on the box. Built as an ARRAY because the set is per-run: a name-only `-e`
# is what the array holds, and there is deliberately no code path in this
# script that puts a credential value in a docker argument. The other two
# `-e` flags carry in-container paths, which are not secrets and are set
# here rather than inherited so a host value cannot leak in.
#
# `ROUTECTL_DRIVER_OUT_ROOT` is what makes the `--out` below acceptable to
# the runner: the runner confines `--out` to a CLOSED SET of roots, and
# with the repo read-only the landing path has to be outside it, so the
# only way to name /scratch is to put it in that set.
CREDENTIAL_ENV_FLAGS=()
for var in $FORWARD_VARS; do
    CREDENTIAL_ENV_FLAGS+=(-e "$var")
done

NAME_FLAGS=()
[ -z "$CELL_NAME" ] || NAME_FLAGS=(--name "$CELL_NAME")

# `--read-only` with a capped, exec tmpfs on /tmp: the runner's workspace
# (mktemp -d, no TMPDIR in the image) lands there, and the drivers exec
# scripts they write into it. Docker's tmpfs default is noexec.
#
# `timeout` is the container's PID 1, so the wall-clock bound needs no
# host process to enforce it. `--foreground` makes it signal the runner
# alone: signalling the group would end the daemon before the runner's
# cleanup can read its snapshots.
#
# A stop signals this script's whole process group. Without a trap this
# shell would die of it at once, and a caller watching this pid would take
# the cell for ended while the runner inside is still writing its evidence.
# With one, the shell waits for the docker client, which passes the signal
# on, and then exits as signalled. 9, a daemon that would not die, stands
# where the image's `timeout` reports it.
STOP_CODE=""
trap 'STOP_CODE=143' TERM
trap 'STOP_CODE=130' INT
trap 'STOP_CODE=129' HUP

docker_rc=0
[ -z "$STOP_CODE" ] || exit "$STOP_CODE"
docker run \
    --rm \
    ${NAME_FLAGS[@]+"${NAME_FLAGS[@]}"} \
    --read-only \
    --tmpfs "/tmp:rw,exec,nosuid,nodev,size=$TMP_SIZE" \
    --user "$(id -u):$(id -g)" \
    --network bridge \
    --workdir "$CELL_REPO" \
    -v "$REPO_ABS:$CELL_REPO:ro" \
    -v "$HOST_BIN_ABS:$CELL_BIN:ro" \
    -v "$SCRATCH_ABS:$CELL_SCRATCH" \
    ${AWS_MOUNT_FLAGS[@]+"${AWS_MOUNT_FLAGS[@]}"} \
    ${CREDENTIAL_ENV_FLAGS[@]+"${CREDENTIAL_ENV_FLAGS[@]}"} \
    -e "ROUTECTL_BIN=$CELL_BIN" \
    -e "ROUTECTL_DRIVER_OUT_ROOT=$CELL_SCRATCH" \
    "$IMAGE" \
    timeout --foreground "--kill-after=${KILL_AFTER_SECONDS}s" "$MAX_SECONDS" \
    bash "$CELL_REPO/scripts/capture_driver.sh" \
    --out "$CELL_SCRATCH" \
    --out-root "$CELL_SCRATCH" \
    ${AWS_RUNNER_FLAGS[@]+"${AWS_RUNNER_FLAGS[@]}"} \
    "$@" || docker_rc=$?
if [ -n "$STOP_CODE" ] && [ "$docker_rc" != 9 ]; then
    exit "$STOP_CODE"
fi
exit "$docker_rc"
