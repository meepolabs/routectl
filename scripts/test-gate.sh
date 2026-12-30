#!/usr/bin/env bash
# Gate-command registry: the single source for the exact cargo commands the
# repo's test gates run. The pre-push hook and CI call it (CI's all-features
# run goes through scripts/check-live-gate-isolation.sh), and
# docs/DEVELOPMENT.md points at it, so the commands cannot drift apart
# across those places. Each subcommand prints each command it runs, then runs
# it from the repo root; a failing command ends the gate with its exit code
# before any later one starts. Logic beyond the commands themselves stays in
# the dedicated scripts.
#
# Test subcommands use the `test-release` profile (workspace Cargo.toml):
# release correctness semantics with a cheaper build. The exception is
# pre-push's reduced-feature lanes, which use the plain debug profile as CI
# does. The release-build subcommand uses the shipped release profile
# unchanged.
#
# Usage:
#   test-gate.sh [--print] <subcommand> [ARGS...]
#   test-gate.sh pre-push [HARNESS_ARGS...]
#       bash scripts/wire_watch/wire_watch.test.sh
#       cargo clippy <LANE> --all-targets -- -D warnings   (each REDUCED_LANES)
#       cargo test <LANE>                                  (each REDUCED_LANES)
#       cargo test --workspace --profile test-release --no-fail-fast
#       The wire-watch self-test runs first: it is stdlib python with no
#       build (well under a minute), and it holds the welds to the daemon's
#       wire schema versions, so a schema bump without its weld update
#       fails here before the workspace build starts. The lanes are the
#       reduced-feature lanes CI's debug-lanes job lints and tests, by the
#       same commands and so on the plain debug profile, where debug_assert!
#       and overflow checks are live. All are linted before any is tested,
#       and both come before the long workspace test, because they fail
#       sooner. --no-fail-fast runs every workspace test binary and still
#       exits non-zero if any failed. HARNESS_ARGS reach only the workspace
#       cargo test. Diagnostics over the local captured corpus are
#       #[ignore] tests, so this selection leaves them out with no filter.
#   test-gate.sh workspace-all-features [HARNESS_ARGS...]
#       cargo test --workspace --all-features --profile test-release
#         --offline --no-fail-fast
#       The standard gate scripts/check-live-gate-isolation.sh runs inside
#       a network namespace. Both flags after the profile are load-bearing
#       there: dependencies are fetched before the namespace exists, and
#       one failing test binary must not stop later ones from running.
#   test-gate.sh conservation [HARNESS_ARGS...]
#       the workspace-all-features selection plus --test conservation
#       The wire-conservation verdict CI runs after the standard gate. It
#       reuses that selection so cargo builds no other feature set.
#   test-gate.sh release-build
#       cargo build --locked --release -p routectl-cli
#       Accepts no extra arguments.
#   test-gate.sh public-api
#       bash scripts/public-api.sh --check all
#       The public-API baseline check, run on demand. Needs
#       cargo-public-api and the nightly pinned in scripts/public-api.sh.
#       CI reports it through scripts/public-api-report.sh, never fails on
#       it, and no hook runs it. Accepts no extra arguments.
#
# HARNESS_ARGS are appended after `--`, i.e. passed to the test harness
# (e.g. a test-name filter or --nocapture), never to cargo.
#
# --print, given before the subcommand, prints the commands on stdout, one
# line each in run order, and exits 0 without running them, so a self-test can compare the
# commands themselves. It is a flag rather than an environment switch so an
# inherited variable can never turn a real gate into a passing no-op.
#
# Exit codes: the gate command's own exit code; 2 = usage.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# The cargo selection of the workspace-all-features gate, which every
# subcommand narrowing that gate extends rather than restates.
WORKSPACE_ALL_FEATURES=(cargo test --workspace --all-features --profile test-release
    --offline --no-fail-fast)

# The `args:` rows of ci.yml's debug-lanes matrix that carry
# --no-default-features, in matrix order; scripts/test-gate.test.sh fails
# when the two lists differ.
REDUCED_LANES=(
    "-p routectl-router --no-default-features"
    "-p routectl-providers --no-default-features --features anthropic-api"
    "-p routectl-providers --no-default-features --features openai-compat"
    "-p routectl-providers --no-default-features --features gemini"
    "-p routectl-providers --no-default-features --features openai-responses"
    "-p routectl-providers --no-default-features --features bedrock"
    "-p routectl-auth --no-default-features"
)

usage() {
    sed -n '/^# Usage:/,/^# Exit codes:/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

print_only=0

# Runs one command of a multi-command gate; a failure ends the gate with
# that command's exit code.
step() {
    if [[ "$print_only" -eq 1 ]]; then
        printf '%s\n' "$*"
        return 0
    fi
    printf '+ %s\n' "$*" >&2
    (cd "$REPO_ROOT" && "$@") || exit
}

# Runs a gate's last command in place of this script.
run() {
    if [[ "$print_only" -eq 1 ]]; then
        printf '%s\n' "$*"
        exit 0
    fi
    printf '+ %s\n' "$*" >&2
    cd "$REPO_ROOT"
    exec "$@"
}

if [[ "${1:-}" == "--print" ]]; then
    print_only=1
    shift
fi

if [[ $# -eq 0 ]]; then
    usage >&2
    exit 2
fi

subcommand="$1"
shift

case "$subcommand" in
    pre-push)
        step bash scripts/wire_watch/wire_watch.test.sh
        for lane in "${REDUCED_LANES[@]}"; do
            read -ra lane_args <<<"$lane"
            step cargo clippy "${lane_args[@]}" --all-targets -- -D warnings
        done
        for lane in "${REDUCED_LANES[@]}"; do
            read -ra lane_args <<<"$lane"
            step cargo test "${lane_args[@]}"
        done
        run cargo test --workspace --profile test-release --no-fail-fast -- "$@"
        ;;
    workspace-all-features)
        run "${WORKSPACE_ALL_FEATURES[@]}" -- "$@"
        ;;
    conservation)
        run "${WORKSPACE_ALL_FEATURES[@]}" --test conservation -- "$@"
        ;;
    release-build)
        if [[ $# -gt 0 ]]; then
            echo "test-gate.sh: release-build accepts no extra arguments" >&2
            exit 2
        fi
        run cargo build --locked --release -p routectl-cli
        ;;
    public-api)
        if [[ $# -gt 0 ]]; then
            echo "test-gate.sh: public-api accepts no extra arguments" >&2
            exit 2
        fi
        run bash scripts/public-api.sh --check all
        ;;
    -h|--help)
        usage
        ;;
    *)
        echo "test-gate.sh: unknown subcommand: $subcommand" >&2
        usage >&2
        exit 2
        ;;
esac
