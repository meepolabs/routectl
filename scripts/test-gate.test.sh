#!/usr/bin/env bash
# Self-test for the gate registry's pre-push and public-api subcommands, the
# informational public-API report wrapper, and the wiring that keeps that
# check informational. Runs no cargo and no cargo-public-api.
#
# Pins:
#   - `test-gate.sh pre-push` runs the wire-watch self-test, then clippy on
#     each reduced-feature lane, then cargo test on each, then the workspace
#     cargo test with --no-fail-fast and HARNESS_ARGS; a failing step ends
#     the gate with its exit code before the next starts, and a failing
#     workspace test is the gate's exit code (checked on a scratch copy of
#     the registry beside stub commands); its lane commands are exactly the
#     cargo steps of CI's debug-lanes job over the reduced-feature `args:`
#     rows of its matrix, in order;
#   - `test-gate.sh --print public-api` is exactly the public-api.sh
#     --check over every crate, and the subcommand refuses extra arguments;
#   - public-api-report.sh always exits 0 and classifies a stub check's
#     outcome as clean / drift (naming crates it could not check) /
#     could-not-run (including a cargo-public-api of another version than
#     the pin), one annotation and one job
#     summary line per run, each case paired with a planted-defect control;
#   - the CI `public-api` job continues on error with no job-level `if:`
#     and its last step runs the wrapper even after a failed step, with the
#     pinned tool version; the `required` job neither depends on it nor
#     needs any job that runs the check; no pre-commit hook runs it; and the
#     retired pre-push leg script stays deleted -- each
#     wiring check holds on the real tree and fails on a stub carrying the
#     defect it pins.
#
# Run it from anywhere:
#   bash scripts/test-gate.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/.." && pwd)"
REGISTRY="$HERE/test-gate.sh"
SYSTEM_PATH=/usr/bin:/bin

fails=0
pass() { echo "PASS: $*"; }
fail() {
    echo "FAIL: $*"
    fails=$((fails + 1))
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# --- registry ---------------------------------------------------------------

got="$(bash "$REGISTRY" --print public-api 2>&1)"
if [[ "$got" == "bash scripts/public-api.sh --check all" ]]; then
    pass "--print public-api is the baseline check over every crate"
else
    fail "--print public-api printed '$got'"
fi

bash "$REGISTRY" --print public-api extra >/dev/null 2>&1
rc=$?
if [[ "$rc" -eq 2 ]]; then
    pass "public-api refuses extra arguments (exit 2)"
else
    fail "public-api with an extra argument exited $rc, want 2"
fi

WIRE_WATCH_STEP="bash scripts/wire_watch/wire_watch.test.sh"
PRE_PUSH_CARGO="cargo test --workspace --profile test-release --no-fail-fast --"
# Welded to CI's matrix under "wiring" below.
PRE_PUSH_LANES="$(bash "$REGISTRY" --print pre-push | grep -e ' --no-default-features')"
PRE_PUSH_ALL="$(printf '%s\n' "$WIRE_WATCH_STEP" "$PRE_PUSH_LANES" "$PRE_PUSH_CARGO --exact x")"

got="$(bash "$REGISTRY" --print pre-push --exact x 2>&1)"
if [[ -n "$PRE_PUSH_LANES" && "$got" == "$PRE_PUSH_ALL" ]]; then
    pass "--print pre-push is the wire-watch self-test, the reduced lanes, then cargo test with the harness args"
else
    fail "--print pre-push printed '$got'"
fi

# The registry copied into a scratch root whose wire-watch self-test is a
# stub exiting $WIRE_WATCH_RC, with a cargo stub on PATH; both append their
# name and argv to one log, so the log is the run order.
PRE_PUSH_ROOT="$TMP/pre-push-root"
PRE_PUSH_LOG="$TMP/pre-push-invoked"
mkdir -p "$PRE_PUSH_ROOT/scripts/wire_watch" "$PRE_PUSH_ROOT/bin"
cp "$REGISTRY" "$PRE_PUSH_ROOT/scripts/test-gate.sh"
# shellcheck disable=SC2016 # the stub expands these when it runs
printf '#!/bin/sh\necho "wire-watch $*" >>"%s"\nexit "${WIRE_WATCH_RC:-0}"\n' "$PRE_PUSH_LOG" \
    >"$PRE_PUSH_ROOT/scripts/wire_watch/wire_watch.test.sh"
# shellcheck disable=SC2016 # the stub expands these when it runs
printf '#!/bin/sh\necho "cargo $*" >>"%s"\n[ "$1" = clippy ] && exit "${CLIPPY_RC:-0}"\ncase "$*" in *--no-default-features*) exit "${LANE_TEST_RC:-0}" ;; esac\nexit "${TEST_RC:-0}"\n' \
    "$PRE_PUSH_LOG" >"$PRE_PUSH_ROOT/bin/cargo"
chmod +x "$PRE_PUSH_ROOT/bin/cargo"

# Runs the scratch pre-push gate with the wire-watch stub exiting $1, cargo
# clippy exiting ${2:-0}, the workspace cargo test exiting ${3:-0}, a lane's
# cargo test exiting ${4:-0}, and harness args "--exact x". Sets RC and RAN (the invocation log).
run_pre_push() {
    rm -f "$PRE_PUSH_LOG"
    WIRE_WATCH_RC="$1" CLIPPY_RC="${2:-0}" TEST_RC="${3:-0}" LANE_TEST_RC="${4:-0}" PATH="$PRE_PUSH_ROOT/bin:$PATH" \
        bash "$PRE_PUSH_ROOT/scripts/test-gate.sh" pre-push --exact x >/dev/null 2>&1
    RC=$?
    RAN="$(cat "$PRE_PUSH_LOG" 2>/dev/null)"
}

run_pre_push 0
if [[ "$RC" -eq 0 && "$RAN" == "$(sed '1s/.*/wire-watch /' <<<"$PRE_PUSH_ALL")" ]]; then
    pass "pre-push runs the wire-watch self-test, the reduced lanes, then cargo test with the harness args"
else
    fail "pre-push with a passing self-test exited $RC and ran '$RAN'"
fi

run_pre_push 3
if [[ "$RC" -eq 3 && "$RAN" == "wire-watch " ]]; then
    pass "a failing wire-watch self-test ends pre-push with its exit code before cargo"
else
    fail "pre-push with a self-test exiting 3 exited $RC and ran '$RAN'"
fi

run_pre_push 0 4
if [[ "$RC" -eq 4 && "$RAN" == "$(printf '%s\n' "wire-watch " "$(head -n 1 <<<"$PRE_PUSH_LANES")")" ]]; then
    pass "a failing clippy lane ends pre-push with its exit code before the next step"
else
    fail "pre-push with clippy exiting 4 exited $RC and ran '$RAN'"
fi

run_pre_push 0 0 0 5
want="$(sed -n '1s/.*/wire-watch /p; 2,/^cargo test /p' <<<"$PRE_PUSH_ALL")"
if [[ "$RC" -eq 5 && "$RAN" == "$want" && "$RAN" == *--no-default-features ]]; then
    pass "a failing lane test ends pre-push with its exit code before the next step"
else
    fail "pre-push with a lane test exiting 5 exited $RC and ran '$RAN'"
fi

run_pre_push 0 0 101
if [[ "$RC" -eq 101 && "$(tail -n 1 <<<"$RAN")" == "$PRE_PUSH_CARGO --exact x" ]]; then
    pass "a failing cargo test is the exit code of pre-push"
else
    fail "pre-push with cargo test exiting 101 exited $RC and ran '$RAN'"
fi

# --- public-api report wrapper ---------------------------------------------

# The wrapper runs from its own scratch dir beside a public-api.sh stub that
# records its argv, prints one stdout marker, writes $STUB_STDERR to stderr and
# exits $STUB_RC. Each case is a predicate over one wrapper copy; it must hold
# for the real wrapper and fail for a copy planted with the defect it pins.
REPORT="$HERE/public-api-report.sh"
REPORT_DIR="$TMP/report"
REPORT_LOG="$TMP/report-check-invoked"
SUMMARY="$TMP/step-summary"
mkdir -p "$REPORT_DIR"
cat >"$REPORT_DIR/public-api.sh" <<STUB
#!/usr/bin/env bash
printf '%s\n' "\$*" >"$REPORT_LOG"
echo "stub-check-stdout"
[[ -n "\${STUB_STDERR:-}" ]] && printf '%s\n' "\$STUB_STDERR" >&2
exit "\${STUB_RC:-0}"
STUB

# The wrapper decides could-not-run from `command -v cargo-public-api` alone,
# so the tool-present PATH holds a stub of it and the tool-absent PATH holds
# nothing beyond the system dirs.
if [[ -n "$(PATH="$SYSTEM_PATH" command -v cargo-public-api)" ]]; then
    fail "cargo-public-api is in $SYSTEM_PATH, so the tool-absent case cannot be hermetic"
fi
report_tool_bin="$TMP/bin-report-tool"
report_no_tool_bin="$TMP/bin-report-no-tool"
mkdir -p "$report_tool_bin" "$report_no_tool_bin"
printf '#!/bin/sh\necho "cargo-public-api 0.0.0"\n' >"$report_tool_bin/cargo-public-api"
chmod +x "$report_tool_bin/cargo-public-api"

# Runs wrapper copy $1 with PATH = $2 plus the system dirs, the stub exiting
# $3 with stderr $4, PUBLIC_API_TOOL_VERSION = $5 (empty when absent), and
# GITHUB_STEP_SUMMARY on a file holding one prior line. Sets OUT, RC, LAST
# (the last output line) and APPENDED (the summary lines the run added).
run_report() {
    rm -f "$REPORT_LOG"
    printf 'prior summary line\n' >"$SUMMARY"
    OUT="$(PATH="$2:$SYSTEM_PATH" STUB_RC="$3" STUB_STDERR="$4" \
        PUBLIC_API_TOOL_VERSION="${5:-}" GITHUB_STEP_SUMMARY="$SUMMARY" bash "$1" 2>&1)"
    RC=$?
    LAST="$(printf '%s\n' "$OUT" | tail -n 1)"
    APPENDED="$(tail -n +2 "$SUMMARY")"
}

check_ran() { [[ -f "$REPORT_LOG" && "$(cat "$REPORT_LOG")" == "--check all" ]]; }

# Holds when the run exited 0, printed annotation $1 as its last line after
# the check's own output (unless $3 says the check must not run), and added
# exactly the summary line $2.
report_ok() {
    local annotation="$1" summary="$2" ran="${3:-ran}"
    [[ "$RC" -eq 0 && "$LAST" == "$annotation" && "$APPENDED" == "$summary" ]] || return 1
    if [[ "$ran" == ran ]]; then
        check_ran && printf '%s\n' "$OUT" | grep -qx 'stub-check-stdout'
    else
        ! check_ran
    fi
}

case_clean() {
    run_report "$1" "$report_tool_bin" 0 ""
    report_ok "::notice title=public-api::public API baselines match" \
        "public-api: public API baselines match"
}

case_drift() {
    run_report "$1" "$report_tool_bin" 1 "$(printf '%s\n' \
        '+pub fn added()' \
        'public-api: surface drift for routectl-core (see public-api/POLICY.md)' \
        'public-api: routectl-router unchanged' \
        'public-api: missing baseline for routectl-usage (run: x generate routectl-usage)')"
    report_ok "::warning title=public-api::drift in routectl-core, routectl-usage" \
        "public-api: drift in routectl-core, routectl-usage"
}

case_drift_unchecked() {
    run_report "$1" "$report_tool_bin" 1 "$(printf '%s\n' \
        'public-api: surface drift for routectl-core (see public-api/POLICY.md)' \
        'public-api: failed to list surface for routectl-router' \
        'public-api: machine-specific path in routectl-usage surface; aborting' \
        'public-api: failed to list surface for routectl-router')"
    report_ok "::warning title=public-api::drift in routectl-core; could not check routectl-router, routectl-usage" \
        "public-api: drift in routectl-core; could not check routectl-router, routectl-usage"
}

case_tool_version_match() {
    run_report "$1" "$report_tool_bin" 0 "" 0.0.0
    report_ok "::notice title=public-api::public API baselines match" \
        "public-api: public API baselines match"
}

case_tool_version_mismatch() {
    run_report "$1" "$report_tool_bin" 0 "" 9.9.9
    report_ok "::warning title=public-api::could not run (cargo-public-api 0.0.0, want 9.9.9)" \
        "public-api: could not run (cargo-public-api 0.0.0, want 9.9.9)" not-run
}

case_could_not_run() {
    run_report "$1" "$report_tool_bin" 2 "$(printf '%s\n' 'first line' 'public-api: unknown crate')"
    report_ok "::warning title=public-api::could not run (public-api: unknown crate)" \
        "public-api: could not run (public-api: unknown crate)"
}

case_tool_absent() {
    run_report "$1" "$report_no_tool_bin" 0 ""
    report_ok "::warning title=public-api::could not run (cargo-public-api not installed)" \
        "public-api: could not run (cargo-public-api not installed)" not-run
}

case_no_summary_env() {
    rm -f "$REPORT_LOG" "$SUMMARY"
    OUT="$(PATH="$report_tool_bin:$SYSTEM_PATH" STUB_RC=0 \
        env -u GITHUB_STEP_SUMMARY bash "$1" 2>&1)"
    RC=$?
    [[ "$RC" -eq 0 && ! -e "$SUMMARY" ]] && check_ran
}

case_rejects_args() {
    rm -f "$REPORT_LOG"
    PATH="$report_tool_bin:$SYSTEM_PATH" bash "$1" extra >/dev/null 2>&1
    RC=$?
    [[ "$RC" -eq 2 ]] && ! check_ran
}

# Writes a copy of the wrapper with sed expression $2 applied to
# $REPORT_DIR/$1 and prints its path; fails when the expression changed
# nothing, so a stale mutation cannot pass as a caught one.
mutant() {
    local path="$REPORT_DIR/$1"
    if ! sed -E "$2" "$REPORT" >"$path" || cmp -s "$REPORT" "$path"; then
        echo "mutation '$2' did not apply" >&2
        return 1
    fi
    echo "$path"
}

# Runs case $2 against the real wrapper (must hold) and against the mutant
# built by sed expression $3 (must not).
assert_report_case() {
    local desc="$1" case_fn="$2" expr="$3" copy
    cp "$REPORT" "$REPORT_DIR/public-api-report.sh"
    if "$case_fn" "$REPORT_DIR/public-api-report.sh"; then
        pass "report: $desc"
    else
        fail "report: $desc: rc=$RC last='${LAST:-}' summary='${APPENDED:-}' out='$OUT'"
    fi
    if ! copy="$(mutant "$case_fn.sh" "$expr")"; then
        fail "report: $desc: control mutation did not apply"
    elif "$case_fn" "$copy"; then
        fail "report: $desc: control passed on a wrapper planted with '$expr'"
    else
        pass "report: $desc: control fails on the planted defect"
    fi
}

assert_report_case "check exiting 0 gives the clean notice" case_clean \
    's/report notice "public API baselines match"/report warning "public API baselines match"/'
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "drift for two crates gives one warning naming both, exit 0" case_drift \
    's/^exit 0$/exit "$rc"/'
assert_report_case "drift names every crate, not only the first" case_drift \
    "s/awk '!seen\[\\\$0\]\+\+/awk 'NR == 1/"
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "check exiting 2 gives could-not-run with its reason, exit 0" case_could_not_run \
    's/^exit 0$/exit "$rc"/'
assert_report_case "could-not-run carries the check's last stderr line" case_could_not_run \
    's/tail -n 1\)/head -n 1)/'
assert_report_case "cargo-public-api absent: could-not-run, the check never runs" case_tool_absent \
    's/^    if ! command -v cargo-public-api /    if false \&\& ! command -v cargo-public-api /'
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "drift plus unlisted crates names both groups" case_drift_unchecked \
    's/\$\{unchecked:\+; could not check \$unchecked\}//'
assert_report_case "a crate whose surface failed to list is named as unchecked" case_drift_unchecked \
    '/failed to list surface for/d'
assert_report_case "a crate with a machine-specific path is named as unchecked" case_drift_unchecked \
    '/machine-specific path in/d'
assert_report_case "the pinned cargo-public-api version runs the check" case_tool_version_match \
    's/1s\/\^cargo-public-api /1s\/^cargo-public-xx /'
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "another cargo-public-api version: could-not-run, the check never runs" case_tool_version_mismatch \
    's/^    if \[\[ "\$got" != "\$want" \]\]; then$/    if false; then/'
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "exactly one summary line is appended per run" case_clean \
    's/^( *)if ! printf .%s: %s\\n. "\$TITLE" "\$message" >>"\$GITHUB_STEP_SUMMARY"; then/\1printf "x\\n" >>"$GITHUB_STEP_SUMMARY"; &/'
# shellcheck disable=SC2016  # the sed expressions name the wrapper's own variables literally
assert_report_case "no GITHUB_STEP_SUMMARY: still exit 0, no summary file" case_no_summary_env \
    's#\$\{GITHUB_STEP_SUMMARY:-\}#${GITHUB_STEP_SUMMARY:-'"$SUMMARY"'}#'
assert_report_case "any argument is a usage error (exit 2)" case_rejects_args \
    's/^\[\[ \$# -eq 0 \]\] \|\| usage$/true/'

# --- wiring -----------------------------------------------------------------

# The check stays informational only while CI wires it that way and nothing
# local runs it as a gate. Each predicate walks the canonical block layout of
# the file it reads (two-space job keys, four-space job fields, six-space
# step items) and fails closed when that layout is not where it expects it,
# so a reformatted file reads as a failure rather than a pass. Each holds on
# the real tree and fails on a copy derived from it with one defect planted.
CI_WORKFLOW="$REPO_ROOT/.github/workflows/ci.yml"
PRE_COMMIT_CONFIG="$REPO_ROOT/.pre-commit-config.yaml"
# The report step, exactly: it runs even after an earlier step failed and
# hands the wrapper the pinned tool version.
# shellcheck disable=SC2016  # the workflow's own expression syntax, literally
REPORT_STEP_TAIL=(
    '        if: ${{ !cancelled() }}'
    '        env:'
    '          PUBLIC_API_TOOL_VERSION: ${{ steps.pins.outputs.version }}'
    '        run: bash scripts/public-api-report.sh'
)
# A line that runs the public-API check, directly or through the registry.
PUBLIC_API_RUN_RE='scripts/public-api(-report)?\.sh|test-gate\.sh[[:space:]]+public-api'
# The retired hook id and leg script, spelled in two pieces so a repo-wide
# search for either name finds nothing, this file included.
RETIRED_HOOK_ID="public-api-""baseline"
RETIRED_LEG="public-api-pre""-push"

# Lines of CI job $2 in workflow $1, minus whole-line comments and blanks.
ci_job_block() {
    awk -v head="  $2:" '
        $0 == head { in_job = 1; next }
        in_job && /^  [A-Za-z0-9_-]+:$/ { exit }
        in_job && !/^[[:space:]]*(#.*)?$/ { print }
    ' "$1"
}

# Holds when the `public-api` job sets job-level `continue-on-error: true`
# exactly once, has no job-level `if:`, and its last step is exactly a
# `name:` line followed by the REPORT_STEP_TAIL lines.
public_api_job_informational() {
    local job last
    job="$(ci_job_block "$1" public-api)"
    [[ -n "$job" ]] || return 1
    [[ "$(grep -c '^    continue-on-error:' <<<"$job")" -eq 1 ]] || return 1
    grep -qx '    continue-on-error: true' <<<"$job" || return 1
    ! grep -q '^    if:' <<<"$job" || return 1
    last="$(awk '/^      - / { buf = "" } { buf = buf $0 "\n" } END { printf "%s", buf }' <<<"$job")"
    [[ "$(sed -n 1p <<<"$last")" =~ ^"      - name: ".+$ ]] || return 1
    [[ "$(sed -n '2,$p' <<<"$last")" == "$(printf '%s\n' "${REPORT_STEP_TAIL[@]}")" ]]
}

# Holds when the `required` job has one block-style `needs:` list of bare
# job names, at least one, none of them `public-api`. Any other shape of the
# list fails closed.
required_skips_public_api() {
    local job
    job="$(ci_job_block "$1" required)"
    [[ -n "$job" ]] || return 1
    awk '
        /^    needs:$/ { if (seen) bad = 1; seen = 1; in_list = 1; next }
        /^    needs:/ { bad = 1; next }
        in_list && /^      - / {
            if ($0 !~ /^      - [a-z0-9-]+$/) bad = 1
            if ($0 == "      - public-api") hit = 1
            n++
            next
        }
        in_list && /^     / { bad = 1; next }
        in_list { in_list = 0 }
        END { exit !(seen && !bad && n > 0 && !hit) }
    ' <<<"$job"
}

# Holds when every job the `required` job needs is present in workflow $1
# and none of their blocks runs the public-API check. An empty or missing
# needs list fails closed.
required_needs_do_not_run_public_api() {
    local needs name block
    needs="$(ci_job_block "$1" required | awk '
        /^    needs:$/ { in_list = 1; next }
        in_list && /^      - / { sub(/^      - /, ""); print; next }
        in_list { exit }
    ')"
    [[ -n "$needs" ]] || return 1
    while IFS= read -r name; do
        block="$(ci_job_block "$1" "$name")"
        [[ -n "$block" ]] || return 1
        ! grep -qE "$PUBLIC_API_RUN_RE" <<<"$block" || return 1
    done <<<"$needs"
}

# Holds when pre-commit config $1 still carries this self-test's own hook
# (so it is the real config, not an empty file), names neither the retired
# hook id nor the retired leg script anywhere, and no hook entry runs the
# public-API check.
precommit_has_no_public_api_hook() {
    [[ -f "$1" ]] || return 1
    grep -qx '        entry: bash scripts/test-gate.test.sh' "$1" || return 1
    ! grep -qF -e "$RETIRED_HOOK_ID" -e "$RETIRED_LEG" "$1" || return 1
    ! grep -qE "^[[:space:]]*entry:.*($PUBLIC_API_RUN_RE)" "$1"
}

# Holds when the pre-push lane commands are exactly the cargo steps of the
# debug-lanes job in workflow $1, each over every `args:` row of its matrix
# that carries --no-default-features, in order; no such row or step fails
# closed.
gate_runs_ci_reduced_lanes() {
    local job lanes steps step lane want=""
    job="$(ci_job_block "$1" debug-lanes)"
    lanes="$(sed -nE 's/^            args: (.*--no-default-features.*)$/\1/p' <<<"$job")"
    steps="$(sed -nE 's/^        run: (cargo .*)$/\1/p' <<<"$job")"
    [[ -n "$lanes" && -n "$steps" ]] || return 1
    while IFS= read -r step; do
        while IFS= read -r lane; do
            # shellcheck disable=SC2016 # the workflow's own expression syntax, literally
            want+="${step/'${{ matrix.args }}'/$lane}"$'\n'
        done <<<"$lanes"
    done <<<"$steps"
    [[ "$want" == "$PRE_PUSH_LANES"$'\n' ]]
}

# Holds when the scripts/ dir under root $1 exists and lacks the retired leg.
retired_leg_absent() {
    [[ -d "$1/scripts" && ! -e "$1/scripts/$RETIRED_LEG.sh" ]]
}

WIRING_DIR="$TMP/wiring"
mkdir -p "$WIRING_DIR"

# Writes file $2 with sed expression $3 applied to $WIRING_DIR/$1 and prints
# its path; fails when the expression changed nothing, so a stale plant
# cannot pass as a caught one.
planted() {
    local path="$WIRING_DIR/$1"
    if ! sed -E "$3" "$2" >"$path" || cmp -s "$2" "$path"; then
        echo "plant '$3' did not apply" >&2
        return 1
    fi
    echo "$path"
}

# Runs predicate $2 on $3 (must hold), then on the copy of $3 planted with
# each remaining sed expression (each must fail).
assert_wiring() {
    local desc="$1" predicate="$2" real="$3" expr copy
    shift 3
    if "$predicate" "$real"; then
        pass "wiring: $desc"
    else
        fail "wiring: $desc: does not hold on ${real#"$REPO_ROOT"/}"
    fi
    for expr in "$@"; do
        if ! copy="$(planted "$predicate.yml" "$real" "$expr")"; then
            fail "wiring: $desc: plant did not apply: $expr"
        elif "$predicate" "$copy"; then
            fail "wiring: $desc: holds on a copy planted with '$expr'"
        else
            pass "wiring: $desc: fails on a copy planted with '$expr'"
        fi
    done
}

assert_wiring "the CI public-api job continues on error and ends by running the wrapper" \
    public_api_job_informational "$CI_WORKFLOW" \
    '/^    continue-on-error: true$/d' \
    's#^        run: bash scripts/public-api-report\.sh$#        run: bash scripts/public-api.sh --check all#' \
    's#^        run: bash scripts/public-api-report\.sh$#&\n      - run: "true"#' \
    's/^  public-api:$/  public-api-report:/' \
    '/^        if: \$\{\{ !cancelled\(\) \}\}$/d' \
    's/^        if: \$\{\{ !cancelled\(\) \}\}$/        if: always()/' \
    's/^        if: \$\{\{ !cancelled\(\) \}\}$/&\n        timeout-minutes: 5/' \
    '/^          PUBLIC_API_TOOL_VERSION: /d' \
    's/^    continue-on-error: true$/&\n    if: false/'

assert_wiring "the required job does not depend on the public-api job" \
    required_skips_public_api "$CI_WORKFLOW" \
    's/^      - internal-ids$/&\n      - public-api/' \
    's/^      - internal-ids$/      - "public-api"/' \
    's/^    needs:$/    needs: [check]/'

assert_wiring "no job the required job needs runs the public-API check" \
    required_needs_do_not_run_public_api "$CI_WORKFLOW" \
    's#^        run: bash scripts/check-internal-ids\.test\.sh$#&\n      - run: bash scripts/public-api.sh --check all#' \
    's#^        run: bash scripts/check-internal-ids\.test\.sh$#&\n      - run: bash scripts/test-gate.sh public-api#' \
    's#^        run: bash scripts/check-internal-ids\.test\.sh$#&\n      - run: bash scripts/public-api-report.sh#' \
    's/^      - internal-ids$/&\n      - no-such-job/' \
    '/^    needs:$/,/^    steps:$/{/^      - /d}'

assert_wiring "no pre-commit hook runs the public-API check" \
    precommit_has_no_public_api_hook "$PRE_COMMIT_CONFIG" \
    "s/^      - id: test-gate-self-test\$/      - id: $RETIRED_HOOK_ID\\n&/" \
    "s#^        entry: bash scripts/test-gate\\.test\\.sh\$#&\\n        args: [scripts/$RETIRED_LEG.sh]#" \
    '/^        entry: bash scripts\/test-gate\.test\.sh$/d' \
    's#^        entry: bash scripts/test-gate\.sh pre-push$#        entry: bash scripts/test-gate.sh public-api#' \
    's#^        entry: bash scripts/test-gate\.sh pre-push$#        entry: bash scripts/public-api.sh --check all#'

assert_wiring "pre-push lints and tests exactly the reduced-feature lanes CI's debug-lanes job does" \
    gate_runs_ci_reduced_lanes "$CI_WORKFLOW" \
    's/^            args: -p routectl-auth --no-default-features$/&\n          - name: x\n            args: -p routectl-auth --no-default-features --features x/' \
    '/^            args: -p routectl-providers --no-default-features --features gemini$/d' \
    's/^        run: cargo test \$\{\{ matrix\.args \}\}$/& --release/' \
    '/^        run: cargo test \$\{\{ matrix\.args \}\}$/d' \
    's/^  debug-lanes:$/  debug-lane:/'

if retired_leg_absent "$REPO_ROOT"; then
    pass "wiring: the retired pre-push leg script is gone"
else
    fail "wiring: scripts/$RETIRED_LEG.sh exists"
fi
mkdir -p "$WIRING_DIR/root/scripts"
touch "$WIRING_DIR/root/scripts/$RETIRED_LEG.sh"
if retired_leg_absent "$WIRING_DIR/root"; then
    fail "wiring: the retired-leg check holds on a root that carries the script"
else
    pass "wiring: the retired-leg check fails on a root that carries the script"
fi
if retired_leg_absent "$WIRING_DIR/no-such-root"; then
    fail "wiring: the retired-leg check holds on a root with no scripts dir"
else
    pass "wiring: the retired-leg check fails closed on a root with no scripts dir"
fi

if ((fails)); then
    echo "test-gate.test.sh: $fails failure(s)" >&2
    exit 1
fi
echo "test-gate.test.sh: all assertions passed"
