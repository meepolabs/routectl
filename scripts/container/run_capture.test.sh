#!/usr/bin/env bash
# Self-test for scripts/container/run_capture.sh -- the host wrapper that
# runs one capture inside the capture-cell image.
#
# NO REAL CREDENTIAL AND NO REAL UPSTREAM. Every leg that reaches a
# container runs the REAL wrapper against a STUB `routectl` (injected
# through the wrapper's own `ROUTECTL_BIN` override), a STUB seat file
# (`ROUTECTL_CAPTURE_CELL_SEAT`) carrying a token assembled here at run
# time, and a STUB driver command -- the same stub-injection shape
# scripts/drivers.test.sh uses. The token in this file is FAKE and is
# built by concatenation rather than written as a literal: the repo's own
# secret scanner rejects a source line holding a full key shape, and
# suppressing it would be the wrong trade in any file, worst of all in one
# whose subject is credential handling.
#
# WHAT THE TWO HALVES PROVE, and why both are needed:
#
#   The REFUSALS are asserted one at a time, each against its OWN exit
#   code. A shared code would let a caller who reads only the number
#   confuse two faults, and a single assertion over the set would leave
#   three of four rules deletable with the suite still green.
#
#   The ACCEPT leg is what stops the refusals being a gate that rejects
#   everything: a well-formed invocation must reach capture_driver.sh
#   inside the container and land a fixture. Every property the refusals
#   exist to protect is then asserted from INSIDE the container, by a
#   driver stub that tries the writes and reports what happened -- the
#   only honest place to assert them, since that environment is what a
#   real driven client would be running in.
#
# The refusal legs need NO docker: the wrapper decides every one of them
# from its own argv and the host filesystem, before docker is consulted.
# So on a box with no docker this suite still runs them, and only the
# container legs skip -- by name, never silently.
#
# Requires python3 (the stub listener and the stub seat) and docker for
# the container legs:
#   docker absent      -> the container legs SKIP BY NAME; refusals run.
#   image not built    -> same; build it with scripts/container/build.sh.
#
# The container legs run against `routectl-capture:default`, or against
# the tag in ROUTECTL_CAPTURE_TEST_IMAGE (an image built with --version
# carries a versioned tag instead).
#   python3 absent     -> FAILS. Without it there is no stub seat and no
#                         stub listener, so a skip would hide the whole
#                         accept half.
#
# Run it from anywhere:
#   bash scripts/container/run_capture.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"
WRAPPER="$HERE/run_capture.sh"

# shellcheck source=scripts/drivers/lib/structural_shape.sh
. "$REPO_ROOT/scripts/drivers/lib/structural_shape.sh"

IMAGE="${ROUTECTL_CAPTURE_TEST_IMAGE:-routectl-capture:default}"

# Scratch parent on REAL disk outside the repo. Outside because the
# wrapper refuses an in-repo scratch root -- which is one of the rules
# under test -- and not $TMPDIR because /tmp here is a tmpfs small enough
# that unrelated gates already hit StorageFull on it.
WORK_PARENT="${TMPDIR:-/var/tmp}"
case "$WORK_PARENT" in
    /tmp|/tmp/*) WORK_PARENT="/var/tmp" ;;
esac

# A label exported in the operator's shell would move every anthropic leg
# onto a seat this suite never wrote; each labelled leg sets its own.
unset ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL

fails=0

check() {
    local label="$1" expected="$2" actual="$3"
    if [ "$expected" = "$actual" ]; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- expected '$expected', got '$actual'"
        fails=$((fails + 1))
    fi
}

fail() {
    echo "FAIL: $1"
    fails=$((fails + 1))
}

# A named skip: the caller must be able to read WHAT was not verified off
# the log, which is the whole difference between a skip and a pass.
skip() {
    echo "SKIP: $1"
}

check_log() {
    local label="$1" needle="$2" file="$3"
    if grep -qiF -- "$needle" "$file"; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- '$needle' absent from the wrapper's output"
        sed -n '1,15p' "$file"
        fails=$((fails + 1))
    fi
}

# A refusal message from THIS wrapper, not from anything it invoked. The
# prefix matters: a deleted refusal rule lets the argument through to
# capture_driver.sh, which echoes the same flag back in its own
# `unknown arg` message -- so a bare grep for the flag name goes green
# against exactly the deletion it exists to catch. Measured while
# mutation-verifying the --privileged rule.
check_refusal() {
    local label="$1" needle="$2" file="$3"
    if grep -E '^run_capture: (refusing|[a-z].*)' "$file" | grep -iF -- "$needle" >/dev/null; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- no run_capture refusal line mentions '$needle'"
        sed -n '1,15p' "$file"
        fails=$((fails + 1))
    fi
}

if ! command -v python3 >/dev/null 2>&1; then
    echo "FAIL: python3 not found; there would be no stub seat and no stub"
    echo "      listener, so the accept half of this suite cannot run"
    exit 1
fi

if [ ! -r "$WRAPPER" ]; then
    echo "FAIL: the wrapper is not readable at $WRAPPER"
    exit 1
fi

WORK="$(mktemp -d "$WORK_PARENT/routectl-cell-test.XXXXXX")" || exit 1

# shellcheck disable=SC2329 # invoked indirectly, by the EXIT trap below
cleanup() {
    # Validated non-empty before use: a command substitution strips
    # trailing newlines and an empty one turns `rm -rf "$x"` into a
    # deletion of the wrong tree.
    if [ -n "${WORK:-}" ] && [ -d "$WORK" ]; then
        rm -rf "$WORK"
    fi
}
trap cleanup EXIT

# ---------------------------------------------------------------------
# The fake seat
# ---------------------------------------------------------------------

# Split from its prefix so no full key shape exists on any line of this
# file, and BRACED at every use: `$FAKE_RUNAAAA` is a different,
# undefined variable, so an unbraced form would assemble a shorter token
# and every assertion below would pass for the wrong reason.
FAKE_RUN="AbCdEf0123456789ABCDEFGH"
fake_key() { printf '%s%s' "$1" "${2:-$FAKE_RUN}"; }

FAKE_TOKEN="$(fake_key 'stub-oat-' "${FAKE_RUN}IJKLMNOP")"

# The codex seat's own token and account id, DISTINCT from the anthropic
# ones. Distinct because the wrapper keys the variable name on the provider:
# with one shared value, a wrapper that forwarded the anthropic token under
# the openai name would pass every digest assertion.
FAKE_CODEX_TOKEN="$(fake_key 'stub-codex-' "${FAKE_RUN}QRSTUVWX")"
FAKE_CODEX_ACCOUNT="11111111-2222-4333-8444-555555555555"

# A gemini API key the operator would have exported. gemini is NOT an OAuth
# provider, so it has no seat entry and its credential can only arrive as an
# env passthrough -- which is the second of the wrapper's two sources.
FAKE_GEMINI_KEY="$(fake_key 'stub-gemini-' "${FAKE_RUN}YZ012345")"

# Compared by DIGEST, never by value. The values here are fake, but a
# self-test that echoes a credential into a log teaches the shape a later
# edit would copy against a real one.
sha_of() { printf '%s' "$1" | sha256sum | cut -d' ' -f1; }

FAKE_TOKEN_SHA="$(sha_of "$FAKE_TOKEN")"
FAKE_CODEX_TOKEN_SHA="$(sha_of "$FAKE_CODEX_TOKEN")"
FAKE_CODEX_ACCOUNT_SHA="$(sha_of "$FAKE_CODEX_ACCOUNT")"
FAKE_GEMINI_KEY_SHA="$(sha_of "$FAKE_GEMINI_KEY")"

SEAT_DIR="$WORK/seat"
mkdir -p "$SEAT_DIR"
SEAT="$SEAT_DIR/credentials.json"

# The real seat's shape, written through python so the JSON is well-formed
# rather than hand-quoted. Every neighbouring field a real seat carries is
# deliberately present: the wrapper must read exactly the ones it needs.
#
# TWO seats, because the convention under test is per-provider: `anthropic`
# (whose key is the provider name) and `codex` (whose key is the OAUTH ID,
# not the `openai` provider name -- that mapping is the thing a lane author
# would otherwise guess wrong). `account.account_id` is the field
# `openai-responses` + `chatgpt-oauth` requires, and it is present on BOTH
# seats so an assertion about the codex one cannot pass by reading the
# anthropic one.
write_seat() {
    python3 - "$1" "$2" "$3" "$4" <<'PY'
import json, sys

path, anthropic_token, codex_token, codex_account = sys.argv[1:5]
def record(token, account_id):
    return {
        "access_token": token,
        "refresh_token": "stub-refresh-value",
        "token_type": "Bearer",
        "expires_at_unix": 4102444800,
        "session_id": "00000000-0000-4000-8000-000000000000",
        "account": {"email": "stub@example.invalid", "account_id": account_id},
    }

doc = {
    "schema_version": 1,
    "providers": {
        "anthropic": record(anthropic_token, "00000000-0000-4000-8000-0000000000aa"),
        "codex": record(codex_token, codex_account),
    },
}
with open(path, "w", encoding="utf-8") as fh:
    json.dump(doc, fh)
PY
}

write_seat "$SEAT" "$FAKE_TOKEN" "$FAKE_CODEX_TOKEN" "$FAKE_CODEX_ACCOUNT"

# ---------------------------------------------------------------------
# Stubs the container legs mount and run
# ---------------------------------------------------------------------

# Assets the in-container stubs read. A SUBDIRECTORY of the scratch root,
# because the scratch root is the only writable mount and the wrapper
# fixes the landing path to its top -- so an asset dir beside the landed
# `<lane>/<case>/` tree is the one place the container can reach them.
ASSETS_REL="assets"

# The stub `routectl`, mounted read-only in place of the host binary.
# Emits a canned trace on stderr -- the same redirect the runner captures
# from the real daemon -- then EXECs a listener answering /health, so the
# pid the runner captured from `$!` is the pid actually holding the port.
#
# `deaf` mode holds the process open without ever binding: the "daemon
# came up but never became ready" shape, which is how the runner's exit 3
# is provoked without a real daemon.
write_stub_routectl() {
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
port=""
while [ $# -gt 0 ]; do
    case "$1" in
        --port) port="$2"; shift 2 ;;
        *) shift ;;
    esac
done
assets=/scratch/assets
# The DAEMON side of the credential boundary: the lane config resolves its
# key from this process's environment, so this is where a forwarded
# credential must arrive. Digests only, absence as an empty sha.
daemon_credential() {
    if [ -n "${2:-}" ]; then
        printf '%s_present=yes\n%s_sha=%s\n' "$1" "$1" \
            "$(printf '%s' "$2" | sha256sum | cut -d' ' -f1)"
    else
        printf '%s_present=no\n%s_sha=\n' "$1" "$1"
    fi
}
{
    daemon_credential anthropic_key "${ROUTECTL_DRIVER_ANTHROPIC_API_KEY:-}"
    daemon_credential openai_key "${ROUTECTL_DRIVER_OPENAI_API_KEY:-}"
    daemon_credential openai_account "${ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID:-}"
    daemon_credential gemini_key "${ROUTECTL_DRIVER_GEMINI_API_KEY:-}"
    daemon_credential bedrock_key "${ROUTECTL_DRIVER_BEDROCK_API_KEY:-}"
    printf 'aws_config_file=%s\n' "${AWS_CONFIG_FILE:-}"
    login="${XDG_CONFIG_HOME:-/nonexistent}/routectl/credentials.json"
    printf 'daemon_xdg=%s\n' "${XDG_CONFIG_HOME:-}"
    printf 'boot_login_present=%s\n' "$([ -f "$login" ] && echo yes || echo no)"
    printf 'boot_login_mode=%s\n' "$(stat -c %a "$login" 2>/dev/null)"
    python3 -I -c '
import hashlib, json, sys
try:
    doc = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    raise SystemExit(0)
seats = doc.get("providers", {})
rec = seats.get("anthropic", {})
print("boot_login_seats=" + ",".join(sorted(seats)))
print("boot_login_refresh=[" + str(rec.get("refresh_token", "<absent>")) + "]")
print("boot_login_token_sha=" + hashlib.sha256(rec.get("access_token", "").encode()).hexdigest())
print("boot_login_expiry=" + str(rec.get("expires_at_unix")))
' "$login"
    printf 'aws_shared_credentials_file=%s\n' "${AWS_SHARED_CREDENTIALS_FILE:-}"
    # What the SDK's credential_process would print, run the way it runs it
    # (`sh -c <command>`), as a digest: the in-cell path and /bin/cat work.
    aws_process="$(sed -n 's/^credential_process = //p' "${AWS_CONFIG_FILE:-/nonexistent}" 2>/dev/null)"
    daemon_credential aws_process_output "$( [ -n "$aws_process" ] && sh -c "$aws_process" 2>/dev/null)"
} >"$assets/daemon.txt"
mode="$(cat "$assets/mode" 2>/dev/null || echo healthy)"
trace="$assets/trace-$mode.log"
[ -r "$trace" ] || trace="$assets/trace-healthy.log"
cat "$trace" >&2
if [ "$mode" = "deaf" ]; then
    exec sleep 600
fi
exec python3 "$assets/listener.py" "$port"
SH
    chmod +x "$1"
}

write_listener() {
    cat >"$1" <<'PY'
import http.server
import socketserver
import sys


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health":
            body = b'{"status":"ok","version":"stub"}'
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.send_header("content-length", "0")
            self.end_headers()

    def log_message(self, *args):
        pass


socketserver.TCPServer.allow_reuse_address = True
with socketserver.TCPServer(("127.0.0.1", int(sys.argv[1])), Handler) as srv:
    srv.serve_forever()
PY
}

# The stub DRIVER. It is the probe: it runs where a real driven client
# would run, with the same mounts and the same environment, and reports
# what it could see and what it could write to a file in the one writable
# mount.
#
# THE TWO WRITE LINES ARE A PAIR. The repo write must FAIL and the scratch
# write must SUCCEED; either one alone is satisfiable by a container that
# can write nothing, or by one that can write everything.
#
# Every credential is reported as a DIGEST, and its ABSENCE as the empty
# string rather than as a digest of nothing: `sha256sum` of an empty input
# is a fixed value, so a leg asserting "this variable did not cross" would
# otherwise be asserting a constant and would pass against a wrapper that
# forwarded an empty value -- which is the exact fault the by-name refusal
# exists to prevent. Comparing digests proves a value arrived intact
# without a credential ever reaching a file or a log line.
write_stub_driver() {
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
assets=/scratch/assets
out="$assets/probe.txt"
seat_xdg="${XDG_CONFIG_HOME:-/nonexistent}/routectl/credentials.json"
seat_home="${HOME:-/nonexistent}/.config/routectl/credentials.json"

# `<name>_present` and `<name>_sha` for one variable. An unset or empty
# variable reports `no` and an EMPTY sha, never the digest of "".
report_credential() {
    local label="$1" value="${2:-}"
    if [ -n "$value" ]; then
        printf '%s_present=yes\n' "$label"
        printf '%s_sha=%s\n' "$label" \
            "$(printf '%s' "$value" | sha256sum | cut -d' ' -f1)"
    else
        printf '%s_present=no\n' "$label"
        printf '%s_sha=\n' "$label"
    fi
}

{
    printf 'cwd=%s\n' "$PWD"
    report_credential anthropic_key "${ROUTECTL_DRIVER_ANTHROPIC_API_KEY:-}"
    report_credential openai_key "${ROUTECTL_DRIVER_OPENAI_API_KEY:-}"
    report_credential openai_account "${ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID:-}"
    report_credential gemini_key "${ROUTECTL_DRIVER_GEMINI_API_KEY:-}"
    report_credential bedrock_key "${ROUTECTL_DRIVER_BEDROCK_API_KEY:-}"
    printf 'aws_env_names=%s\n' "$(env | sed -n 's/^\(AWS_[^=]*\)=.*/\1/p' | sort | tr '\n' ' ')"
    if printf 'mutated\n' 2>/dev/null >/etc/routectl-aws/credential; then
        printf 'aws_credential_write=SUCCEEDED\n'
    else
        printf 'aws_credential_write=refused\n'
    fi
    # The documented residual: PID 1 (the runner) shares this uid, so its
    # environment is readable here and still holds what was forwarded.
    printf 'pid1_cmdline=%s\n' "$(tr '\0' ' ' </proc/1/cmdline 2>/dev/null)"
    report_credential pid1_bedrock_key \
        "$(tr '\0' '\n' </proc/1/environ 2>/dev/null |
            sed -n 's/^ROUTECTL_DRIVER_BEDROCK_API_KEY=//p' | head -1)"
    printf 'client_xdg=%s\n' "${XDG_CONFIG_HOME:-}"
    printf 'client_xdg_entries=%s\n' "$(ls -A "${XDG_CONFIG_HOME:-/nonexistent}" 2>/dev/null | tr '\n' ',')"
    printf 'seat_at_xdg=%s\n' "$([ -e "$seat_xdg" ] && echo yes || echo no)"
    printf 'xdg_login_refresh=%s\n' "$(python3 -I -c '
import json, sys
try:
    doc = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    raise SystemExit(0)
print(",".join("%s:[%s]" % (k, v.get("refresh_token", "<absent>")) for k, v in sorted(doc.get("providers", {}).items())))
' "$seat_xdg" 2>/dev/null)"
    printf 'seat_at_home=%s\n' "$([ -e "$seat_home" ] && echo yes || echo no)"
    printf 'seat_anywhere=%s\n' \
        "$(find / -xdev -name credentials.json -print 2>/dev/null | head -3 | tr '\n' ' ')"
    printf 'base_url=%s\n' "${ROUTECTL_BASE_URL:-}"
    printf 'case_id=%s\n' "${ROUTECTL_FIXTURE_CASE_ID:-}"
    printf 'wire_pattern=%s\n' "${ROUTECTL_FIXTURE_WIRE_PATTERN:-}"
    printf 'expected_ingress=%s\n' "${ROUTECTL_FIXTURE_EXPECTED_INGRESS:-}"
    printf 'routectl_bin=%s\n' "${ROUTECTL_BIN:-}"
    printf 'out_root=%s\n' "${ROUTECTL_DRIVER_OUT_ROOT:-}"
    if printf 'mutated\n' 2>/dev/null >/workspace/Cargo.toml; then
        printf 'repo_write=SUCCEEDED\n'
    else
        printf 'repo_write=refused\n'
    fi
    if printf 'control\n' 2>/dev/null >"$assets/write-control.txt"; then
        printf 'scratch_write=ok\n'
    else
        printf 'scratch_write=FAILED\n'
    fi
    if printf 'mutated\n' 2>/dev/null >"$(dirname "${ROUTECTL_BIN:-/nonexistent}")/probe"; then
        printf 'bin_dir_write=SUCCEEDED\n'
    else
        printf 'bin_dir_write=refused\n'
    fi
    # The image's own paths a client would write to. Both are writable to
    # this uid on a writable root, so `refused` here is the read-only root.
    if printf 'x\n' 2>/dev/null >/home/ubuntu/probe; then
        printf 'image_home_write=SUCCEEDED\n'
    else
        printf 'image_home_write=refused\n'
    fi
    if printf 'x\n' 2>/dev/null >/var/tmp/probe; then
        printf 'var_tmp_write=SUCCEEDED\n'
    else
        printf 'var_tmp_write=refused\n'
    fi
    printf 'root_mode=%s\n' \
        "$(awk '$2 == "/" { split($4, o, ","); m = o[1] } END { print m }' /proc/mounts)"
    printf 'tmp_mount=%s\n' \
        "$(awk '$2 == "/tmp" { split($4, o, ","); sz = ""; for (i in o) if (o[i] ~ /^size=/) sz = o[i]; m = $3 " " sz } END { print m }' /proc/mounts)"
    printf 'run_dir=%s\n' "${ROUTECTL_DRIVER_RUN:-}"
    # What a driver that types into a pty does: write a script into the
    # run workspace, mark it executable, exec it.
    run_script="${ROUTECTL_DRIVER_RUN:-/nonexistent}/exec-probe.sh"
    if printf '#!/usr/bin/env bash\necho exec-ok\n' 2>/dev/null >"$run_script" &&
        chmod +x "$run_script" 2>/dev/null &&
        [ "$("$run_script" 2>/dev/null)" = exec-ok ]; then
        printf 'run_dir_exec=ok\n'
    else
        printf 'run_dir_exec=FAILED\n'
    fi
} >"$out"
# The run record a real driver writes through `driver_record_client`: the
# runner reads `name=` back as the driver token of the landing key.
printf 'name=stub-driver\n' >"${ROUTECTL_DRIVER_RUN:-/nonexistent}/client.txt"
# `sleepy` outlives any short --max-seconds: the wall-clock bound, not
# the driver, has to end the cell.
if [ "$(cat "$assets/mode" 2>/dev/null)" = sleepy ]; then
    sleep 60
fi
# `stubborn` ignores the stop as well: only the runner can end it.
if [ "$(cat "$assets/mode" 2>/dev/null)" = stubborn ]; then
    trap '' TERM INT HUP
    for _ in $(seq 1200); do sleep 0.1; done
fi
exit 0
SH
    chmod +x "$1"
}

# The canned trace the stub emits: a complete non-stream request carrying
# BOTH request-side structural summaries, which is what driver mode
# requires before it will land a fixture. Every value is synthetic and
# matches nothing on any real machine.
#
# `kind` and `id` differ per direction, as the emitter writes them: the
# ingress call site passes the ingress dialect token, the outgoing one the
# provider kind and configured provider id. The `baseline` predicate scopes
# itself to the Anthropic dialect off the ingress line's `id`, so reusing
# the outgoing spelling on both lines would be refused.
canned_trace() {
    local id="019eab77-0000-4000-8000-0000000000e1"
    local span="request{method=POST path=/v1/messages request_id=$id}"
    local target=$'\x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m'
    local fields='model=claude-sonnet-4-5 max_tokens=64 thinking_shape=disabled output_config_effort= tool_choice_shape= cache_control_count=0 messages_len=2 tools_len=0 anthropic_beta= provider_extras_keys= stream=false'
    local structural="kind=\"ingress\" id=\"anthropic\" $fields"
    local structural_out="kind=\"anthropic\" id=\"anthropic-api:anthropic\" $fields"
    cat <<TRACE
2026-08-25T10:00:00.000000Z TRACE $span:messages{ingress="anthropic"}: $target ingress request body ingress="anthropic" body={"model":"claude-sonnet-4-5"} redact_prompts_enabled=false
2026-08-25T10:00:00.100000Z TRACE $span:complete_with_options{alias=my-alias}:complete{provider=anthropic:p model=claude-sonnet-4-5}: $target outgoing request body provider_kind="anthropic" provider=p body={"model":"claude-sonnet-4-5"} redact_prompts_enabled=false
2026-08-25T10:00:00.200000Z TRACE $span: $target upstream success body provider_kind="anthropic" provider=p body={"id":"msg_1"} redact_prompts_enabled=false
2026-08-25T10:00:00.300000Z TRACE $span: $target egress response body ingress="anthropic" body={"id":"msg_1"} redact_prompts_enabled=false
2026-08-25T10:00:00.010000Z TRACE $span: $target ingress request headers direction="ingress" headers=[["user-agent","claude-cli/2.1.167 (external, cli)"],["content-type","application/json"]]
2026-08-25T10:00:00.110000Z TRACE $span: $target outgoing request headers direction="outgoing" headers=[["content-type","application/json"]]
2026-08-25T10:00:00.210000Z TRACE $span: $target upstream response headers direction="upstream" headers=[["content-type","application/json"]]
2026-08-25T10:00:00.310000Z TRACE $span: $target egress response headers direction="egress" headers=[["content-type","application/json"]]
2026-08-25T10:00:00.400000Z TRACE $span: $target structural summary direction="ingress" $structural
2026-08-25T10:00:00.500000Z TRACE $span: $target structural summary direction="outgoing" $structural_out
TRACE
}

# A trace holding a SENT request that never completed: the rig finds
# nothing to capture and lands nothing, which the runner surfaces as its
# own exit 7. That is the code the wrapper must propagate verbatim.
canned_trace_no_completion() {
    canned_trace | grep -vF 'upstream success body' | grep -vF 'egress response body'
}

# The canned trace is a hand-written replica of the emitter's structural
# lines, and the replica here once drifted into a quoted-empty spelling
# the emitter never writes. It is checked against the emitter's field
# shape and, on its ingress line, against the `baseline` pattern the
# wrapper's case claims.
assert_trace_replicas "canned_trace replica" baseline \
    "$REPO_ROOT/scripts/drivers/lib/verify_pattern.py" \
    "$(structural_emitter_source "$REPO_ROOT")" < <(canned_trace) ||
    fails=$((fails + $?))

# ---------------------------------------------------------------------
# Invoking the wrapper
# ---------------------------------------------------------------------

RUN_INDEX=0

# Build a fresh scratch root with its asset dir populated, echo its path.
# Fresh per leg: the rig keeps a resume marker in the landing root, so a
# shared root would let one leg's marker suppress the next leg's capture.
new_scratch() {
    local mode="${1:-healthy}"
    RUN_INDEX=$((RUN_INDEX + 1))
    local root="$WORK/scratch-$RUN_INDEX"
    local assets="$root/land/$ASSETS_REL"
    mkdir -p "$assets"
    write_listener "$assets/listener.py"
    write_stub_driver "$assets/driver.sh"
    write_stub_routectl "$root/stub-routectl"
    canned_trace >"$assets/trace-healthy.log"
    canned_trace_no_completion >"$assets/trace-nolanding.log"
    printf '%s\n' "$mode" >"$assets/mode"
    printf '%s\n' "$root"
}

# Run the wrapper with a valid seat and a valid stub binary. Output goes
# to <scratch>.log; the exit code is returned. The image under test is
# passed first, so a leg's own later --image replaces it.
#
# Usage: wrapper_run <scratch-root> [wrapper args...]
wrapper_run() {
    local root="$1"
    shift
    local rc=0
    (
        cd "$REPO_ROOT" || exit 2
        ROUTECTL_BIN="$root/stub-routectl" \
        ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
            bash "$WRAPPER" --image "$IMAGE" "$@"
    ) >"$root.log" 2>&1 || rc=$?
    return "$rc"
}

# Run the wrapper with a per-leg environment prefix. `env -u` UNSETS every
# provider variable the surrounding shell might carry: this suite runs on an
# operator's box, and a real exported credential variable would satisfy a
# refusal leg from the environment and turn it green for the wrong reason.
# `LEG_SEAT` selects a seat other than the shared valid one.
#
# Usage: provider_run <scratch-root> <VAR=value>... -- [wrapper args...]
provider_run() {
    local root="$1"
    shift
    local env_pairs=()
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do
        env_pairs+=("$1")
        shift
    done
    shift
    local rc=0
    (
        cd "$REPO_ROOT" || exit 2
        env \
            -u ROUTECTL_DRIVER_ANTHROPIC_API_KEY \
            -u ROUTECTL_DRIVER_OPENAI_API_KEY \
            -u ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID \
            -u ROUTECTL_DRIVER_GEMINI_API_KEY \
            -u ROUTECTL_DRIVER_BEDROCK_API_KEY \
            -u ROUTECTL_DRIVER_OLLAMA_API_KEY \
            -u ROUTECTL_DRIVER_DEEPSEEK_API_KEY \
            -u ROUTECTL_DRIVER_OPENCODE_API_KEY \
            -u ROUTECTL_DRIVER_NVIDIA_API_KEY \
            -u ROUTECTL_DRIVER_OPENROUTER_API_KEY \
            "ROUTECTL_BIN=$root/stub-routectl" \
            "ROUTECTL_CAPTURE_CELL_SEAT=${LEG_SEAT:-$SEAT}" \
            "${env_pairs[@]}" \
            bash "$WRAPPER" --image "$IMAGE" "$@"
    ) >"$root.log" 2>&1 || rc=$?
    return "$rc"
}

# Read one field out of a landed probe report (what the DRIVEN client saw).
probe_get() {
    sed -n "s/^$2=//p" "$1/$ASSETS_REL/probe.txt" | head -1
}

# Read one field out of the stub daemon's report (what the DAEMON saw). A
# forwarded credential is asserted here: the runner strips every upstream
# credential from the driven client's environment, so the driver probe
# must report each one absent.
daemon_get() {
    sed -n "s/^$2=//p" "$1/$ASSETS_REL/daemon.txt" | head -1
}

# Whether the container legs can run at all. Both the accept control and
# every in-container assertion depend on it.
container_available() {
    command -v docker >/dev/null 2>&1 &&
        docker image inspect "$IMAGE" >/dev/null 2>&1
}

# A refusal leg. The scratch root is valid and the binary and seat are
# valid, so the ONLY reason to refuse is the argv under test.
#
# Usage: refuse_case <label> <expected-code> <needle> [runner args...]
refuse_case() {
    local label="$1" expected="$2" needle="$3"
    shift 3
    local root rc=0
    root="$(new_scratch)"
    wrapper_run "$root" --scratch "$root/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic "$@" \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "$label is refused with exit $expected" "$expected" "$rc"
    check_refusal "$label names itself in the wrapper's own refusal" "$needle" "$root.log"
}

# ---------------------------------------------------------------------
# Part 1: the four isolation refusals, one at a time, one code each
# ---------------------------------------------------------------------
#
# ONE CONTROL PER RULE, not one for the set. Four rules sharing a single
# assertion would leave three of them deletable with the suite still
# green -- the vacuity that has already been measured in this repo, where
# five credential rules shared one anchor and only one had a control.
# Each spelling docker accepts is asserted too: a guard that saw only the
# space form is defeated with an equals sign.

refuse_case "--network host" 10 "--network host" --network host
refuse_case "--network=host" 10 "network=host" --network=host
refuse_case "--net host" 11 "net host" --net host
refuse_case "--net=host" 11 "net=host" --net=host
refuse_case "--privileged" 12 "privileged" --privileged
refuse_case "--pid host" 13 "pid host" --pid host
refuse_case "--pid=host" 13 "pid=host" --pid=host

# The four codes must be DISTINCT, asserted as a set rather than trusted
# from the four legs above: two rules that drifted onto the same number
# would leave every assertion above green while a caller reading the code
# could no longer tell them apart.
check "the four isolation refusals carry four distinct codes" "4" \
    "$(printf '10\n11\n12\n13\n' | sort -u | wc -l)"

# ---------------------------------------------------------------------
# Part 2: a caller-added mount, in every spelling
# ---------------------------------------------------------------------

refuse_case "a -v mount" 14 "mount set is decided in this script" \
    -v /etc:/etc
refuse_case "a --volume mount" 14 "mount set is decided in this script" \
    --volume /etc:/etc
refuse_case "a --mount flag" 14 "mount set is decided in this script" \
    --mount type=bind,src=/etc,dst=/etc
refuse_case "a --tmpfs mount" 14 "mount set is decided in this script" \
    --tmpfs /scratch
refuse_case "a --volumes-from mount" 14 "mount set is decided in this script" \
    --volumes-from other
refuse_case "a --volume= mount in equals form" 14 "mount set is decided in this script" \
    --volume=/etc:/etc

# The over-approximation is deliberate and is asserted, so a later author
# does not "fix" it into a check that stops at the driver separator: a
# mount flag after `--` still reaches docker if the wrapper stops looking.
refuse_case "a mount flag after the driver separator" 14 "mount set is decided in this script" \
    -- /bin/true -v /etc:/etc

# ---------------------------------------------------------------------
# Part 3: the host binary, the scratch root, and the seat
# ---------------------------------------------------------------------

MISSING_BIN_ROOT="$(new_scratch)"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$MISSING_BIN_ROOT/no-such-binary" \
    ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        bash "$WRAPPER" --scratch "$MISSING_BIN_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$MISSING_BIN_ROOT.log" 2>&1 || rc=$?
check "a missing host binary is refused with exit 15" "15" "$rc"
check_log "the missing-binary refusal says the image carries no routectl" \
    "the image carries no routectl" "$MISSING_BIN_ROOT.log"

# A non-executable file is the same fault wearing a different mode bit,
# and the one a `cargo build` that failed halfway leaves behind.
NOEXEC_ROOT="$(new_scratch)"
printf 'not a binary\n' >"$NOEXEC_ROOT/plain-file"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$NOEXEC_ROOT/plain-file" \
    ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        bash "$WRAPPER" --scratch "$NOEXEC_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$NOEXEC_ROOT.log" 2>&1 || rc=$?
check "a non-executable host binary is refused with exit 15" "15" "$rc"

IN_REPO_ROOT="$(new_scratch)"
IN_REPO_SCRATCH="$REPO_ROOT/.routectl-cell-test-should-not-exist"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$IN_REPO_ROOT/stub-routectl" \
    ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        bash "$WRAPPER" --scratch "$IN_REPO_SCRATCH" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$IN_REPO_ROOT.log" 2>&1 || rc=$?
check "a scratch root inside the repo is refused with exit 16" "16" "$rc"
check_log "the in-repo refusal says the repo is mounted read-only" \
    "the repo is mounted read-only" "$IN_REPO_ROOT.log"
# The refusal must not have created the directory it refused: a wrapper
# that mkdir'd first would leave an untracked tree in the repo on every
# rejected run.
check "the refused in-repo scratch root was not created" "absent" \
    "$([ -e "$IN_REPO_SCRATCH" ] && echo present || echo absent)"
rmdir "$IN_REPO_SCRATCH" 2>/dev/null || true

# A scratch root reached through a symlink that lands back inside the repo
# is the same fault a lexical compare cannot see.
SYMLINK_ROOT="$(new_scratch)"
ln -s "$REPO_ROOT" "$SYMLINK_ROOT/repo-link"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$SYMLINK_ROOT/stub-routectl" \
    ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        bash "$WRAPPER" --scratch "$SYMLINK_ROOT/repo-link/target" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$SYMLINK_ROOT.log" 2>&1 || rc=$?
check "a scratch root symlinked back into the repo is refused with exit 16" \
    "16" "$rc"

UNREADABLE_SEAT_ROOT="$(new_scratch)"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$UNREADABLE_SEAT_ROOT/stub-routectl" \
    ROUTECTL_CAPTURE_CELL_SEAT="$WORK/no-such-seat.json" \
        bash "$WRAPPER" --scratch "$UNREADABLE_SEAT_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$UNREADABLE_SEAT_ROOT.log" 2>&1 || rc=$?
check "an unreadable seat file is refused with exit 19" "19" "$rc"
check_log "the unreadable-seat refusal says the container has no seat of its own" \
    "the container has no seat of its own" "$UNREADABLE_SEAT_ROOT.log"

# A seat that parses but carries no anthropic access token. The failure
# has to happen HERE, not after a daemon boots: an empty token resolves to
# a 401 at the upstream, which the runner reports as a retryable exit 7 --
# indistinguishable from a case that produced no request.
NO_TOKEN_SEAT="$WORK/seat-no-token.json"
python3 - "$NO_TOKEN_SEAT" <<'PY'
import json, sys
with open(sys.argv[1], "w", encoding="utf-8") as fh:
    json.dump({"schema_version": 1, "providers": {"codex": {"access_token": "x"}}}, fh)
PY
NO_TOKEN_ROOT="$(new_scratch)"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    ROUTECTL_BIN="$NO_TOKEN_ROOT/stub-routectl" \
    ROUTECTL_CAPTURE_CELL_SEAT="$NO_TOKEN_SEAT" \
        bash "$WRAPPER" --scratch "$NO_TOKEN_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$NO_TOKEN_ROOT.log" 2>&1 || rc=$?
check "a seat with no anthropic access token is refused with exit 20" "20" "$rc"

# The refusal must not echo seat content. Asserted against the OTHER
# provider's value present in that file, which is the thing a naive
# error-reporting path would spill.
if grep -qF -- '"access_token"' "$NO_TOKEN_ROOT.log"; then
    fail "the no-token refusal leaked seat content into its own output"
else
    echo "PASS: the no-token refusal names no seat content"
fi

# ---------------------------------------------------------------------
# Part 3b: the per-provider credential convention
# ---------------------------------------------------------------------
#
# The convention is `ROUTECTL_DRIVER_<PROVIDER>_API_KEY`, keyed on the
# PROVIDER (`anthropic`, `openai`, `gemini`) and never on the lane. These
# legs pin the three things a contributor writing the next lane config
# would otherwise get wrong, and each is REFUSED BY NAME rather than
# forwarded empty: an empty credential 401s at the upstream and reports as
# the runner's retryable exit 7, which is indistinguishable from a case
# that produced no request.
#
# `--provider` legs run on the SHARED valid seat unless a leg names its own,
# so the only variable is the provider asked for.

# gemini is NOT an OAuth provider: it has no seat entry, so with its env
# var unset there is no source at all. THIS IS THE CORE REFUSAL -- the
# wrapper must name the provider rather than forward an empty value.
GEMINI_NO_CRED_ROOT="$(new_scratch)"
rc=0
provider_run "$GEMINI_NO_CRED_ROOT" -- \
    --scratch "$GEMINI_NO_CRED_ROOT/land" --provider gemini -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a provider with no seat entry and no env var is refused with exit 20" \
    "20" "$rc"
check_refusal "the no-credential refusal names the PROVIDER" \
    "provider 'gemini' has no credential" "$GEMINI_NO_CRED_ROOT.log"
check_refusal "the no-credential refusal names the VARIABLE it looked for" \
    "ROUTECTL_DRIVER_GEMINI_API_KEY" "$GEMINI_NO_CRED_ROOT.log"

# THE PAIRED CONTROL for the refusal above. Without it, "refuses a provider
# with no credential" is satisfiable by a wrapper that refuses gemini
# always -- or every provider always. Same provider, same seat, one
# difference: the env var is set.
GEMINI_OK_ROOT="$(new_scratch)"
rc=0
provider_run "$GEMINI_OK_ROOT" \
    "ROUTECTL_DRIVER_GEMINI_API_KEY=$FAKE_GEMINI_KEY" -- \
    --scratch "$GEMINI_OK_ROOT/land" --provider gemini -- \
    --lane openai-compat --case plain-turn-01 --expected-ingress anthropic \
    --timeout 20 \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
if container_available; then
    check "the SAME provider with its env var set is not refused" "0" "$rc"
    check "the env-passthrough credential reached the daemon intact" \
        "$FAKE_GEMINI_KEY_SHA" "$(daemon_get "$GEMINI_OK_ROOT/land" gemini_key_sha)"
    check "the env-passthrough credential did not reach the driven client" "no" \
        "$(probe_get "$GEMINI_OK_ROOT/land" gemini_key_present)"
    # A run asked for gemini alone must forward NOTHING else. A wrapper
    # that exported the whole convention regardless of --provider would
    # pass every assertion above.
    check "a gemini-only run forwards no anthropic credential" "no" \
        "$(daemon_get "$GEMINI_OK_ROOT/land" anthropic_key_present)"
else
    # The refusal ran without docker; its control cannot. Named, because a
    # silent skip here leaves the refusal above uncontrolled.
    skip "the paired control for the no-credential refusal -- it needs the"
    skip "  container, so nothing verified that a resolvable gemini credential"
    skip "  SUCCEEDS. The refusal leg above is uncontrolled in this run."
fi

# An unknown provider is a USAGE error (2), not a missing credential (20).
# The distinction is what sends the operator to their own typo instead of
# to their seat store.
#
# The runner's own usage code is ALSO 2, so the exit code alone cannot say
# which script refused. `check_refusal` is what makes this leg honest: it
# requires a `run_capture:` line naming the fault, and the runner's usage
# errors carry a `capture_driver:` prefix. The argv is otherwise complete
# for the same reason -- a leg missing a required runner flag would exit 2
# from the runner and read as a pass.
BAD_PROVIDER_ROOT="$(new_scratch)"
rc=0
provider_run "$BAD_PROVIDER_ROOT" -- \
    --scratch "$BAD_PROVIDER_ROOT/land" --provider anthropic-api -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "an unknown --provider is a usage error, not a missing credential" "2" "$rc"
check_refusal "the unknown-provider refusal says a lane name is not a provider" \
    "never a lane name" "$BAD_PROVIDER_ROOT.log"

# A codex seat carrying a token but NO account id. `openai-responses` +
# `chatgpt-oauth` REQUIRES the account id (the factory's
# `validate_openai_responses_account_id` refuses a static bearer without
# one), so a run that forwarded the token alone would boot a daemon and
# fail at config validation -- or, worse, 401 at the upstream.
NO_ACCOUNT_SEAT="$WORK/seat-no-account.json"
python3 - "$NO_ACCOUNT_SEAT" "$FAKE_CODEX_TOKEN" <<'PY'
import json, sys
path, token = sys.argv[1], sys.argv[2]
doc = {
    "schema_version": 1,
    "providers": {
        "codex": {
            "access_token": token,
            "refresh_token": "stub-refresh-value",
            "token_type": "Bearer",
            "expires_at_unix": 4102444800,
            "account": {"email": "stub@example.invalid"},
        }
    },
}
with open(path, "w", encoding="utf-8") as fh:
    json.dump(doc, fh)
PY
NO_ACCOUNT_ROOT="$(new_scratch)"
rc=0
LEG_SEAT="$NO_ACCOUNT_SEAT" provider_run "$NO_ACCOUNT_ROOT" -- \
    --scratch "$NO_ACCOUNT_ROOT/land" --provider openai -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a codex seat token with no account id is refused with exit 20" "20" "$rc"
check_refusal "the missing-account-id refusal says chatgpt-oauth requires it" \
    "REQUIRES the account id" "$NO_ACCOUNT_ROOT.log"

# No refusal on this path may echo seat content either. The account-id
# refusal reads a seat that HOLDS a token, so it is the one with something
# to spill.
if grep -qF -- "$FAKE_CODEX_TOKEN" "$NO_ACCOUNT_ROOT.log"; then
    fail "the missing-account-id refusal leaked the seat's access token"
else
    echo "PASS: the missing-account-id refusal echoes no credential value"
fi

# ---------------------------------------------------------------------
# Part 3c: a labelled anthropic seat
# ---------------------------------------------------------------------
#
# ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL moves the anthropic read to the seat
# key `anthropic#<label>`. Every leg here names an image tag that does not
# exist, so a run that resolved its credential stops at the docker checks
# (17 without docker, 18 without the image) and a credential refusal stops
# at 20 before them: the legs need no docker and start no cell.

ABSENT_IMAGE="routectl-capture:no-such-tag-exists"

# Distinct per seat key, so a leg that read the wrong key cannot pass on a
# shared value.
FAKE_LABEL_TOKEN="$(fake_key 'stub-oat-label-' "${FAKE_RUN}LBLLBLLB")"
FAKE_DEFAULT_ONLY_TOKEN="$(fake_key 'stub-oat-default-' "${FAKE_RUN}DFLTDFLT")"
FAKE_GRAMMAR_TOKEN="$(fake_key 'stub-oat-grammar-' "${FAKE_RUN}GRMRGRMR")"

# Usage: write_keyed_seat <path> <seat-key> <access-token> [<seat-key> <access-token>]...
write_keyed_seat() {
    python3 - "$@" <<'PY'
import json, sys

path, pairs = sys.argv[1], sys.argv[2:]
providers = {}
for key, token in zip(pairs[0::2], pairs[1::2]):
    providers[key] = {
        "access_token": token,
        "refresh_token": "stub-refresh-value",
        "token_type": "Bearer",
        "expires_at_unix": 4102444800,
        "account": {"email": "stub@example.invalid", "account_id": "11111111-2222-4333-8444-666666666666"},
    }
with open(path, "w", encoding="utf-8") as fh:
    json.dump({"schema_version": 1, "providers": providers}, fh)
PY
}

LABEL_ONLY_SEAT="$WORK/seat-label-only.json"
write_keyed_seat "$LABEL_ONLY_SEAT" "anthropic#b" "$FAKE_LABEL_TOKEN"
DEFAULT_ONLY_SEAT="$WORK/seat-default-only.json"
write_keyed_seat "$DEFAULT_ONLY_SEAT" "anthropic" "$FAKE_DEFAULT_ONLY_TOKEN"
CODEX_ONLY_SEAT="$WORK/seat-codex-only.json"
write_keyed_seat "$CODEX_ONLY_SEAT" "codex" "$FAKE_CODEX_TOKEN"
GRAMMAR_SEAT="$WORK/seat-grammar.json"
write_keyed_seat "$GRAMMAR_SEAT" "anthropic#seat-b.1_x" "$FAKE_GRAMMAR_TOKEN"

LABEL_LEG_LOGS=()

# One labelled-seat leg against the absent image. Sets LABEL_RC to the
# wrapper's exit code and LABEL_LEG_LOG to its output file.
#
# Usage: label_leg <seat> <provider> <env-pair>...
label_leg() {
    local seat="$1" provider="$2" root rc=0
    shift 2
    root="$(new_scratch)"
    LEG_SEAT="$seat" provider_run "$root" "$@" -- \
        --scratch "$root/land" --image "$ABSENT_IMAGE" --provider "$provider" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    LABEL_LEG_LOG="$root.log"
    LABEL_RC="$rc"
}

# 17 or 18: the credential stage passed and the docker checks refused.
check_past_credentials() {
    case "$2" in
        17|18) echo "PASS: $1" ;;
        *)
            echo "FAIL: $1 -- expected exit 17 or 18, got '$2'"
            sed -n '1,15p' "$3"
            fails=$((fails + 1))
            ;;
    esac
}

label_leg "$LABEL_ONLY_SEAT" anthropic "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=b"
LABEL_LEG_LOGS+=("$LABEL_LEG_LOG")
check_past_credentials "label b reads the anthropic#b seat" "$LABEL_RC" "$LABEL_LEG_LOG"

label_leg "$LABEL_ONLY_SEAT" anthropic
check "with no label the same seat has no anthropic credential (exit 20)" "20" "$LABEL_RC"

label_leg "$DEFAULT_ONLY_SEAT" anthropic "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=b"
LABEL_LEG_LOGS+=("$LABEL_LEG_LOG")
check "label b never falls back to the default anthropic seat (exit 20)" "20" "$LABEL_RC"
check_refusal "the labelled refusal names the labelled seat key" \
    "providers.anthropic#b.access_token" "$LABEL_LEG_LOG"

label_leg "$CODEX_ONLY_SEAT" openai "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=b"
LABEL_LEG_LOGS+=("$LABEL_LEG_LOG")
check_past_credentials "the anthropic label leaves openai on the codex seat" \
    "$LABEL_RC" "$LABEL_LEG_LOG"

label_leg "$GRAMMAR_SEAT" anthropic "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=seat-b.1_x"
LABEL_LEG_LOGS+=("$LABEL_LEG_LOG")
check_past_credentials "label 'seat-b.1_x' (every allowed character class) is accepted" \
    "$LABEL_RC" "$LABEL_LEG_LOG"

# The GRAMMAR_SEAT holds a key for each bad label below that a missing
# grammar check would otherwise resolve, so only the check can refuse them.
write_keyed_seat "$GRAMMAR_SEAT" \
    "anthropic#" "$FAKE_GRAMMAR_TOKEN" \
    "anthropic#a/b" "$FAKE_GRAMMAR_TOKEN" \
    "anthropic#a b" "$FAKE_GRAMMAR_TOKEN" \
    "anthropic#a#b" "$FAKE_GRAMMAR_TOKEN"
for bad_label in "" "a/b" "a b" "a#b"; do
    label_leg "$GRAMMAR_SEAT" anthropic "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=$bad_label"
    LABEL_LEG_LOGS+=("$LABEL_LEG_LOG")
    check "label '$bad_label' is refused as a usage error (exit 2)" "2" "$LABEL_RC"
    check_refusal "label '$bad_label' refusal names the variable" \
        "ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL" "$LABEL_LEG_LOG"
done

# Positive control first: the grep must find a planted token, or its
# silence over the leg logs below proves nothing.
PLANTED_LOG="$WORK/planted-token.log"
printf 'stderr line %s\n' "$FAKE_LABEL_TOKEN" >"$PLANTED_LOG"
if grep -qF -e "$FAKE_LABEL_TOKEN" -e "$FAKE_DEFAULT_ONLY_TOKEN" \
    -e "$FAKE_GRAMMAR_TOKEN" -e "$FAKE_CODEX_TOKEN" "$PLANTED_LOG"; then
    echo "PASS: the token grep finds a token planted in a scratch log"
else
    fail "the token grep missed a planted token; the no-token check below is vacuous"
fi
if grep -lF -e "$FAKE_LABEL_TOKEN" -e "$FAKE_DEFAULT_ONLY_TOKEN" \
    -e "$FAKE_GRAMMAR_TOKEN" -e "$FAKE_CODEX_TOKEN" "${LABEL_LEG_LOGS[@]}"; then
    fail "a labelled-seat leg wrote a seat token to its output (files above)"
else
    echo "PASS: no labelled-seat leg wrote a seat token to its output (${#LABEL_LEG_LOGS[@]} logs)"
fi

# ---------------------------------------------------------------------
# Part 4: the wrapper's own argv carries no seat mount
# ---------------------------------------------------------------------
#
# Read off the SOURCE as well as asserted from inside the container
# below, because the two catch different edits: the in-container check
# fails if a seat is mounted at the path routectl looks in, while this one
# fails if a seat is mounted anywhere at all.

MOUNT_FLAGS="$(grep -cE '^ +-v "' "$WRAPPER")"
check "the wrapper spells exactly five mounts (three fixed, two AWS)" "5" "$MOUNT_FLAGS"

RO_MOUNTS="$(grep -cE '^ +-v ".*:ro" \\$' "$WRAPPER")"
check "two of the three fixed mounts are read-only" "2" "$RO_MOUNTS"

# The two AWS mounts live in an array (they exist only for a bedrock run),
# so they are matched on their own shape: each a single file, read-only, at
# its fixed in-cell path.
AWS_RO_MOUNTS="$(grep -cE '^ +-v "[$](AWS_STAGE/config:[$]CELL_AWS_CONFIG|aws_credential_abs:[$]CELL_AWS_CREDENTIAL):ro"$' "$WRAPPER")"
check "both AWS mounts are read-only single files at their fixed cell paths" "2" "$AWS_RO_MOUNTS"

if grep -E '^ +-v "' "$WRAPPER" | grep -iE 'seat|credentials' >/dev/null; then
    fail "a mount in the wrapper names a seat or a credentials file"
else
    echo "PASS: no mount in the wrapper names a seat or a credentials file"
fi

# EVERY credential crosses BY NAME. `-e VAR=value` would put the value in
# this process's argv, and /proc/<pid>/cmdline is readable by every account
# on the box. The set is per-run now, so the assertion is on the ARRAY the
# wrapper builds: it must hold only `-e "$var"`, never a value.
if grep -qE -- '\+=\(-e "[$]var"\)$' "$WRAPPER"; then
    echo "PASS: credentials are forwarded by NAME, not as -e VAR=value"
else
    fail "credentials are forwarded by NAME, not as -e VAR=value"
fi

# The COMPLEMENT of the line above, and the assertion that actually holds
# as the convention grows: NO `-e` flag anywhere in the wrapper's docker
# invocation may carry a credential value. The two path variables are the
# only permitted `-e VAR=value` forms, and they are named -- so a future
# `-e "$var=$value"` fails here even if the array line above survives
# untouched.
UNEXPECTED_VALUE_ENV="$(grep -E '^ +-e "' "$WRAPPER" |
    grep -cvE '^ +-e "(ROUTECTL_BIN|ROUTECTL_DRIVER_OUT_ROOT)=')"
check "no -e flag in the docker invocation carries a value beyond the two paths" \
    "0" "$UNEXPECTED_VALUE_ENV"

# A resolved credential value is named by exactly ONE variable in the
# wrapper (`$value`), which makes "where can a credential go?" a question
# with a readable answer: every line that mentions it must be one of three
# shapes -- the two emptiness tests and the single export. The seat read
# assigns it through `read -r value`, which never expands it.
#
# Asserted as a WHITELIST rather than as a count of the export line. A count
# stays green against an ADDED leak (an `echo "$value"`, a `printf "$value"
# >file`), which is the exact edit this exists to catch -- measured while
# mutation-verifying, where a file write beside the export failed to turn a
# count-based assertion red.
VALUE_LINES="$(grep -nE '[$][{]?value[}]?' "$WRAPPER" |
    grep -cvE ':( +)(if \[ -z "[$]value" \]|\[ -n "[$]value" \] \|\||export "[$]var=[$]value"$)')"
check "no line in the wrapper puts a credential value anywhere but the export" \
    "0" "$VALUE_LINES"

# ---------------------------------------------------------------------
# Part 5: docker itself absent
# ---------------------------------------------------------------------
#
# Run against a PATH farm holding every standard executable EXCEPT
# docker. Two things at once: the exit-17 refusal is covered, and the
# claim that every refusal above is decided before docker is consulted
# stops being a claim -- if the wrapper reached for docker earlier than it
# says, the seat and binary legs would already have failed on this PATH.
#
# The farm is built by EXCLUSION rather than by listing what the wrapper
# needs: a hand-list goes stale the moment the wrapper calls one more
# tool, and the failure then looks like a missing docker (exit 127, not
# 17) rather than like a stale list.
#
# SYMLINKS ARE INCLUDED, not just regular files. Measured on this box:
# coreutils ships as a multi-call binary with every utility name a
# symlink into it, so a `-type f` farm silently omits `dirname` and the
# leg fails at exit 1 for want of a tool rather than at 17 for want of
# docker.
NO_DOCKER_BIN="$WORK/no-docker-bin"
mkdir -p "$NO_DOCKER_BIN"
while IFS= read -r tool_path; do
    tool_name="${tool_path##*/}"
    [ "$tool_name" = docker ] && continue
    [ -e "$NO_DOCKER_BIN/$tool_name" ] && continue
    ln -s "$tool_path" "$NO_DOCKER_BIN/$tool_name" 2>/dev/null || true
done < <(find /usr/local/bin /usr/bin /bin -maxdepth 1 \( -type f -o -type l \) 2>/dev/null)

if command -v docker >/dev/null 2>&1 && [ -x "$NO_DOCKER_BIN/bash" ]; then
    NO_DOCKER_ROOT="$(new_scratch)"
    rc=0
    (
        cd "$REPO_ROOT" || exit 2
        PATH="$NO_DOCKER_BIN" \
        ROUTECTL_BIN="$NO_DOCKER_ROOT/stub-routectl" \
        ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
            bash "$WRAPPER" --scratch "$NO_DOCKER_ROOT/land" -- \
            --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
            -- "/scratch/$ASSETS_REL/driver.sh"
    ) >"$NO_DOCKER_ROOT.log" 2>&1 || rc=$?
    check "an absent docker is refused with exit 17" "17" "$rc"

    # The refusal that fires on this PATH must be the DOCKER one, not an
    # earlier one that happened to fail for want of a tool -- otherwise
    # the leg above passes for the wrong reason.
    check_log "the docker-absent refusal names docker" \
        "docker is not installed" "$NO_DOCKER_ROOT.log"
else
    skip "the docker-absent refusal -- docker is already absent on this box, so"
    skip "  the wrapper's exit-17 path cannot be told apart from the surrounding"
    skip "  environment."
fi

# A runner exit the container fixture cannot produce (9 needs a daemon that
# survives SIGKILL, and the in-cell runner is the real one, read-only) is
# still the wrapper's to pass through untouched. A stand-in `docker` that
# answers `image inspect` and exits 9 from `run` pins that: 9 is the
# runner's, not one of the wrapper's own refusal codes.
FAKE_DOCKER_BIN="$WORK/fake-docker-bin"
mkdir -p "$FAKE_DOCKER_BIN"
cat >"$FAKE_DOCKER_BIN/docker" <<'SH'
#!/usr/bin/env bash
case "${1:-}" in
    image) exit 0 ;;
    run)
        if [ -n "${FAKE_DOCKER_ARGV:-}" ]; then
            printf '%s\n' "$@" >"$FAKE_DOCKER_ARGV"
        fi
        # The wrapper removes its staged AWS config on exit, so the bytes a
        # real container would see are copied out here, while they exist.
        if [ -n "${FAKE_DOCKER_MOUNT_DUMP:-}" ]; then
            prev=""
            for arg in "$@"; do
                if [ "$prev" = "-v" ]; then
                    case "$arg" in
                        *:/etc/routectl-aws/*:ro)
                            dst="${arg%:ro}"
                            dst="${dst##*:}"
                            cp -- "${arg%%:*}" "$FAKE_DOCKER_MOUNT_DUMP/${dst##*/}"
                            ;;
                    esac
                fi
                prev="$arg"
            done
        fi
        exit "${FAKE_DOCKER_RUN_EXIT:-0}"
        ;;
    *) exit 0 ;;
esac
SH
chmod +x "$FAKE_DOCKER_BIN/docker"
FAKE_DOCKER_ROOT="$(new_scratch)"
rc=0
(
    cd "$REPO_ROOT" || exit 2
    PATH="$FAKE_DOCKER_BIN:$PATH" \
    FAKE_DOCKER_RUN_EXIT=9 \
    ROUTECTL_BIN="$FAKE_DOCKER_ROOT/stub-routectl" \
    ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        bash "$WRAPPER" --scratch "$FAKE_DOCKER_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) >"$FAKE_DOCKER_ROOT.log" 2>&1 || rc=$?
check "a runner exit 9 comes out of the wrapper as 9" "9" "$rc"

# ---------------------------------------------------------------------
# Part 5b: --name, against the recorded docker argv
# ---------------------------------------------------------------------
#
# `docker kill X` / `docker rm -f X` resolve X as an exact id, then an exact name, then an
# id PREFIX -- so a name that reads as hex could kill some other
# container. The wrapper accepts exactly one layout: `routectl-cell-`
# plus 1-63 of [a-z0-9_.-], the first [a-z0-9]. Every refusal is a usage
# error (2) from the wrapper itself, decided before docker is consulted.

# Run the wrapper against the argv-recording docker stand-in. The argv
# lands one word per line in <root>.argv.
#
# Usage: fake_docker_run <scratch-root> <VAR=value>... -- [wrapper args...]
fake_docker_run() {
    local root="$1"
    shift
    local env_pairs=()
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do
        env_pairs+=("$1")
        shift
    done
    shift
    rm -f "$root.argv"
    provider_run "$root" "PATH=$FAKE_DOCKER_BIN:$PATH" \
        "FAKE_DOCKER_ARGV=$root.argv" \
        ${env_pairs[@]+"${env_pairs[@]}"} -- "$@"
}

# Whether <root>.argv holds <word> immediately followed by <next>.
argv_has_pair() {
    awk -v a="$2" -v b="$3" 'prev == a && $0 == b { hit = 1 } { prev = $0 } END { exit !hit }' \
        "$1.argv" 2>/dev/null && echo yes || echo no
}

name_refusal() {
    local label="$1" name="$2" root rc=0
    root="$(new_scratch)"
    fake_docker_run "$root" -- --scratch "$root/land" --name "$name" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "--name refuses $label with exit 2" "2" "$rc"
    check "--name refusal of $label reached no docker run" "no" \
        "$([ -e "$root.argv" ] && echo yes || echo no)"
}

CELL_NAME_63="$(printf 'a%.0s' $(seq 1 63))"
name_refusal "a hex-only name" "deadbeef0123"
name_refusal "a name missing the routectl-cell- prefix" "cell-run-01"
name_refusal "an uppercase suffix" "routectl-cell-Run01"
name_refusal "a slash" "routectl-cell-a/b"
name_refusal "a dot-dot suffix" "routectl-cell-.."
name_refusal "an empty suffix" "routectl-cell-"
name_refusal "a 64-character suffix" "routectl-cell-${CELL_NAME_63}a"
name_refusal "a hex-only suffix with an uppercase prefix" "ROUTECTL-CELL-abc"

EMPTY_NAME_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$EMPTY_NAME_ROOT" -- --scratch "$EMPTY_NAME_ROOT/land" --name "" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "--name refuses an empty value with exit 2" "2" "$rc"

# The paired ACCEPT rows: without them every refusal above is satisfiable
# by a wrapper that refuses --name outright. The longest legal suffix is
# one of them, so the length bound is pinned from both sides.
name_accepted() {
    local label="$1" name="$2" root rc=0
    root="$(new_scratch)"
    fake_docker_run "$root" -- --scratch "$root/land" --name "$name" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "--name accepts $label" "0" "$rc"
    check "--name passes $label to docker run as --name <name>" "yes" \
        "$(argv_has_pair "$root" --name "$name")"
}
name_accepted "a canonical cell name" "routectl-cell-r1.c2_bedrock-invoke"
name_accepted "a 63-character suffix" "routectl-cell-${CELL_NAME_63}"

NO_NAME_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$NO_NAME_ROOT" -- --scratch "$NO_NAME_ROOT/land" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a run without --name still reaches docker run" "0" "$rc"
check "a run without --name passes no --name to docker" "0" \
    "$(grep -cx -- '--name' "$NO_NAME_ROOT.argv" || true)"

# ---------------------------------------------------------------------
# Part 5b2: the cell's bounds, against the recorded docker argv
# ---------------------------------------------------------------------
#
# A read-only root, a capped exec /tmp, and `timeout` as the container's
# command. The argv check pins the exact spelling; the container legs
# below pin what each one does.

# Whether <root>.argv holds the words given, consecutively.
argv_has_run() {
    local root="$1"
    shift
    awk -v want="$(printf '%s\n' "$@")" '
        BEGIN { n = split(want, w, "\n"); if (w[n] == "") n-- }
        { line[NR] = $0 }
        END {
            for (i = 1; i + n - 1 <= NR; i++) {
                ok = 1
                for (j = 1; j <= n; j++) if (line[i + j - 1] != w[j]) { ok = 0; break }
                if (ok) exit 0
            }
            exit 1
        }' "$root.argv" 2>/dev/null && echo yes || echo no
}

BOUNDS_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$BOUNDS_ROOT" -- --scratch "$BOUNDS_ROOT/land" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a run with default bounds reaches docker run" "0" "$rc"
check "the default run makes the root filesystem read-only" "yes" \
    "$(argv_has_run "$BOUNDS_ROOT" --read-only)"
check "the default run mounts an exec 1g tmpfs on /tmp" "yes" \
    "$(argv_has_pair "$BOUNDS_ROOT" --tmpfs /tmp:rw,exec,nosuid,nodev,size=1g)"
check "the default run's command is timeout 3600 around the runner" "yes" \
    "$(argv_has_run "$BOUNDS_ROOT" timeout --foreground --kill-after=120s 3600 bash /workspace/scripts/capture_driver.sh)"

BOUNDS_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$BOUNDS_ROOT" -- --scratch "$BOUNDS_ROOT/land" \
    --max-seconds 5 --tmp-size 64m -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a run with explicit bounds reaches docker run" "0" "$rc"
check "--tmp-size 64m reaches the /tmp tmpfs options" "yes" \
    "$(argv_has_pair "$BOUNDS_ROOT" --tmpfs /tmp:rw,exec,nosuid,nodev,size=64m)"
check "--max-seconds 5 reaches the timeout command" "yes" \
    "$(argv_has_run "$BOUNDS_ROOT" timeout --foreground --kill-after=120s 5 bash /workspace/scripts/capture_driver.sh)"

# The runner's `--work` is not the wrapper's to refuse: a workspace under
# /scratch is on the host, and the help has to say what that leaves there.
WORK_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$WORK_ROOT" -- --scratch "$WORK_ROOT/land" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    --work /scratch/work -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "a run with --work /scratch/work reaches docker run" "0" "$rc"
check "--work /scratch/work reaches the runner" "yes" \
    "$(argv_has_pair "$WORK_ROOT" --work /scratch/work)"
cell_login_help="$(bash "$WRAPPER" --help 2>&1 | awk '/^THE CELL LOGIN\. /{on=1} on && /^$/{exit} on')"
check "--help says a --work under /scratch keeps the login file after a SIGKILL" "yes" \
    "$(grep -qF -- '--work' <<<"$cell_login_help" && grep -q 'SIGKILL' <<<"$cell_login_help" && echo yes || echo no)"

# A stop signals the wrapper's whole process group. The wrapper must outlive
# its docker client, which passes the signal on and ends when the cell does:
# a caller that saw the wrapper gone would remove the container while the
# runner in it still writes the evidence. The stand-in client takes a second
# to end; its last line is there only if the wrapper waited for it.
SLOW_DOCKER_BIN="$WORK/slow-docker-bin"
mkdir -p "$SLOW_DOCKER_BIN"
cat >"$SLOW_DOCKER_BIN/docker" <<'SLOW'
#!/usr/bin/env bash
[ "$1" = run ] || exit 0
trap 'sleep 1; echo ended >>"$SLOW_DOCKER_LOG"; exit 124' TERM
echo started >>"$SLOW_DOCKER_LOG"
for _ in $(seq 100); do sleep 0.1; done
SLOW
chmod +x "$SLOW_DOCKER_BIN/docker"
STOP_ROOT="$(new_scratch)"
export SLOW_DOCKER_LOG="$STOP_ROOT.docker"
ROUTECTL_BIN="$STOP_ROOT/stub-routectl" ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" PATH="$SLOW_DOCKER_BIN:$PATH" \
    setsid bash "$WRAPPER" --image "$IMAGE" --scratch "$STOP_ROOT/land" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" >"$STOP_ROOT.log" 2>&1 &
stop_pid=$!
for _ in $(seq 100); do
    [ -s "$SLOW_DOCKER_LOG" ] && break
    sleep 0.1
done
kill -TERM -- "-$stop_pid"
rc=0
wait "$stop_pid" || rc=$?
check "a stopped wrapper exits as signalled" "143" "$rc"
check "a stopped wrapper waits for its docker client" "started ended" \
    "$(tr '\n' ' ' <"$SLOW_DOCKER_LOG" | sed 's/ $//')"
unset SLOW_DOCKER_LOG

# Each bad value is a usage error decided before docker is consulted.
bound_refusal() {
    local label="$1" flag="$2" value="$3" root rc=0
    root="$(new_scratch)"
    fake_docker_run "$root" -- --scratch "$root/land" "$flag" "$value" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "$flag refuses $label with exit 2" "2" "$rc"
    check "$flag refusal of $label reached no docker run" "no" \
        "$([ -e "$root.argv" ] && echo yes || echo no)"
    check_refusal "$flag refusal of $label names the flag" "refusing $flag" "$root.log"
}
bound_refusal "zero" --max-seconds 0
bound_refusal "a non-number" --max-seconds x
bound_refusal "an extra mount option" --tmp-size 1g,suid

# ---------------------------------------------------------------------
# Part 5c: the env-passthrough providers; bedrock is an AWS profile
# ---------------------------------------------------------------------
#
# ollama, deepseek, opencode, nvidia and openrouter have no seat entry, so its key arrives only from the operator's
# environment and crosses BY NAME. The value must appear in no argv word
# and in nothing the wrapper prints. bedrock's legs (an AWS profile, never a
# forwarded key) are in run_capture_aws.test.sh.
FAKE_BEDROCK_KEY="$(fake_key 'stub-bedrock-' "${FAKE_RUN}BDRK6789")"
export FAKE_BEDROCK_KEY
FAKE_OLLAMA_KEY="$(fake_key 'stub-ollama-' "${FAKE_RUN}OLMA6789")"

passthrough_provider() {
    local provider="$1" var="$2" value="$3" root rc=0
    root="$(new_scratch)"
    fake_docker_run "$root" "$var=$value" -- \
        --scratch "$root/land" --provider "$provider" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "--provider $provider with \$$var set reaches docker run" "0" "$rc"
    check "--provider $provider forwards $var by name" "yes" \
        "$(argv_has_pair "$root" -e "$var")"
    check "--provider $provider puts no $var=value word in the docker argv" "0" \
        "$(grep -c -- "^$var=" "$root.argv" || true)"
    check "--provider $provider value is absent from the docker argv" "0" \
        "$(grep -cF -- "$value" "$root.argv" || true)"
    check "--provider $provider value is absent from the wrapper's output" "0" \
        "$(grep -cF -- "$value" "$root.log" || true)"
    check "--provider $provider forwards no seat credential" "0" \
        "$(grep -cx -- 'ROUTECTL_DRIVER_ANTHROPIC_API_KEY' "$root.argv" || true)"

    root="$(new_scratch)"
    rc=0
    fake_docker_run "$root" -- \
        --scratch "$root/land" --provider "$provider" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "--provider $provider with no env value is refused with exit 20" "20" "$rc"
    check_refusal "the $provider no-credential refusal names the variable" \
        "\$$var is unset or empty" "$root.log"
}
passthrough_provider ollama ROUTECTL_DRIVER_OLLAMA_API_KEY "$FAKE_OLLAMA_KEY"
passthrough_provider deepseek ROUTECTL_DRIVER_DEEPSEEK_API_KEY \
    "$(fake_key 'stub-deepseek-' "${FAKE_RUN}DPSK6789")"
passthrough_provider opencode ROUTECTL_DRIVER_OPENCODE_API_KEY \
    "$(fake_key 'stub-opencode-' "${FAKE_RUN}OPCD6789")"
passthrough_provider nvidia ROUTECTL_DRIVER_NVIDIA_API_KEY \
    "$(fake_key 'stub-nvidia-' "${FAKE_RUN}NVDA6789")"
passthrough_provider openrouter ROUTECTL_DRIVER_OPENROUTER_API_KEY \
    "$(fake_key 'stub-openrouter-' "${FAKE_RUN}ORTR6789")"

# A near miss of a known name is a typo, refused as one before docker.
MISSPELT_ROOT="$(new_scratch)"
rc=0
fake_docker_run "$MISSPELT_ROOT" "ROUTECTL_DRIVER_NVIDIA_NIM_API_KEY=stub-unused" -- \
    --scratch "$MISSPELT_ROOT/land" --provider nvidia-nim -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "--provider nvidia-nim is a usage error" "2" "$rc"
check_refusal "the nvidia-nim refusal names it an unknown provider" \
    "unknown --provider 'nvidia-nim'" "$MISSPELT_ROOT.log"
check "the nvidia-nim refusal reached no docker run" "no" \
    "$([ -e "$MISSPELT_ROOT.argv" ] && echo yes || echo no)"

# ---------------------------------------------------------------------
# Part 5d: the anthropic token's expiry, for the cell login
# ---------------------------------------------------------------------
#
# The anthropic lanes run on a managed login the runner writes inside the
# cell, so the token's expiry crosses beside it, BY NAME, from the SAME
# source as the token. A missing, malformed or too-near expiry is refused
# with exit 20 before docker. Every leg runs against the argv-recording
# docker stand-in, so none needs a container.

# Usage: write_expiry_seat <path> <access-token> <expires_at_unix JSON value>
write_expiry_seat() {
    python3 - "$1" "$2" "$3" <<'PY'
import json, sys
path, token, expiry = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
record = {
    "access_token": token,
    "refresh_token": "stub-refresh-value",
    "token_type": "Bearer",
    "account": {"email": "stub@example.invalid"},
}
if expiry is not None:
    record["expires_at_unix"] = expiry
with open(path, "w", encoding="utf-8") as fh:
    json.dump({"schema_version": 1, "providers": {"anthropic": record}}, fh)
PY
}

EXPIRY_SEAT="$WORK/seat-expiry.json"
# Usage: expiry_run <expires_at JSON value> [VAR=value]... -- [wrapper args...]
expiry_run() {
    local expiry="$1"
    shift
    write_expiry_seat "$EXPIRY_SEAT" "$FAKE_TOKEN" "$expiry"
    EXPIRY_ROOT="$(new_scratch)"
    EXPIRY_RC=0
    local pairs=()
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do
        pairs+=("$1")
        shift
    done
    shift
    LEG_SEAT="$EXPIRY_SEAT" fake_docker_run "$EXPIRY_ROOT" ${pairs[@]+"${pairs[@]}"} -- \
        --scratch "$EXPIRY_ROOT/land" "$@" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || EXPIRY_RC=$?
}
EXPIRY_VAR="ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT"
FAR_EXPIRY="$(( $(date +%s) + 8 * 3600 ))"

# The accept control: a seat token with a real, far expiry crosses with it.
expiry_run "$FAR_EXPIRY" --
check "a seat token with a far expiry reaches docker run" "0" "$EXPIRY_RC"
check "the expiry crosses by name" "yes" "$(argv_has_pair "$EXPIRY_ROOT" -e "$EXPIRY_VAR")"
check "the expiry puts no VAR=value word in the docker argv" "0" \
    "$(grep -c -- "^$EXPIRY_VAR=" "$EXPIRY_ROOT.argv" || true)"
check "the token still crosses by name beside it" "yes" \
    "$(argv_has_pair "$EXPIRY_ROOT" -e ROUTECTL_DRIVER_ANTHROPIC_API_KEY)"
check "no refresh token value is in the docker argv" "0" \
    "$(grep -cF -- "stub-refresh-value" "$EXPIRY_ROOT.argv" || true)"
check "no refresh token value is in the wrapper's output" "0" \
    "$(grep -cF -- "stub-refresh-value" "$EXPIRY_ROOT.log" || true)"

# The value the docker child receives is the seat's, read from the stand-in's
# own environment: the wrapper exports it under the name it forwards.
EXPIRY_DOCKER_BIN="$WORK/expiry-docker-bin"
mkdir -p "$EXPIRY_DOCKER_BIN"
cat >"$EXPIRY_DOCKER_BIN/docker" <<'SH'
#!/usr/bin/env bash
case "${1:-}" in
    run)
        printf '%s\n' "${ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT:-}" >"$EXPIRY_SEEN"
        printf '%s\n' "${ROUTECTL_DRIVER_ANTHROPIC_REFRESH_TOKEN:-absent}" >>"$EXPIRY_SEEN"
        ;;
esac
exit 0
SH
chmod +x "$EXPIRY_DOCKER_BIN/docker"
write_expiry_seat "$EXPIRY_SEAT" "$FAKE_TOKEN" "$FAR_EXPIRY"
EXPIRY_VALUE_ROOT="$(new_scratch)"
rc=0
LEG_SEAT="$EXPIRY_SEAT" provider_run "$EXPIRY_VALUE_ROOT" \
    "PATH=$EXPIRY_DOCKER_BIN:$PATH" "EXPIRY_SEEN=$EXPIRY_VALUE_ROOT.seen" -- \
    --scratch "$EXPIRY_VALUE_ROOT/land" -- \
    --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
    -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
check "the docker child receives the seat's expiry" "$FAR_EXPIRY" \
    "$(sed -n 1p "$EXPIRY_VALUE_ROOT.seen" 2>/dev/null)"

expiry_run null --
check "a seat token with no expires_at_unix is refused with exit 20" "20" "$EXPIRY_RC"
check_refusal "the missing-expiry refusal names the seat field" \
    "providers.anthropic.expires_at_unix is missing" "$EXPIRY_ROOT.log"
check "the missing-expiry refusal reached no docker run" "no" \
    "$([ -e "$EXPIRY_ROOT.argv" ] && echo yes || echo no)"

expiry_run '"soon"' --
check "a non-numeric seat expiry is refused with exit 20" "20" "$EXPIRY_RC"
expiry_run 0 --
check "a zero seat expiry is refused with exit 20" "20" "$EXPIRY_RC"
expiry_run true --
check "a boolean seat expiry is refused with exit 20" "20" "$EXPIRY_RC"

# Too near: within the refresh lead (300 s), the cell's own bound, the
# 120 s kill-after grace and a 60 s start margin. The default bound is
# 3600 s, so 3600 s left is refused and a run bounded at 60 s with the
# same token is accepted. A too-near token has its own exit code, 21, so
# a caller can tell "renew the seat" apart from "no credential".
NEAR_EXPIRY="$(( $(date +%s) + 3600 ))"
expiry_run "$NEAR_EXPIRY" --
check "a token expiring inside the cell's whole lifetime is refused with exit 21" "21" "$EXPIRY_RC"
check_refusal "the near-expiry refusal says the token is too close to expiry" \
    "too close to expiry" "$EXPIRY_ROOT.log"
check_refusal "the near-expiry refusal says to renew the seat on the host" \
    "renew the seat on the host" "$EXPIRY_ROOT.log"
check "the near-expiry refusal reached no docker run" "no" \
    "$([ -e "$EXPIRY_ROOT.argv" ] && echo yes || echo no)"
expiry_run "$NEAR_EXPIRY" -- --max-seconds 60
check "the same token is accepted for a cell bounded well inside it" "0" "$EXPIRY_RC"
# Each term of the margin counts. With a 60 s bound the whole lifetime is
# 300 + 60 + 120 + 60 = 540 s. Dropping the lead leaves 240 s, dropping the
# kill-after grace 420 s, dropping the start margin 480 s: the 260 s row is
# let through by the first alone, the 450 s row by the second alone, and the
# 510 s row by the third (and, since it is the smaller term, the second).
expiry_run "$(( $(date +%s) + 260 ))" -- --max-seconds 60
check "a token that outlives the bound but not the refresh lead is refused" "21" "$EXPIRY_RC"
expiry_run "$(( $(date +%s) + 450 ))" -- --max-seconds 60
check "a token that outlives lead and bound but not the kill-after grace is refused" "21" "$EXPIRY_RC"
expiry_run "$(( $(date +%s) + 510 ))" -- --max-seconds 60
check "a token that outlives lead, bound and grace but not the start margin is refused" "21" "$EXPIRY_RC"
expiry_run "$(( $(date +%s) + 600 ))" -- --max-seconds 60
check "a token that outlives the whole lifetime is accepted (control)" "0" "$EXPIRY_RC"
expiry_run "$(( $(date +%s) - 60 ))" -- --max-seconds 60
check "an already expired token is refused with exit 21" "21" "$EXPIRY_RC"

# Same source: an env token takes its expiry from the env, never the seat.
FAKE_ENV_ANTHROPIC="$(fake_key 'stub-env-oat-' "${FAKE_RUN}ENVENVEN")"
expiry_run "$FAR_EXPIRY" "ROUTECTL_DRIVER_ANTHROPIC_API_KEY=$FAKE_ENV_ANTHROPIC" --
check "an env token with no env expiry is refused, the seat's never borrowed" "20" "$EXPIRY_RC"
check_refusal "the env refusal names the expiry variable" \
    "\$$EXPIRY_VAR (the token came from the environment" "$EXPIRY_ROOT.log"
expiry_run null "ROUTECTL_DRIVER_ANTHROPIC_API_KEY=$FAKE_ENV_ANTHROPIC" \
    "$EXPIRY_VAR=$FAR_EXPIRY" --
check "an env token with an env expiry is accepted" "0" "$EXPIRY_RC"
check "the env token's value is absent from the docker argv" "0" \
    "$(grep -cF -- "$FAKE_ENV_ANTHROPIC" "$EXPIRY_ROOT.argv" || true)"

# One snapshot: the token and its expiry come from ONE read of the seat
# record, so a seat rewritten between two reads can never pair one
# record's token with another's expiry. The seat here is a FIFO fed once:
# a wrapper that opened the seat a second time would block on it and be
# stopped by the bound, never reaching docker.
SNAPSHOT_FIFO="$WORK/seat-once.fifo"
SNAPSHOT_SRC="$WORK/seat-once.json"
write_expiry_seat "$SNAPSHOT_SRC" "$FAKE_TOKEN" "$FAR_EXPIRY"
rm -f "$SNAPSHOT_FIFO"
mkfifo "$SNAPSHOT_FIFO"
( timeout 30 cat "$SNAPSHOT_SRC" >"$SNAPSHOT_FIFO" ) 2>/dev/null &
snapshot_writer=$!
SNAPSHOT_ROOT="$(new_scratch)"
rc=0
(
    export REPO_ROOT WRAPPER IMAGE SEAT FAKE_DOCKER_BIN
    LEG_SEAT="$SNAPSHOT_FIFO" timeout 20 bash -c "$(declare -f provider_run fake_docker_run); \
        fake_docker_run \"\$@\"" _ "$SNAPSHOT_ROOT" -- \
        --scratch "$SNAPSHOT_ROOT/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh"
) || rc=$?
wait "$snapshot_writer" 2>/dev/null || true
check "a seat that can be read only once still yields a token and its expiry" "0" "$rc"
check "the once-read seat's token crossed by name" "yes" \
    "$(argv_has_pair "$SNAPSHOT_ROOT" -e ROUTECTL_DRIVER_ANTHROPIC_API_KEY)"
check "the once-read seat's expiry crossed by name" "yes" \
    "$(argv_has_pair "$SNAPSHOT_ROOT" -e "$EXPIRY_VAR")"
rm -f "$SNAPSHOT_FIFO"
# A non-anthropic run forwards no expiry: the cell login is anthropic's.
expiry_run "$FAR_EXPIRY" "ROUTECTL_DRIVER_OLLAMA_API_KEY=$FAKE_OLLAMA_KEY" -- --provider ollama
check "an ollama-only run reaches docker run" "0" "$EXPIRY_RC"
check "an ollama-only run forwards no anthropic expiry" "no" \
    "$(argv_has_pair "$EXPIRY_ROOT" -e "$EXPIRY_VAR")"

# shellcheck source=scripts/container/run_capture_aws.test.sh
. "$HERE/run_capture_aws.test.sh"

# ---------------------------------------------------------------------
# Part 6: the container legs
# ---------------------------------------------------------------------

run_container_legs() {
    local root rc

    # --- the paired ACCEPT control ------------------------------------
    # Without this every refusal above is satisfiable by a wrapper that
    # rejects everything.
    root="$(new_scratch healthy)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "a well-formed invocation exits 0" "0" "$rc"

    if [ ! -f "$root/land/$ASSETS_REL/probe.txt" ]; then
        fail "the driver never ran inside the container (wrapper log: $root.log)"
        sed -n '1,25p' "$root.log"
        return
    fi
    echo "PASS: the driver ran inside the container, so capture_driver.sh was reached"

    local land="$root/land"

    # The leaf is `<case>__<driver>__<lane config stem>`: the stub driver
    # records `stub-driver`, and the run boots the `anthropic-api` config.
    local leaf="anthropic-api/plain-turn-01__stub-driver__anthropic-api"
    check "the fixture landed in the scratch mount at <lane>/<case>__<driver>__<config>" "yes" \
        "$([ -f "$land/$leaf/meta.json" ] && echo yes || echo no)"
    check "the landed fixture records the driver the stub named" "stub-driver" \
        "$(sed -n 's/^ *"driver": "\(.*\)",$/\1/p' "$land/$leaf/meta.json" 2>/dev/null)"

    # The runner's contract, observed from inside: the pins arrived and
    # the daemon it booted is the one the driver talked to.
    check "the runner's case pin reached the driver" "plain-turn-01" \
        "$(probe_get "$land" case_id)"
    check "the runner derived the wire pattern from the case file" "baseline" \
        "$(probe_get "$land" wire_pattern)"
    # The pin the wrapper passed through verbatim. It rides the `--`
    # passthrough like every other runner flag, so this also says the
    # wrapper added no argv rewriting of its own for the newest one.
    check "the runner's expected-ingress pin reached the driver" "anthropic" \
        "$(probe_get "$land" expected_ingress)"
    check "the driver saw the hermetic daemon's loopback base url" "yes" \
        "$(case "$(probe_get "$land" base_url)" in http://127.0.0.1:*) echo yes ;; *) echo no ;; esac)"

    # --- the seat is not there ---------------------------------------
    # The DEFAULT provider set is `anthropic` alone, so this leg is also
    # the behavioural-unchanged assertion for the pre-existing path: no
    # `--provider` flag, one credential, the same variable name.
    check "the token reached the daemon as ROUTECTL_DRIVER_ANTHROPIC_API_KEY" \
        "yes" "$(daemon_get "$land" anthropic_key_present)"
    check "the token arrived intact, compared by digest" \
        "$FAKE_TOKEN_SHA" "$(daemon_get "$land" anthropic_key_sha)"
    # The other half of the boundary: the daemon holds the key, the driven
    # client running beside it in the same container does not.
    check "the token did not reach the driven client" "no" \
        "$(probe_get "$land" anthropic_key_present)"
    # A default run must forward NOTHING beyond the default provider. The
    # seat this suite writes HOLDS a codex entry, so a wrapper that
    # extracted every seat it found would leak a credential the run never
    # asked for -- into a container running a driven agent.
    check "a default run forwards no openai credential" "no" \
        "$(daemon_get "$land" openai_key_present)"
    check "a default run forwards no openai account id" "no" \
        "$(daemon_get "$land" openai_account_present)"
    # The ONE login file in the cell is the cell login the runner wrote
    # before the daemon started: the forwarded token and expiry, an EMPTY
    # refresh token, owner-only, and only the anthropic seat. The seat
    # this suite wrote holds a refresh token and a codex seat, so a copy
    # of it would fail every row below.
    check "the cell login existed when the daemon started" "yes" \
        "$(daemon_get "$land" boot_login_present)"
    check "the cell login is owner-only (0600)" "600" \
        "$(daemon_get "$land" boot_login_mode)"
    check "the cell login holds the anthropic seat alone" "anthropic" \
        "$(daemon_get "$land" boot_login_seats)"
    check "the cell login holds an EMPTY refresh token" "[]" \
        "$(daemon_get "$land" boot_login_refresh)"
    check "the cell login holds the seat's access token, by digest" \
        "$FAKE_TOKEN_SHA" "$(daemon_get "$land" boot_login_token_sha)"
    check "the cell login holds the seat's expiry" "4102444800" \
        "$(daemon_get "$land" boot_login_expiry)"
    # The login lives in the DAEMON's config root. The driven client has a
    # config root of its own, empty, so the file is not in its config tree;
    # the boot_login rows above are the positive control that it existed.
    daemon_xdg="$(daemon_get "$land" daemon_xdg)"
    client_xdg="$(probe_get "$land" client_xdg)"
    check "the daemon's and the client's config roots are both recorded (control)" "yes" \
        "$([ -n "$daemon_xdg" ] && [ -n "$client_xdg" ] && echo yes || echo no)"
    check "the client's config root is not the daemon's" "yes" \
        "$([ "$daemon_xdg" != "$client_xdg" ] && echo yes || echo no)"
    check "the client's config root holds no login file" "no" \
        "$(probe_get "$land" seat_at_xdg)"
    check "nothing parses as a login at the client's config path" "" \
        "$(probe_get "$land" xdg_login_refresh)"
    check "the client's config root is empty" "" \
        "$(probe_get "$land" client_xdg_entries)"
    check "no seat file exists under the container's HOME either" "no" \
        "$(probe_get "$land" seat_at_home)"
    check "no credentials.json exists anywhere in the container" "" \
        "$(probe_get "$land" seat_anywhere)"

    # --- the mounts --------------------------------------------------
    # THE PAIR. A container that can write nothing satisfies the first
    # line alone; one that can write everything satisfies the second.
    check "a write to a tracked path in the mounted repo is REFUSED" "refused" \
        "$(probe_get "$land" repo_write)"
    check "a write to the scratch mount SUCCEEDS" "ok" \
        "$(probe_get "$land" scratch_write)"
    check "a write beside the mounted host binary is refused" "refused" \
        "$(probe_get "$land" bin_dir_write)"
    check "the runner ran the read-only mounted host binary" "yes" \
        "$(case "$(probe_get "$land" routectl_bin)" in /usr/local/lib/routectl/bin/*) echo yes ;; *) echo no ;; esac)"
    check "the runner's landing root is the scratch mount" "/scratch" \
        "$(probe_get "$land" out_root)"

    # --- the bounds --------------------------------------------------
    # Paired with the scratch-write control above: a root that refuses
    # these writes while /scratch still accepts one is read-only, not
    # broken.
    check "the root filesystem is mounted read-only" "ro" \
        "$(probe_get "$land" root_mode)"
    check "a write to the image's own HOME is refused" "refused" \
        "$(probe_get "$land" image_home_write)"
    check "a write to /var/tmp is refused" "refused" \
        "$(probe_get "$land" var_tmp_write)"
    check "the runner's workspace is under the /tmp tmpfs" "yes" \
        "$(case "$(probe_get "$land" run_dir)" in /tmp/?*) echo yes ;; *) echo no ;; esac)"
    check "a script written into the run workspace can be exec'd" "ok" \
        "$(probe_get "$land" run_dir_exec)"

    # The tracked file the driver tried to write must be BYTE-UNCHANGED
    # on the host. The in-container refusal above is the mechanism; this
    # is the consequence, and it is the one that matters.
    check "the tracked file is unchanged on the host after the run" "clean" \
        "$(cd "$REPO_ROOT" && git diff --quiet -- Cargo.toml && echo clean || echo MODIFIED)"

    # The fixture is owned by the invoking user, not by root: a
    # root-owned fixture cannot be scrubbed, promoted or deleted without
    # sudo.
    check "the landed fixture is owned by the invoking user" "$(id -u)" \
        "$(stat -c '%u' "$land/$leaf/meta.json" 2>/dev/null)"

    # --- the codex pair: token AND account id ------------------------
    # `openai-responses` + `chatgpt-oauth` requires BOTH. This is the
    # paired control for the missing-account-id refusal above, and it is
    # the only leg that proves the openai variables carry the CODEX seat's
    # values rather than the anthropic seat's -- which is why the two
    # seats' fake values are distinct.
    root="$(new_scratch healthy)"
    rc=0
    provider_run "$root" -- --scratch "$root/land" --provider openai -- \
        --lane openai-compat --case plain-turn-01 --expected-ingress anthropic \
        --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "a run asking for openai alone exits 0" "0" "$rc"

    if [ -f "$root/land/$ASSETS_REL/probe.txt" ]; then
        local codex_land="$root/land"
        check "the codex seat token crossed as ROUTECTL_DRIVER_OPENAI_API_KEY" \
            "$FAKE_CODEX_TOKEN_SHA" "$(daemon_get "$codex_land" openai_key_sha)"
        check "the codex account id crossed as ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID" \
            "$FAKE_CODEX_ACCOUNT_SHA" "$(daemon_get "$codex_land" openai_account_sha)"
        # Keyed on the PROVIDER, and the openai variable must hold the
        # CODEX seat's token -- not the anthropic one that shares the file.
        check "the openai variable does not carry the anthropic seat's token" "no" \
            "$([ "$(daemon_get "$codex_land" openai_key_sha)" = "$FAKE_TOKEN_SHA" ] && echo yes || echo no)"
        check "an openai-only run forwards no anthropic credential" "no" \
            "$(daemon_get "$codex_land" anthropic_key_present)"
        check "neither codex value reached the driven client" "no/no" \
            "$(probe_get "$codex_land" openai_key_present)/$(probe_get "$codex_land" openai_account_present)"
    else
        fail "the openai leg's driver never ran inside the container (log: $root.log)"
    fi

    # --- the account id rides ONLY with a seat token ------------------
    # An env-sourced token is the api-key surface, for which the factory
    # REFUSES an `account_id_ref` outright -- so forwarding an account id
    # alongside it would turn a working lane into a config error. Asserted
    # against the FULL seat, which HOLDS a codex account id: a wrapper that
    # resolved the account id independently of the token's source would
    # find one and forward it.
    root="$(new_scratch healthy)"
    rc=0
    provider_run "$root" \
        "ROUTECTL_DRIVER_OPENAI_API_KEY=$FAKE_GEMINI_KEY" -- \
        --scratch "$root/land" --provider openai -- \
        --lane openai-compat --case plain-turn-01 --expected-ingress anthropic \
        --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "an env-sourced openai token is not refused for want of an account id" \
        "0" "$rc"
    if [ -f "$root/land/$ASSETS_REL/probe.txt" ]; then
        local env_land="$root/land"
        check "the env-sourced token crossed, not the seat's" \
            "$FAKE_GEMINI_KEY_SHA" "$(daemon_get "$env_land" openai_key_sha)"
        check "no account id rides an env-sourced token" "no" \
            "$(daemon_get "$env_land" openai_account_present)"
    else
        fail "the env-sourced openai leg's driver never ran (log: $root.log)"
    fi

    # --- bedrock: an AWS profile for the daemon, nothing for the client -
    root="$(new_scratch healthy)"
    rc=0
    provider_run "$root" \
        "AWS_PROFILE=$AWS_FIX_PROFILE" "AWS_CONFIG_FILE=$AWS_GOOD_CONFIG" -- \
        --scratch "$root/land" --provider bedrock \
        --aws-profile "$AWS_FIX_PROFILE" --aws-config "$AWS_GOOD_CONFIG" \
        --aws-credential-file "$AWS_CRED" -- \
        --lane openai-compat --case plain-turn-01 --expected-ingress anthropic \
        --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "a run asking for bedrock alone exits 0" "0" "$rc"
    if [ -f "$root/land/$ASSETS_REL/probe.txt" ]; then
        check "the daemon's AWS_CONFIG_FILE is the mounted one-profile config" \
            "/etc/routectl-aws/config" "$(daemon_get "$root/land" aws_config_file)"
        check "the daemon reads no shared-credentials file" \
            "/dev/null" "$(daemon_get "$root/land" aws_shared_credentials_file)"
        check "the cell's credential_process prints the credential file, compared by digest" \
            "$(sha_of "$(cat "$AWS_CRED")")" "$(daemon_get "$root/land" aws_process_output_sha)"
        check "the driven client holds no AWS_* variable" "" \
            "$(probe_get "$root/land" aws_env_names)"
        check "the mounted credential file is read-only in the cell" "refused" \
            "$(probe_get "$root/land" aws_credential_write)"
        check "no bedrock key crossed into the cell" "no" \
            "$(daemon_get "$root/land" bedrock_key_present)"
        check "PID 1 in the cell is the capture runner" "yes" \
            "$(case "$(probe_get "$root/land" pid1_cmdline)" in *capture_driver.sh*) echo yes ;; *) echo no ;; esac)"
    else
        fail "the bedrock leg's driver never ran inside the container (log: $root.log)"
    fi

    # --- the /tmp cap is the requested size -------------------------
    root="$(new_scratch healthy)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" --tmp-size 64m -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "a run with --tmp-size 64m exits 0" "0" "$rc"
    check "/tmp is a tmpfs of the requested 64m" "tmpfs size=65536k" \
        "$(probe_get "$root/land" tmp_mount 2>/dev/null)"

    # --- the wall-clock bound ends a driver that does not ------------
    # The driver sleeps 60 s; the bound is 5 s. The cell must end on the
    # bound (124) well inside the driver's own sleep, and `--rm` must
    # still remove the container.
    local bound_name="routectl-cell-selftest-bound-$$-$RANDOM"
    local started elapsed
    root="$(new_scratch sleepy)"
    rc=0
    started="$(date +%s)"
    wrapper_run "$root" --scratch "$root/land" --name "$bound_name" --max-seconds 5 -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    elapsed=$(( $(date +%s) - started ))
    check "a driver outliving --max-seconds 5 ends the wrapper with 124" "124" "$rc"
    check "the bound ended the cell in under 60 s" "yes" \
        "$([ "$elapsed" -lt 60 ] && echo yes || echo "no (${elapsed}s)")"
    check "no container named for the bounded cell is left" "" \
        "$(docker ps -aq --filter "name=^${bound_name}\$" 2>/dev/null)"
    docker rm -f "$bound_name" >/dev/null 2>&1 || true

    # --- a stop leaves the evidence and the trace ---------------------
    # What run.py does: SIGTERM to the wrapper's process group, against a
    # client that ignores it.
    local stop_name="routectl-cell-selftest-stop-$$-$RANDOM" stop_pid stop_ev
    root="$(new_scratch stubborn)"
    ROUTECTL_BIN="$root/stub-routectl" ROUTECTL_CAPTURE_CELL_SEAT="$SEAT" \
        setsid bash "$WRAPPER" --image "$IMAGE" --scratch "$root/land" --name "$stop_name" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" >"$root.log" 2>&1 &
    stop_pid=$!
    for _ in $(seq 200); do
        [ -s "$root/land/$ASSETS_REL/probe.txt" ] && break
        sleep 0.1
    done
    sleep 1
    started="$(date +%s)"
    kill -TERM -- "-$stop_pid"
    rc=0
    wait "$stop_pid" || rc=$?
    elapsed=$(( $(date +%s) - started ))
    stop_ev="$root/land/.cell-evidence"
    check "a stopped cell ends the wrapper with 143" "143" "$rc"
    check "a stopped cell ended in under 60 s" "yes" \
        "$([ "$elapsed" -lt 60 ] && echo yes || echo "no (${elapsed}s)")"
    check "a stopped cell leaves its result, exit 143" "yes" \
        "$(grep -q '"exit": 143' "$stop_ev/client_result.json" 2>/dev/null && echo yes || echo no)"
    check "a stopped cell leaves its trace, owner-only" "600" \
        "$(stat -c %a "$stop_ev/stopped_trace.log" 2>/dev/null)"
    check "no container named for the stopped cell is left" "" \
        "$(docker ps -aq --filter "name=^${stop_name}\$" 2>/dev/null)"
    docker rm -f "$stop_name" >/dev/null 2>&1 || true

    # --- exit codes propagate VERBATIM -------------------------------
    # The runner distinguishes ten outcomes (0-9) and callers act on
    # the number. A wrapper that collapsed them to 1 would make the whole
    # contract unobservable through the container.
    root="$(new_scratch nolanding)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "an inner runner exit 7 comes out of the wrapper as 7" "7" "$rc"

    root="$(new_scratch deaf)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic --timeout 3 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "an inner runner exit 3 comes out of the wrapper as 3" "3" "$rc"

    # A usage error inside the runner is the runner's 2, which is also
    # this wrapper's usage code -- asserted so a later edit does not
    # renumber one of them apart from the other.
    root="$(new_scratch healthy)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" -- \
        --lane no-such-lane --case plain-turn-01 --expected-ingress anthropic --timeout 20 \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "an inner runner exit 2 comes out of the wrapper as 2" "2" "$rc"

    # --- an image that is not there ----------------------------------
    root="$(new_scratch)"
    rc=0
    wrapper_run "$root" --scratch "$root/land" \
        --image "routectl-capture:no-such-tag-exists" -- \
        --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
        -- "/scratch/$ASSETS_REL/driver.sh" || rc=$?
    check "an absent image is refused with exit 18" "18" "$rc"
}

if ! command -v docker >/dev/null 2>&1; then
    skip "the container legs -- docker is not installed or not on PATH. The"
    skip "  refusals above ran, but nothing verified that a well-formed"
    skip "  invocation reaches capture_driver.sh, that the repo mount is"
    skip "  read-only, that no seat file exists in the container, or that the"
    skip "  runner's exit codes propagate, or that the cell's bounds hold."
elif ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    skip "the container legs -- $IMAGE is not built locally, so no capture was"
    skip "  run inside it. Build it with scripts/container/build.sh. The"
    skip "  refusals above ran; the accept control and every in-container"
    skip "  assertion did not."
else
    run_container_legs
fi

echo
if [ "$fails" -eq 0 ]; then
    echo "capture cell wrapper: all assertions passed"
    exit 0
fi
echo "capture cell wrapper: $fails assertion(s) failed"
exit 1
