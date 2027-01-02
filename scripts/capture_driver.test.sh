#!/usr/bin/env bash
# Self-test for capture_driver.sh. Exits 0 when all assertions pass,
# non-zero on the first failure.
#
# NO REAL DAEMON IS BOOTED. A real boot needs a credential and CI has
# none, so every case runs the REAL runner against a STUB `routectl` on
# `PATH` (injected through the runner's `ROUTECTL_BIN` override). The stub
# serves `/health`, writes its own pid to a file so a case can assert the
# runner killed exactly that process, and emits a canned trace to stderr
# -- which is the same stderr redirect the runner captures from the real
# daemon, so the capture handoff is exercised end to end.
#
# Every case also runs inside a throwaway repo carrying copies of the
# runner, the capture rig, the scrub script, and the committed lane
# config, exactly as the rig's own self-test does: the runner derives both
# its lane-config dir and the driver corpus root from its own location, so
# a throwaway repo is what keeps the real corpus and the real config out
# of the blast radius.
#
# The driver command is a PROBE script that dumps what it can see -- cwd,
# HOME, git identity, the XDG layout, the exported pins -- to a file
# OUTSIDE the run workspace, since the runner removes that workspace on
# exit. Asserting hermeticity from inside the driven environment is the
# only honest place to assert it: that environment is what a driven client
# would read back into a request body.
#
# Requires python3 (the stub listener) and `ss` (the runner's port probe).
#
# Run it from anywhere:
#   bash scripts/capture_driver.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUNNER="$HERE/capture_driver.sh"
RIG="$HERE/capture_fixtures.sh"
SCRUB="$HERE/scrub-fixture.sh"
LANE_CONFIG="$HERE/drivers/config/anthropic-api.toml"
INGRESS_KINDS="$HERE/drivers/lib/ingress_kinds.sh"
VERIFY_PATTERN="$HERE/drivers/lib/verify_pattern.py"
CELL_EVIDENCE="$HERE/drivers/lib/cell_evidence.py"
REFUSED_REPLIES="$HERE/drivers/lib/refused_replies.py"
KEPT_TRACE="$HERE/drivers/lib/kept_trace.py"

# shellcheck source=scripts/drivers/lib/structural_shape.sh
. "$HERE/drivers/lib/structural_shape.sh"
EMITTER_SRC="$(structural_emitter_source "$HERE/..")"

fails=0

# The anthropic-api lanes run on the managed login, so the runner writes a
# one-entry login file from these two forwarded values before it boots the
# daemon, and refuses a run without them. Every case here runs those lanes,
# so the suite carries them the way a capture cell does. The token is FAKE
# and assembled at run time (no full key shape on any line of this file);
# the expiry is a fixed far-future time.
SELFTEST_CELL_TOKEN="$(printf '%s%s' 'stub-cell-oat-' 'AbCdEf0123456789ABCDEFGHIJKL')"
SELFTEST_CELL_EXPIRY=4102444800
export ROUTECTL_DRIVER_ANTHROPIC_API_KEY="$SELFTEST_CELL_TOKEN"
export ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT="$SELFTEST_CELL_EXPIRY"

check() {
    local label="$1" expected="$2" actual="$3"
    if [ "$expected" = "$actual" ]; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- expected '$expected', got '$actual'"
        fails=$((fails + 1))
    fi
}

check_ne() {
    local label="$1" forbidden="$2" actual="$3"
    if [ "$forbidden" != "$actual" ]; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- value must differ from '$forbidden'"
        fails=$((fails + 1))
    fi
}

check_log() {
    local label="$1" needle="$2" file="$3"
    if grep -qF -- "$needle" "$file"; then
        echo "PASS: $label"
    else
        echo "FAIL: $label -- '$needle' absent from $file"
        sed -n '1,20p' "$file"
        fails=$((fails + 1))
    fi
}

for tool in python3 ss git curl sha256sum; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "FAIL: $tool not found; this self-test cannot exercise the runner"
        exit 1
    fi
done

# ---------------------------------------------------------------------
# Fixtures
# ---------------------------------------------------------------------

# The canned trace the stub emits on stderr: a complete non-stream request
# carrying BOTH request-side structural summaries, which is what driver
# mode requires before it will land a fixture. Every value is synthetic
# and matches nothing on any real machine, so the scrub check the rig runs
# before promotion has nothing to refuse.
#
# `kind` and `id` differ per direction, as the emitter writes them: the
# ingress call site passes the ingress dialect token, the outgoing one the
# provider kind and configured provider id. The `baseline` predicate scopes
# itself to the Anthropic dialect off the ingress line's `id`, so reusing
# the outgoing spelling on both lines would be refused.
canned_trace() {
    local id="019eab77-0000-4000-8000-0000000000d1"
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

# A canned trace whose ingress structural line carries cache breakpoints.
# The rig now refuses to promote a fixture that does not exhibit the wire
# pattern its case claims, so a case claiming `cache-breakpoints` needs a
# trace that shows them -- the default trace above is `baseline`, which is
# what every other case in this suite claims.
canned_trace_cache_breakpoints() {
    canned_trace | sed 's/cache_control_count=0/cache_control_count=2/'
}

# A canned trace whose captured ingress headers carry the MITM seam header
# -- what a request that really transited the front proxy leaves in the
# trace. The rig refuses to promote a `front-proxy` fixture without it, so
# a front-proxy case in this suite needs this trace and not the default.
# The name is read out of the rig rather than restated, so the two spellings
# cannot drift apart.
SEAM_HEADER="$(sed -n 's/^MITM_SEAM_HEADER="\(.*\)"$/\1/p' "$RIG")"
canned_trace_front_proxy() {
    canned_trace | sed 's/\(ingress request headers direction="ingress" headers=\[\)/\1["'"$SEAM_HEADER"'","d41d8cd98f00b204e9800998ecf8427e"],/'
}

# A canned trace holding a SENT request that never completed: no
# `upstream success body` and no `stream summary` line, so the rig finds
# nothing to capture and refuses nothing. The runner must surface that as
# its own exit 7, not fold it into the refusal exit 5.
canned_trace_no_completion() {
    local id="019eab77-0000-4000-8000-0000000000d2"
    local span="request{method=POST path=/v1/messages request_id=$id}"
    local target=$'\x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m'
    local fields='model=claude-sonnet-4-5 max_tokens=64 thinking_shape=disabled output_config_effort= tool_choice_shape= cache_control_count=0 messages_len=2 tools_len=0 anthropic_beta= provider_extras_keys= stream=false'
    local structural="kind=\"ingress\" id=\"anthropic\" $fields"
    local structural_out="kind=\"anthropic\" id=\"anthropic-api:anthropic\" $fields"
    cat <<TRACE
2026-08-25T10:00:00.000000Z TRACE $span:messages{ingress="anthropic"}: $target ingress request body ingress="anthropic" body={"model":"claude-sonnet-4-5"} redact_prompts_enabled=false
2026-08-25T10:00:00.100000Z TRACE $span:complete_with_options{alias=my-alias}:complete{provider=anthropic:p model=claude-sonnet-4-5}: $target outgoing request body provider_kind="anthropic" provider=p body={"model":"claude-sonnet-4-5"} redact_prompts_enabled=false
2026-08-25T10:00:00.010000Z TRACE $span: $target ingress request headers direction="ingress" headers=[["user-agent","claude-cli/2.1.167 (external, cli)"]]
2026-08-25T10:00:00.110000Z TRACE $span: $target outgoing request headers direction="outgoing" headers=[["content-type","application/json"]]
2026-08-25T10:00:00.400000Z TRACE $span: $target structural summary direction="ingress" $structural
2026-08-25T10:00:00.500000Z TRACE $span: $target structural summary direction="outgoing" $structural_out
TRACE
}

# A canned trace whose request DID complete but carries only the ingress
# structural summary. Driver mode refuses a fixture with half its
# structural evidence, so the rig exits 1 -- the path the runner maps to
# exit 5, and the control proving 7 is not simply every non-zero rig exit.
canned_trace_half_structural() {
    canned_trace | grep -vF 'structural summary direction="outgoing"'
}

# A canned trace holding TWO completed requests, NEITHER of which exhibits
# the pattern its case claims. The rig's wire-pattern check is a selector
# over the several requests one agentic turn produces, so this is the third
# way a driver run can land nothing -- and it is a CASE DEFECT, never
# retryable, so the runner must map it to 5 alongside the other refusals
# rather than to the retryable 7. Both requests are `baseline` in shape
# while the case claims `cache-breakpoints`, which no request here carries.
#
# The two copies are separated by DAY rather than by hour: the canned
# trace's `T<hh>` timestamp field is a token the internal-ID scanner reads
# as a label, so rewriting the hour would trip that gate on this file.
canned_trace_no_candidate_matches() {
    local i
    for i in 1 2; do
        canned_trace |
            sed "s/0000000000d1/0000000000e$i/g; s/2026-08-25/2026-08-2$((25 + i))/g"
    done
}

# The canned traces above are hand-written replicas of the emitter's
# structural lines. Each is checked against the emitter's field shape and,
# on its ingress line, against the pattern it stands for. The two-request
# trace is two copies of `canned_trace`, so it needs no row of its own;
# the half-structural trace is the same lines minus one, checked through
# its source.
replica_fails=0
assert_trace_replicas "canned_trace replica" baseline "$VERIFY_PATTERN" "$EMITTER_SRC" \
    < <(canned_trace) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_cache_breakpoints replica" cache-breakpoints \
    "$VERIFY_PATTERN" "$EMITTER_SRC" \
    < <(canned_trace_cache_breakpoints) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_no_completion replica" baseline "$VERIFY_PATTERN" \
    "$EMITTER_SRC" < <(canned_trace_no_completion) || replica_fails=$((replica_fails + $?))
fails=$((fails + replica_fails))
unset replica_fails

# The python listener, shared by the stub daemon and by the case that
# OCCUPIES a port. Answers `/health`, plus the two status snapshots when the
# stub is given their bodies; anything else 404s, because a stub that
# answered everything would hide a runner that polled the wrong path. The
# usage path matches only with `?window=all`, the window the runner must ask
# for.
#
# Serving `/status/health` writes the fidelity snapshot line to stderr (the
# trace), ANSI-styled as the real formatter writes it, because the real
# daemon emits that line from the same handler. The line therefore exists
# in the trace only if the runner fetched health while the daemon was up.
# `STUB_STATUS_MODE=health-500` answers health with a 500 and emits nothing.
#
# SIGTERM ends the listener with status 0, as it ends the real daemon once
# its drain completes, or with `STUB_TERM_EXIT` when that is set (a daemon
# whose shutdown failed). `STUB_MODE=ignores-term` ignores it instead.
write_listener() {
    cat >"$1" <<'PY'
import http.server
import os
import signal
import socketserver
import sys

FIDELITY_LINE = (
    "\x1b[2m2026-08-25T10:00:01.000000Z\x1b[0m \x1b[32m INFO\x1b[0m "
    "\x1b[2mroutectl_cli::handlers::status::field_verdict_log\x1b[0m\x1b[2m:\x1b[0m "
    "envelope field verdict snapshot rc_field_repair_attempted_total=0 "
    "rc_parser_unlocalized_total=3 rc_field_verdict_rows_total=0 rc_field_verdict_rows=[]\n"
)


def body_of(var):
    path = os.environ.get(var, "")
    if not path:
        return None
    with open(path, "rb") as fh:
        return fh.read()


class Handler(http.server.BaseHTTPRequestHandler):
    usage_served = 0

    def reply(self, code, body):
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        health = body_of("STUB_HEALTH_BODY")
        usage = body_of("STUB_USAGE_BODY")
        if self.path == "/health":
            self.reply(200, b'{"status":"ok","version":"stub"}')
        elif self.path == "/status/health" and health is not None:
            if os.environ.get("STUB_STATUS_MODE") == "health-500":
                self.reply(500, b'{"error":"stub"}')
                return
            sys.stderr.write(FIDELITY_LINE)
            sys.stderr.flush()
            self.reply(200, health)
        elif self.path == "/status/usage?window=all" and usage is not None:
            early = body_of("STUB_USAGE_EARLY_BODY")
            lag = int(os.environ.get("STUB_USAGE_LAG") or "0")
            if early is not None and Handler.usage_served < lag:
                Handler.usage_served += 1
                self.reply(200, early)
                return
            self.reply(200, usage)
        else:
            self.send_response(404)
            self.send_header("content-length", "0")
            self.end_headers()

    def log_message(self, *args):
        pass


def stop_on_term(signum, frame):
    sys.exit(int(os.environ.get("STUB_TERM_EXIT") or "0"))


if os.environ.get("STUB_MODE") == "ignores-term":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
else:
    signal.signal(signal.SIGTERM, stop_on_term)

socketserver.TCPServer.allow_reuse_address = True
with socketserver.TCPServer(("127.0.0.1", int(sys.argv[1])), Handler) as srv:
    srv.serve_forever()
PY
}

# The stub `routectl`. Parses just enough of the real `serve` argv to find
# `--port` and `--mitm-port`, records its own pid, emits the canned trace
# on stderr, then EXECs the listener -- so the pid the runner captured
# from `$!` stays the pid of the process actually holding the port,
# exactly as it does with the real daemon.
#
# `STUB_MODE=healthy` serves /health; `STUB_MODE=deaf` holds the process
# open without ever binding, which is the "daemon came up but never became
# ready" shape the health precondition exists to catch.
#
# When `--mitm-port` arrives, the stub records it, emits the structured
# MITM listening line on stderr WITH the ANSI escapes the real trace
# carries (so the runner's strip-before-match is load-bearing in the
# green leg, not decorative), and mints the CA under the run's XDG root
# exactly where the real daemon does at listener start -- so the CA path
# the runner exports names a readable file, the same property a real
# front-proxy boot provides. `STUB_MITM_MODE` selects the failure shape:
# `ready` (default) emits the line and mints the CA; `silent` answers
# /health but never emits the line (the non-fatal startup failure the
# readiness gate exists to catch); `startup-error` emits the daemon's
# MITM startup-error line instead of the listening line; `no-ca` emits
# the line but mints no CA; `wrong-port` emits the line naming a port
# the run never selected, because a gate satisfied by ANY listening
# line would pass against a listener bound somewhere the client is not
# pointed.
write_stub_routectl() {
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
port=""
mitm_port=""
while [ $# -gt 0 ]; do
    case "$1" in
        --port) port="$2"; shift 2 ;;
        --mitm-port) mitm_port="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf '%s\n' "$$" >"$STUB_PID_FILE"
printf '%s\n' "${NO_COLOR-unset}" >"$STUB_PID_FILE.no-color"
printf '%s\n' "$XDG_CONFIG_HOME" >"$STUB_PID_FILE.xdg"
printf '%s\n' "$([ -f "$XDG_CONFIG_HOME/routectl/config.toml" ] && echo yes || echo no)" \
    >"$STUB_PID_FILE.config"
if [ -n "${STUB_ENV_DUMP:-}" ]; then
    env -0 >"$STUB_ENV_DUMP"
fi
if [ -n "${STUB_LOGIN_REPORT:-}" ]; then
    python3 -I - "$XDG_CONFIG_HOME/routectl/credentials.json" >"$STUB_LOGIN_REPORT" <<'PY'
import hashlib, json, os, stat, sys
path = sys.argv[1]
if not os.path.lexists(path):
    print("present=no")
    raise SystemExit(0)
st = os.lstat(path)
print("present=yes")
print("regular=%s" % ("yes" if stat.S_ISREG(st.st_mode) else "no"))
print("mode=%o" % stat.S_IMODE(st.st_mode))
with open(path, encoding="utf-8") as handle:
    doc = json.load(handle)
seats = doc.get("providers", {})
print("schema=%s" % doc.get("schema_version"))
print("seats=%s" % ",".join(sorted(seats)))
rec = seats.get("anthropic", {})
token = rec.get("access_token", "")
print("token_sha=%s" % hashlib.sha256(token.encode()).hexdigest())
print("refresh_token=[%s]" % rec.get("refresh_token", "<absent>"))
print("expires_at=%s" % rec.get("expires_at_unix"))
print("fields=%s" % ",".join(sorted(rec)))
PY
fi
printf '%s\n' "$port" >"$STUB_PORT_FILE"
if [ -r "${STUB_TRACE_FILE:-}" ]; then
    cat "$STUB_TRACE_FILE" >&2
fi
if [ -n "$mitm_port" ]; then
    printf '%s\n' "$mitm_port" >"${STUB_MITM_PORT_FILE:-$STUB_PORT_FILE.mitm}"
    mitm_mode="${STUB_MITM_MODE:-ready}"
    case "$mitm_mode" in
        startup-error)
            printf '\033[2m2026-08-25T10:00:00.040000Z\033[0m \033[31mERROR\033[0m \033[2mroutectl_cli::server::serve\033[0m\033[2m:\033[0m MITM proxy failed to start; routectl continues to serve without it \033[3merror\033[0m\033[2m=\033[0mstub startup failure\n' >&2
            ;;
        silent)
            :
            ;;
        *)
            line_port="$mitm_port"
            if [ "$mitm_mode" = "wrong-port" ]; then
                line_port=$((mitm_port + 1))
            fi
            printf '\033[2m2026-08-25T10:00:00.050000Z\033[0m \033[32m INFO\033[0m \033[2mroutectl_cli::server::serve\033[0m\033[2m:\033[0m MITM front-proxy listening \033[3maddr\033[0m\033[2m=\033[0m127.0.0.1:%s \033[3mmitm_host\033[0m\033[2m=\033[0mapi.anthropic.com\n' \
                "$line_port" >&2
            ;;
    esac
    if [ "$mitm_mode" != "no-ca" ]; then
        mkdir -p "$XDG_CONFIG_HOME/routectl/mitm-certs/current"
        printf -- '-----BEGIN CERTIFICATE-----\nc3R1Yg==\n-----END CERTIFICATE-----\n' \
            >"$XDG_CONFIG_HOME/routectl/mitm-certs/current/mitm-ca-cert.pem"
    fi
fi
if [ "${STUB_MODE:-healthy}" = "deaf" ]; then
    exec sleep 600
fi
exec python3 "$STUB_LISTENER" "$port"
SH
    chmod +x "$1"
}

# The driver command. Dumps everything a driven client could observe about
# its environment into `$PROBE_OUT`, which lives outside the run workspace
# because the runner removes that workspace on exit.
write_probe_driver() {
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
{
    printf 'cwd=%s\n' "$PWD"
    printf 'home=%s\n' "$HOME"
    printf 'git_name=%s\n' "$(git config user.name)"
    printf 'git_email=%s\n' "$(git config user.email)"
    printf 'git_repo=%s\n' "$(git rev-parse --is-inside-work-tree 2>/dev/null || echo no)"
    printf 'home_entries=%s\n' "$(ls -A "$HOME" | tr '\n' ',')"
    printf 'xdg=%s\n' "$XDG_CONFIG_HOME"
    printf 'xdg_is_dir=%s\n' "$([ -d "$XDG_CONFIG_HOME" ] && echo yes || echo no)"
    printf 'xdg_entries=%s\n' "$(ls -A "$XDG_CONFIG_HOME" 2>/dev/null | tr '\n' ',')"
    printf 'xdg_login_present=%s\n' \
        "$([ -e "$XDG_CONFIG_HOME/routectl/credentials.json" ] && echo yes || echo no)"
    printf 'base_url=%s\n' "$ROUTECTL_BASE_URL"
    printf 'port=%s\n' "$ROUTECTL_DRIVER_PORT"
    printf 'case_id=%s\n' "$ROUTECTL_FIXTURE_CASE_ID"
    printf 'config_sha=%s\n' "$ROUTECTL_FIXTURE_CONFIG_SHA"
    printf 'connection_mode=%s\n' "$ROUTECTL_FIXTURE_CONNECTION_MODE"
    printf 'wire_pattern=%s\n' "$ROUTECTL_FIXTURE_WIRE_PATTERN"
    printf 'expected_ingress=%s\n' "$ROUTECTL_FIXTURE_EXPECTED_INGRESS"
    printf 'proxy_url=%s\n' "${ROUTECTL_DRIVER_PROXY_URL:-}"
    printf 'proxy_ca=%s\n' "${ROUTECTL_DRIVER_PROXY_CA:-}"
    printf 'proxy_ca_readable=%s\n' \
        "$([ -n "${ROUTECTL_DRIVER_PROXY_CA:-}" ] && [ -r "$ROUTECTL_DRIVER_PROXY_CA" ] && echo yes || echo no)"
    printf 'health=%s\n' "$(curl -fsS -m 2 "$ROUTECTL_BASE_URL/health" || echo unreachable)"
} >"$PROBE_OUT"
if [ -n "${PROBE_ENV_DUMP:-}" ]; then
    env -0 >"$PROBE_ENV_DUMP"
fi

# The run record a real driver writes through `driver_record_client`. The
# probe does not source the driver library -- it is the RUNNER under test
# here -- so it writes the record by hand, which is what lets a case drive
# the recorded name and version (or their absence) independently of any
# client. An EMPTY name writes no record at all.
if [ -n "${PROBE_CLIENT_NAME:-}" ]; then
    {
        printf 'name=%s\n' "$PROBE_CLIENT_NAME"
        if [ -n "${PROBE_CLIENT_VERSION:-}" ]; then
            printf 'version=%s\n' "$PROBE_CLIENT_VERSION"
        fi
    } >"$ROUTECTL_DRIVER_RUN/client.txt"
fi
# The driver runs as a direct child of the runner, so its parent pid is the
# runner's. Signalling it from here interrupts a FOREGROUND runner, the
# shape a terminal Ctrl-C has; a runner started with `&` from a
# non-interactive shell would have SIGINT ignored and could not trap it.
if [ -n "${PROBE_SIGNAL_RUNNER:-}" ]; then
    kill -s "$PROBE_SIGNAL_RUNNER" "$PPID"
    sleep 0.5
fi
exit "${PROBE_EXIT:-0}"
SH
    chmod +x "$1"
}

# Build a throwaway repo carrying the real runner, the real rig, the real
# Write one throwaway case file the runner can derive a wire pattern
# from. The runner reads the case file itself now (through
# validate_case.py), so a self-test repo without one has no runnable case
# at all. The pattern is a parameter, and case 1 uses a value that is
# nobody's default, so an assertion on it cannot pass against a runner
# that hardcodes one.
write_case() {
    local dir="$1" case_id="$2" pattern="$3"
    cat >"$dir/$case_id.json" <<CASE
{
  "schema_version": 1,
  "case_id": "$case_id",
  "title": "Throwaway case for the runner self-test",
  "wire_pattern": "$pattern",
  "turns": [
    {
      "prompt": "Say hello."
    }
  ],
  "knobs": {
    "tools": false,
    "thinking": false,
    "cache_breakpoints": false,
    "context_padding_bytes": 0,
    "effort": null,
    "switch_model": false
  }
}
CASE
}

# The wire pattern each self-test case declares. Case 1 claims a pattern
# no default anywhere in the tree uses, so its end-to-end assertion is
# about the derivation and not about a coincidence.
SELFTEST_CASE_PATTERN_01="cache-breakpoints"

# scrub script, and the real committed lane config, plus the stub daemon
# and the probe driver. Prints the work root.
make_work() {
    local work
    work="$(mktemp -d)"
    mkdir -p "$work/repo/scripts/drivers/config" \
        "$work/repo/scripts/drivers/lib" \
        "$work/repo/scripts/drivers/cases" \
        "$work/repo/crates/routectl-cli/tests/fixtures" \
        "$work/bin"
    cp "$RUNNER" "$work/repo/scripts/capture_driver.sh"
    cp "$RIG" "$work/repo/scripts/capture_fixtures.sh"
    cp "$SCRUB" "$work/repo/scripts/scrub-fixture.sh"
    cp "$HERE/drivers/lib/confine.sh" "$work/repo/scripts/drivers/lib/confine.sh"
    cp "$HERE/drivers/lib/validate_case.py" "$work/repo/scripts/drivers/lib/validate_case.py"
    cp "$HERE/drivers/lib/verify_pattern.py" "$work/repo/scripts/drivers/lib/verify_pattern.py"
    cp "$HERE/drivers/lib/pattern_applicability.tsv" \
        "$work/repo/scripts/drivers/lib/pattern_applicability.tsv"
    cp "$INGRESS_KINDS" "$work/repo/scripts/drivers/lib/ingress_kinds.sh"
    cp "$HERE/drivers/lib/client_version.py" "$work/repo/scripts/drivers/lib/client_version.py"
    cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$KEPT_TRACE" "$work/repo/scripts/drivers/lib/"
    cp "$LANE_CONFIG" "$work/repo/scripts/drivers/config/anthropic-api.toml"
    cp "$HERE/drivers/config/anthropic-api.front-proxy.toml" \
        "$work/repo/scripts/drivers/config/anthropic-api.front-proxy.toml"
    write_case "$work/repo/scripts/drivers/cases" driver-selftest-01 \
        "$SELFTEST_CASE_PATTERN_01"
    local case_id
    for case_id in driver-selftest-02 driver-selftest-03 driver-selftest-04 \
        driver-selftest-05 driver-selftest-06 driver-selftest-07 \
        driver-selftest-08 driver-selftest-09 driver-selftest-09b \
        driver-selftest-09c \
        driver-selftest-13b driver-selftest-15 driver-selftest-15b \
        driver-selftest-15c driver-selftest-15d driver-selftest-16 \
        driver-selftest-16b driver-selftest-17 driver-selftest-17b \
        driver-selftest-17c driver-selftest-17d driver-selftest-17e \
        driver-selftest-17f driver-selftest-17g driver-selftest-17h \
        driver-selftest-18; do
        write_case "$work/repo/scripts/drivers/cases" "$case_id" baseline
    done
    # The rig reads the workspace version from the repo-root Cargo.toml.
    printf '[workspace.package]\nversion = "9.9.9"\n' >"$work/repo/Cargo.toml"
    write_listener "$work/bin/listener.py"
    write_stub_routectl "$work/bin/routectl-stub"
    write_probe_driver "$work/bin/probe-driver"
    canned_trace >"$work/canned-trace.log"
    printf '%s\n' "$work"
}

# Run the real runner inside a throwaway repo. Positional args are extra
# runner flags; the driver command is always the probe. Runner
# stdout+stderr land in `<work>/runner.log`. Returns the runner's exit
# status.
#
# `--work` points the run workspace under the case's throwaway dir so a
# case can assert both WHERE the hermetic workspace lives and that the run
# removed it; it also means a killed self-test leaves nothing in the
# system temp root.
#
# The port window is caller-controlled through the runner's documented
# overrides so a case can force a collision; `STUB_MODE` selects the
# stub's behavior.
#
# `--expected-ingress` is PREPENDED from `RUNNER_EXPECTED_INGRESS`
# (default `anthropic`, matching the canned trace's traced dialect) so the
# thirty-odd cases about other parts of the contract do not each restate a
# flag they are not about. It is prepended rather than appended so a case
# passing its own `--expected-ingress` still wins -- the runner's parser
# assigns per occurrence, last one in argv order. Setting the variable
# EMPTY omits the flag entirely, which is how the required-flag case drives
# a run without it.
runner_run() {
    local work="$1"
    shift
    local rc=0
    local -a pin=()
    local expected="${RUNNER_EXPECTED_INGRESS-anthropic}"
    [ -n "$expected" ] && pin=(--expected-ingress "$expected")
    (
        cd "$work/repo" || exit 2
        ROUTECTL_BIN="$work/bin/routectl-stub" \
        STUB_PID_FILE="$work/stub.pid" \
        STUB_PORT_FILE="$work/stub.port" \
        STUB_MITM_PORT_FILE="$work/stub.mitm-port" \
        STUB_TRACE_FILE="$work/canned-trace.log" \
        STUB_LISTENER="$work/bin/listener.py" \
        STUB_MODE="${STUB_MODE:-healthy}" \
        STUB_MITM_MODE="${STUB_MITM_MODE:-ready}" \
        STUB_HEALTH_BODY="${STUB_HEALTH_BODY-}" \
        STUB_USAGE_BODY="${STUB_USAGE_BODY-}" \
        STUB_USAGE_EARLY_BODY="${STUB_USAGE_EARLY_BODY-}" \
        STUB_USAGE_LAG="${STUB_USAGE_LAG-}" \
        STUB_STATUS_MODE="${STUB_STATUS_MODE-}" \
        STUB_TERM_EXIT="${STUB_TERM_EXIT-}" \
        STUB_LOGIN_REPORT="${STUB_LOGIN_REPORT-}" \
        PROBE_OUT="$work/probe.txt" \
        PROBE_CLIENT_VERSION="${PROBE_CLIENT_VERSION-}" \
        PROBE_CLIENT_NAME="${PROBE_CLIENT_NAME-probe}" \
        PROBE_EXIT="${PROBE_EXIT-}" \
        PROBE_SIGNAL_RUNNER="${PROBE_SIGNAL_RUNNER-}" \
        ROUTECTL_DRIVER_OUT_ROOT="${ROUTECTL_DRIVER_OUT_ROOT-$work
$work/scratch}" \
            timeout -s KILL "${RUNNER_BOUND:-300}" \
            bash scripts/capture_driver.sh --work "$work/runs" \
            "${pin[@]+"${pin[@]}"}" "$@" \
            -- ${RUNNER_DRIVER_ENV:+env "$RUNNER_DRIVER_ENV"} \
            "${RUNNER_DRIVER:-$work/bin/probe-driver}"
    ) >"$work/runner.log" 2>&1 || rc=$?
    return "$rc"
}

probe_get() {
    sed -n "s/^$2=//p" "$1/probe.txt"
}

meta_get() {
    python3 - "$1" "$2" <<'PY'
import json, sys
with open(sys.argv[1]) as fh:
    node = json.load(fh)
for part in sys.argv[2].split("."):
    node = node[part]
print(node)
PY
}

# Where a run with no `--out` lands: the gitignored scratch root at the
# throwaway repo's root, NOT the committed corpus under tests/fixtures/.
default_landing_root() {
    printf '%s\n' "$1/repo/.routectl-driver-scratch"
}

# What the probe's run appends to its case id to form the landing leaf
# `<case>__<driver>__<lane config stem>`: the probe records the client name
# `probe`, and the stem is the `--lane` the run booted.
PROBE_LEAF_SUFFIX="__probe__anthropic-api"
PROBE_LEAF_FP_SUFFIX="__probe__anthropic-api.front-proxy"

# The script's CODE, comments stripped. The live-daemon greps below are
# about what the runner DOES, and the runner's own header explains at
# length why it must not do several of those things -- a whole-file grep
# would fire on the explanation.
code_lines() {
    sed 's/#.*$//' "$1"
}

# Bind a port with the listener and print `<pid> <port>`. Used to OCCUPY a
# port so the runner's probe has something real to skip.
#
# The listener's own output goes to /dev/null: this function is called in
# a command substitution, and a background child holding the substitution
# pipe open would block the caller until the child exits.
occupy_port() {
    local work="$1" port="$2"
    python3 "$work/bin/listener.py" "$port" >/dev/null 2>&1 &
    local pid=$!
    local i=0
    while [ "$i" -lt 40 ]; do
        if curl -fsS -m 2 "http://127.0.0.1:$port/health" >/dev/null 2>&1; then
            printf '%s\n' "$pid"
            return 0
        fi
        sleep 0.1
        i=$((i + 1))
    done
    kill "$pid" 2>/dev/null
    printf '\n'
    return 1
}

# A port nothing is listening on right now, drawn high so it does not
# collide with a conventionally-configured local service.
free_port() {
    local candidate i=0
    while [ "$i" -lt 200 ]; do
        candidate=$((21000 + RANDOM % 4000))
        if ! ss -ltn 2>/dev/null | awk -v p=":$candidate" \
            'NR > 1 && index($4, p) == length($4) - length(p) + 1 { found = 1 } END { exit !found }'; then
            printf '%s\n' "$candidate"
            return 0
        fi
        i=$((i + 1))
    done
    return 1
}

EXPECTED_SHA="$(sha256sum "$LANE_CONFIG" | cut -d' ' -f1)"

# --- Case 1: a full run is hermetic, pinned, and lands a fixture ------
# One healthy run carries most of the contract: the workspace the driver
# sees, the pins it sees, and the fixture the rig lands from the trace the
# runner captured off the daemon's stderr.
#
# Case 1's case file claims `cache-breakpoints` (a pattern no default
# anywhere uses, so its assertions are about the derivation), so the canned
# trace is the one that EXHIBITS breakpoints -- the rig's promotion gate
# reads the recorded claim against the captured bytes.
work="$(make_work)"
canned_trace_cache_breakpoints >"$work/canned-trace.log"
port_a="$(free_port)"
rc=0
# The inherited proxy carriers are what make the two no-carrier
# assertions below non-vacuous: a base-url run must CLEAR carriers the
# caller's environment already holds, not merely decline to add them.
ROUTECTL_DRIVER_PROXY_URL="http://127.0.0.1:1" \
ROUTECTL_DRIVER_PROXY_CA="/inherited/must-not-survive.pem" \
ROUTECTL_DRIVER_PORT_MIN="$port_a" ROUTECTL_DRIVER_PORT_MAX="$port_a" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-01 || rc=$?
check "a healthy run exits 0" "0" "$rc"

if [ -f "$work/probe.txt" ]; then
    echo "PASS: the driver command ran in the hermetic workspace"

    # Hermeticity. The driven client sees a HOME that is not the real one
    # and an EMPTY one at that: anything reachable from HOME is content a
    # client's own tool output can pull into a request body.
    probe_home="$(probe_get "$work" home)"
    check_ne "the driven HOME is not the invoking HOME" "$HOME" "$probe_home"
    case "$probe_home" in
        "$work"/runs/*) echo "PASS: the driven HOME lives under the run workspace" ;;
        *)
            echo "FAIL: the driven HOME is outside the run workspace: $probe_home"
            fails=$((fails + 1))
            ;;
    esac
    check "the driven HOME is empty at boot" "" "$(probe_get "$work" home_entries)"

    probe_cwd="$(probe_get "$work" cwd)"
    check_ne "the driven cwd is not the invoking cwd" "$work/repo" "$probe_cwd"
    check "the driven cwd is a git work tree" "true" "$(probe_get "$work" git_repo)"
    check "the driven git author name is synthetic" "Fixture Driver" \
        "$(probe_get "$work" git_name)"
    check "the driven git author email is synthetic" "driver@fixtures.invalid" \
        "$(probe_get "$work" git_email)"

    # The config path the daemon resolves is
    # `$XDG_CONFIG_HOME/routectl/config.toml`; an XDG root without the
    # `routectl/` subdir boots the daemon against the caller's real config.
    check "the daemon's XDG carries the routectl/ subdir with the lane config" "yes" \
        "$(cat "$work/stub.pid.config" 2>/dev/null)"
    # The driven client gets a config root of its own, EMPTY: the daemon's
    # root holds the lane config, the MITM CA and, on a managed-login lane,
    # the login file, none of which a client tool should find in its own
    # config tree.
    daemon_xdg="$(cat "$work/stub.pid.xdg" 2>/dev/null)"
    check_ne "the daemon's XDG root is recorded (control)" "" "$daemon_xdg"
    check_ne "the driven XDG is not the daemon's XDG" "$daemon_xdg" "$(probe_get "$work" xdg)"
    check "the driven XDG exists" "yes" "$(probe_get "$work" xdg_is_dir)"
    check "the driven XDG is empty" "" "$(probe_get "$work" xdg_entries)"

    # The five pins plus the base URL are the driver's whole interface.
    check "the case id pin reaches the driver" "driver-selftest-01" \
        "$(probe_get "$work" case_id)"
    check "the config sha pin reaches the driver" "$EXPECTED_SHA" \
        "$(probe_get "$work" config_sha)"
    check "the connection mode pin defaults to base-url" "base-url" \
        "$(probe_get "$work" connection_mode)"
    check "the wire pattern pin reaches the driver" "$SELFTEST_CASE_PATTERN_01" \
        "$(probe_get "$work" wire_pattern)"
    # Exported for a driver to echo into its own logs, exactly as the other
    # four are. Nothing in scripts/drivers/ reads it -- the rig is the
    # enforcer -- but a pin the driver environment cannot see would leave a
    # failed run unattributable from the driver's own record.
    check "the expected ingress pin reaches the driver" "anthropic" \
        "$(probe_get "$work" expected_ingress)"
    check "the base url pin names the selected port" "http://127.0.0.1:$port_a" \
        "$(probe_get "$work" base_url)"
    check "the daemon answered the driver's own health probe" \
        '{"status":"ok","version":"stub"}' "$(probe_get "$work" health)"

    # base-url exports NO proxy carrier: a driver treats the carriers'
    # presence as front-proxy intent, so a base-url run that leaked them
    # would point a client at a listener this run never started.
    check "a base-url run exports no proxy url" "" "$(probe_get "$work" proxy_url)"
    check "a base-url run exports no proxy ca" "" "$(probe_get "$work" proxy_ca)"
else
    echo "FAIL: the driver command never ran (runner log: $work/runner.log)"
    sed -n '1,20p' "$work/runner.log"
    fails=$((fails + 9))
fi

# The pins must reach the RIG too, not just the driver: meta.json is where
# a rerun comparison reads them back.
meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-01${PROBE_LEAF_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    echo "PASS: the rig lands the fixture at <lane>/<case_id>__<driver>__<lane config stem>"
    check "meta.case_id carries the pin" "driver-selftest-01" \
        "$(meta_get "$meta" case_id)"
    check "meta.client.driver carries the name the driver recorded" "probe" \
        "$(meta_get "$meta" client.driver)"
    check "meta.config_variant carries the --lane config stem" "anthropic-api" \
        "$(meta_get "$meta" config_variant)"
    check "meta.config_sha carries the committed config's sha" "$EXPECTED_SHA" \
        "$(meta_get "$meta" config_sha)"
    check "meta.client.connection_mode carries the pin" "base-url" \
        "$(meta_get "$meta" client.connection_mode)"
    check "meta.lane is the normalized lane" "anthropic-api" \
        "$(meta_get "$meta" lane)"
    # The wire pattern is DERIVED, so the expectation is read out of the
    # case file the runner read -- not restated here. A restated constant
    # would still pass if the runner stopped reading the case entirely,
    # which is the whole failure the derivation exists to prevent. Read
    # with a plain JSON parse rather than through validate_case.py, so the
    # producer and the expectation do not share a reader.
    case_pattern="$(python3 -c 'import json,sys
print(json.load(open(sys.argv[1]))["wire_pattern"])' \
        "$work/repo/scripts/drivers/cases/driver-selftest-01.json")"
    check "the case file under test declares the pattern the run should record" \
        "$SELFTEST_CASE_PATTERN_01" "$case_pattern"
    check "meta.wire_pattern equals the case file's own wire_pattern" \
        "$case_pattern" "$(meta_get "$meta" wire_pattern)"
else
    echo "FAIL: no fixture landed at $meta (runner log: $work/runner.log)"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 9))
fi

# Teardown: the run's own daemon pid is gone, and the workspace with it.
stub_pid="$(cat "$work/stub.pid" 2>/dev/null || true)"
if [ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null; then
    echo "FAIL: the run leaked its daemon (pid $stub_pid still alive)"
    kill -9 "$stub_pid" 2>/dev/null
    fails=$((fails + 1))
else
    echo "PASS: a completed run leaves no daemon behind"
fi
# The stub records the MITM port only when `--mitm-port` arrived on its
# argv, so an absent record is the assertion that a base-url boot passed
# none.
check "a base-url run passes no --mitm-port to serve" "no" \
    "$([ -e "$work/stub.mitm-port" ] && echo yes || echo no)"
run_dir_count="$(find "$work/runs" -maxdepth 1 -name 'routectl-driver.*' | wc -l)"
check "a completed run removes its workspace" "0" "$run_dir_count"
rm -rf "$work"

# --- Case 2: front-proxy wires two ports and both carriers ------------
# With the mode hardcoded, a front-proxy capture would land labelled
# base-url and a cross-mode comparison would read as client drift. And
# with ONE port, the MITM listener would collide with the HTTP listener
# -- the exact collision `validate_mitm_config` refuses at startup -- so
# the run draws two distinct ports and passes both on argv.

# Two CONSECUTIVE free ports, so the runner's window contains exactly the
# two ports the assertions below expect.
free_port_pair() {
    local candidate i=0
    while [ "$i" -lt 200 ]; do
        candidate="$(free_port)" || return 1
        if ! ss -ltn 2>/dev/null | awk -v p=":$((candidate + 1))" \
            'NR > 1 && index($4, p) == length($4) - length(p) + 1 { found = 1 } END { exit !found }'; then
            printf '%s\n' "$candidate"
            return 0
        fi
        i=$((i + 1))
    done
    return 1
}

work="$(make_work)"
# The trace carries the MITM seam header because the rig refuses to promote
# a front-proxy fixture whose captured headers do not prove transit -- an
# environment carrier states intent, the seam header is the evidence.
canned_trace_front_proxy >"$work/canned-trace.log"
pair_lo="$(free_port_pair)"
pair_hi=$((pair_lo + 1))
rc=0
ROUTECTL_DRIVER_PORT_MIN="$pair_lo" ROUTECTL_DRIVER_PORT_MAX="$pair_hi" \
    runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode front-proxy || rc=$?
check "a front-proxy run against the front-proxy lane exits 0" "0" "$rc"
check "the explicit connection mode reaches the driver" "front-proxy" \
    "$(probe_get "$work" connection_mode)"

# Two DISTINCT ports, both read back off the stub's own argv record: the
# HTTP port and the MITM port are what the daemon actually received, not
# what the runner logged.
http_port="$(cat "$work/stub.port" 2>/dev/null || true)"
mitm_port="$(cat "$work/stub.mitm-port" 2>/dev/null || true)"
check "a front-proxy run passes --mitm-port to serve" "yes" \
    "$([ -n "$mitm_port" ] && echo yes || echo no)"
check_ne "the two selected ports are never equal" "$http_port" "$mitm_port"
if [ -n "$mitm_port" ] && [ "$mitm_port" -ge "$pair_lo" ] && [ "$mitm_port" -le "$pair_hi" ]; then
    echo "PASS: the MITM port came out of the probe window"
else
    echo "FAIL: the MITM port '$mitm_port' is outside [$pair_lo,$pair_hi]"
    fails=$((fails + 1))
fi

# The two proxy carriers reach the driver environment: the URL names the
# MITM port the stub received, and the CA path points into the run's XDG
# root at the path the daemon mints -- readable, because the stub minted
# it exactly there.
check "the proxy url carrier names the MITM port" \
    "http://127.0.0.1:$mitm_port" "$(probe_get "$work" proxy_url)"
case "$(probe_get "$work" proxy_ca)" in
    */daemon-xdg/routectl/mitm-certs/current/mitm-ca-cert.pem)
        echo "PASS: the proxy ca carrier names the daemon-XDG minted CA path" ;;
    *)
        echo "FAIL: the proxy ca carrier is '$(probe_get "$work" proxy_ca)'"
        fails=$((fails + 1))
        ;;
esac
check "the CA the carrier names is readable from the driver" "yes" \
    "$(probe_get "$work" proxy_ca_readable)"

meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-02${PROBE_LEAF_FP_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    check "the explicit connection mode reaches meta.json" "front-proxy" \
        "$(meta_get "$meta" client.connection_mode)"
    check "the front-proxy config stem reaches meta.config_variant" \
        "anthropic-api.front-proxy" "$(meta_get "$meta" config_variant)"
else
    echo "FAIL: no fixture landed for the front-proxy case"
    fails=$((fails + 1))
fi
# The sha pins the FRONT-PROXY lane's committed bytes, not the base
# lane's: the two configs hash differently by exactly the [mitm] block.
check "the front-proxy run hashes the front-proxy lane config" \
    "$(sha256sum "$HERE/drivers/config/anthropic-api.front-proxy.toml" | cut -d' ' -f1)" \
    "$(probe_get "$work" config_sha)"
rm -rf "$work"

# --- Case 2a: MITM readiness is a gate; /health is not enough ----------
# MITM startup failure is NON-FATAL to the daemon (serve.rs logs and
# keeps serving), so a healthy /health does not prove the front-proxy
# listener exists -- a runner that trusted it would drive a client whose
# proxied CONNECT hits nothing. The runner therefore gates a front-proxy
# run on the structured listening line for the SELECTED MITM port plus a
# readable CA, with its own exit 8, distinct from the unhealthy-daemon 3
# so the operator debugging "healthy daemon, dead proxy" is not sent to
# the health layer. Case 2 above is the PAIRED CONTROL: the same gate
# lets a ready listener through, so the three refusals below are not a
# gate that refuses everything. The stub emits the listening line WITH
# the ANSI escapes the real trace carries, so Case 2 passing also proves
# the runner strips them before its anchored match.

# Leg 1: the listening line never appears. The stub answers /health but
# stays silent about the proxy, which is exactly what a non-fatal MITM
# startup failure that logged nothing recognizable looks like.
work="$(make_work)"
canned_trace_front_proxy >"$work/canned-trace.log"
pair_lo="$(free_port_pair)"
pair_hi=$((pair_lo + 1))
rc=0
STUB_MITM_MODE=silent \
ROUTECTL_DRIVER_PORT_MIN="$pair_lo" ROUTECTL_DRIVER_PORT_MAX="$pair_hi" \
    runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode front-proxy --timeout 2 || rc=$?
check "a missing MITM listening line exits 8" "8" "$rc"
check_log "the exit-8 message names the front-proxy listener, not the health layer" \
    "MITM front-proxy listener" "$work/runner.log"
if grep -qF "never became healthy" "$work/runner.log"; then
    echo "FAIL: the proxy-layer failure reused the unhealthy-daemon message"
    fails=$((fails + 1))
else
    echo "PASS: the proxy-layer failure never claims the daemon was unhealthy"
fi
check_log "the exit-8 path prints the trace tail, as the health gate does" \
    "--- tail of" "$work/runner.log"
if [ -f "$work/probe.txt" ]; then
    echo "FAIL: the driver ran against a dead front-proxy listener"
    fails=$((fails + 1))
else
    echo "PASS: the driver never runs when the front-proxy listener is not ready"
fi
stub_pid="$(cat "$work/stub.pid" 2>/dev/null || true)"
if [ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null; then
    echo "FAIL: the exit-8 run leaked its daemon (pid $stub_pid still alive)"
    kill -9 "$stub_pid" 2>/dev/null
    fails=$((fails + 1))
else
    echo "PASS: an exit-8 run kills the daemon it started"
fi
if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-02${PROBE_LEAF_FP_SUFFIX}" ]; then
    echo "FAIL: the exit-8 run landed a fixture"
    fails=$((fails + 1))
else
    echo "PASS: the exit-8 run lands no fixture"
fi
rm -rf "$work"

# Leg 2: the daemon logs its MITM startup-error line. That line is a
# terminal verdict -- the proxy will never come up -- so the runner must
# fail fast on it instead of waiting out the timeout: asserted by giving
# the run a deadline far longer than the wall-clock bound below.
work="$(make_work)"
canned_trace_front_proxy >"$work/canned-trace.log"
pair_lo="$(free_port_pair)"
pair_hi=$((pair_lo + 1))
rc=0
leg_started="$(date +%s)"
STUB_MITM_MODE=startup-error \
ROUTECTL_DRIVER_PORT_MIN="$pair_lo" ROUTECTL_DRIVER_PORT_MAX="$pair_hi" \
    runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode front-proxy --timeout 30 || rc=$?
leg_elapsed=$(( $(date +%s) - leg_started ))
check "an MITM startup-error line in the trace exits 8" "8" "$rc"
check_log "the startup-error message names the proxy layer" \
    "MITM front-proxy listener failed to start" "$work/runner.log"
if [ "$leg_elapsed" -lt 15 ]; then
    echo "PASS: the startup-error verdict fails fast instead of waiting out the timeout"
else
    echo "FAIL: the startup-error leg took ${leg_elapsed}s against a 30s timeout"
    fails=$((fails + 1))
fi
rm -rf "$work"

# Leg 3: the listening line appears but the CA the runner exports is not
# there to read. A client told to trust a CA it cannot open fails its
# own way; the runner refuses first, at the same layer, same exit.
work="$(make_work)"
canned_trace_front_proxy >"$work/canned-trace.log"
pair_lo="$(free_port_pair)"
pair_hi=$((pair_lo + 1))
rc=0
STUB_MITM_MODE=no-ca \
ROUTECTL_DRIVER_PORT_MIN="$pair_lo" ROUTECTL_DRIVER_PORT_MAX="$pair_hi" \
    runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode front-proxy --timeout 2 || rc=$?
check "a missing CA exits 8" "8" "$rc"
check_log "the missing-CA message names the CA path" \
    "CA is not readable" "$work/runner.log"
rm -rf "$work"

# Leg 3b: a listening line for a port the run never selected does not
# satisfy the gate. The line names the port the client's proxied CONNECT
# must reach; a gate satisfied by ANY listening line would pass against
# a listener bound somewhere the exported carrier does not point.
work="$(make_work)"
canned_trace_front_proxy >"$work/canned-trace.log"
pair_lo="$(free_port_pair)"
pair_hi=$((pair_lo + 1))
rc=0
STUB_MITM_MODE=wrong-port \
ROUTECTL_DRIVER_PORT_MIN="$pair_lo" ROUTECTL_DRIVER_PORT_MAX="$pair_hi" \
    runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode front-proxy --timeout 2 || rc=$?
check "a listening line for an unselected port exits 8" "8" "$rc"
check_log "the wrong-port failure names the port the run selected" \
    "MITM front-proxy listener on port" "$work/runner.log"
rm -rf "$work"

# Leg 4: base-url runs gain NO gate and NO new exit path. A base-url boot
# passes no --mitm-port, so its trace holds no listening line and no CA
# is ever minted -- the exact conditions the gate refuses -- and the run
# must still exit 0 without a word about the proxy layer.
work="$(make_work)"
port_fp="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_fp" ROUTECTL_DRIVER_PORT_MAX="$port_fp" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-02 || rc=$?
check "a base-url run with no listening line and no CA still exits 0" "0" "$rc"
if grep -qF "MITM front-proxy listener" "$work/runner.log"; then
    echo "FAIL: a base-url run mentions the front-proxy readiness gate"
    fails=$((fails + 1))
else
    echo "PASS: a base-url run never touches the front-proxy readiness gate"
fi
rm -rf "$work"

# --- Case 2b: mode/config coherence refuses BOTH mismatches ------------
# Each committed config means exactly one mode. front-proxy against the
# base lane has no [mitm] block to bind a listener from; base-url against
# the front-proxy lane binds a listener nobody drives on a port nobody
# probed. Both refusals fire before any daemon boots.
work="$(make_work)"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-02 \
    --connection-mode front-proxy || rc=$?
check "front-proxy against a lane with no [mitm] block is a usage error" "2" "$rc"
check_log "the refusal names the missing [mitm] block" "requires a [mitm] block" \
    "$work/runner.log"
check "the front-proxy mismatch refusal precedes any daemon boot" "no" \
    "$([ -f "$work/stub.pid" ] && echo yes || echo no)"

rc=0
runner_run "$work" --lane anthropic-api.front-proxy --case driver-selftest-02 \
    --connection-mode base-url || rc=$?
check "base-url against a lane carrying [mitm] is a usage error" "2" "$rc"
check_log "the refusal names the [mitm]-carrying config" "carries a [mitm] block" \
    "$work/runner.log"
check "the base-url mismatch refusal precedes any daemon boot" "no" \
    "$([ -f "$work/stub.pid" ] && echo yes || echo no)"

# An unknown mode is refused in the same place, before any boot.
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-02 \
    --connection-mode sidecar || rc=$?
check "an unsupported connection mode is a usage error" "2" "$rc"
check_log "the refusal names the unsupported mode" "unsupported --connection-mode" \
    "$work/runner.log"
rm -rf "$work"

# --- Case 3: the port probe skips an occupied port ---------------------
# A fixed "probably free" port is the failure this guards: a bind failure
# on an occupied port leaves the OTHER listener answering /health, so the
# run proceeds against someone else's daemon.
work="$(make_work)"
taken="$(free_port)"
spare="$(free_port)"
while [ "$spare" = "$taken" ]; do spare="$(free_port)"; done
# `free_port` draws at random, so order the two into a valid window.
if [ "$spare" -lt "$taken" ]; then
    swap="$taken"
    taken="$spare"
    spare="$swap"
fi
occupant="$(occupy_port "$work" "$taken")"
if [ -n "$occupant" ]; then
    rc=0
    ROUTECTL_DRIVER_PORT_MIN="$taken" ROUTECTL_DRIVER_PORT_MAX="$spare" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-03 || rc=$?
    check "a run whose window contains an occupied port exits 0" "0" "$rc"
    chosen="$(cat "$work/stub.port" 2>/dev/null || true)"
    check_ne "the runner did not pick the occupied port" "$taken" "$chosen"
    if [ -n "$chosen" ] && [ "$chosen" -ge "$taken" ] && [ "$chosen" -le "$spare" ]; then
        echo "PASS: the runner picked another port inside its window"
    else
        echo "FAIL: the runner picked '$chosen', outside [$taken,$spare]"
        fails=$((fails + 1))
    fi
    kill "$occupant" 2>/dev/null
    wait "$occupant" 2>/dev/null
else
    echo "FAIL: could not occupy port $taken to test the port probe"
    fails=$((fails + 3))
fi
rm -rf "$work"

# --- Case 4: a daemon that never answers aborts the run ---------------
# The health poll is a PRECONDITION. Without it the run drives a daemon
# that is not there and the rig lands a fixture off an empty trace, or
# worse, off whatever the port's real occupant did.
work="$(make_work)"
port_d="$(free_port)"
rc=0
STUB_MODE=deaf ROUTECTL_DRIVER_PORT_MIN="$port_d" ROUTECTL_DRIVER_PORT_MAX="$port_d" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-04 --timeout 2 || rc=$?
check "a daemon that never answers aborts with the health exit code" "3" "$rc"
check_log "the abort names the unhealthy daemon" "never became healthy" \
    "$work/runner.log"
if [ -f "$work/probe.txt" ]; then
    echo "FAIL: the driver ran against a daemon that never became healthy"
    fails=$((fails + 1))
else
    echo "PASS: the driver never runs when the daemon is unhealthy"
fi
stub_pid="$(cat "$work/stub.pid" 2>/dev/null || true)"
if [ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null; then
    echo "FAIL: the aborted run leaked its daemon (pid $stub_pid still alive)"
    kill -9 "$stub_pid" 2>/dev/null
    fails=$((fails + 1))
else
    echo "PASS: an aborted run kills the daemon it started"
fi
if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-04${PROBE_LEAF_SUFFIX}" ]; then
    echo "FAIL: the aborted run landed a fixture"
    fails=$((fails + 1))
else
    echo "PASS: the aborted run lands no fixture"
fi
rm -rf "$work"

# --- Case 5: a signal mid-run still tears the daemon down -------------
# The cleanup trap, not the happy path, is what keeps an interrupted
# capture from leaving a daemon holding a port for the rest of the
# session. The driver here sleeps, so the signal lands mid-run.
#
# The signal is SIGTERM, deliberately, and it goes to the RUNNER alone.
# A terminal SIGINT reaches the whole foreground process group, so the
# stub daemon would die of its own signal whether or not the runner
# cleaned up -- the assertion would pass against a runner with no trap at
# all. SIGTERM to one pid leaves the daemon's fate entirely to the trap,
# which is the only version of this case that can fail.
work="$(make_work)"
port_e="$(free_port)"
(
    cd "$work/repo" || exit 2
    ROUTECTL_BIN="$work/bin/routectl-stub" \
    STUB_PID_FILE="$work/stub.pid" \
    STUB_PORT_FILE="$work/stub.port" \
    STUB_TRACE_FILE="$work/canned-trace.log" \
    STUB_LISTENER="$work/bin/listener.py" \
    ROUTECTL_DRIVER_PORT_MIN="$port_e" \
    ROUTECTL_DRIVER_PORT_MAX="$port_e" \
        exec bash scripts/capture_driver.sh --lane anthropic-api \
        --work "$work/runs" --case driver-selftest-05 \
        --expected-ingress anthropic -- sleep 60
) >"$work/runner.log" 2>&1 &
runner_pid=$!
# Wait for the daemon to be up before signalling, so the signal lands
# while there IS something to leak.
i=0
while [ "$i" -lt 60 ] && ! curl -fsS -m 1 "http://127.0.0.1:$port_e/health" >/dev/null 2>&1; do
    sleep 0.25
    i=$((i + 1))
done
if curl -fsS -m 1 "http://127.0.0.1:$port_e/health" >/dev/null 2>&1; then
    echo "PASS: the interrupted run had a live daemon to leak"
    stub_pid="$(cat "$work/stub.pid" 2>/dev/null || true)"
    kill -TERM "$runner_pid" 2>/dev/null
    wait "$runner_pid" 2>/dev/null
    i=0
    while [ "$i" -lt 40 ] && kill -0 "$stub_pid" 2>/dev/null; do
        sleep 0.1
        i=$((i + 1))
    done
    if [ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null; then
        echo "FAIL: an interrupted run leaked its daemon (pid $stub_pid still alive)"
        kill -9 "$stub_pid" 2>/dev/null
        fails=$((fails + 1))
    else
        echo "PASS: an interrupted run kills the daemon it started"
    fi
    if curl -fsS -m 1 "http://127.0.0.1:$port_e/health" >/dev/null 2>&1; then
        echo "FAIL: something still answers on the interrupted run's port"
        fails=$((fails + 1))
    else
        echo "PASS: the interrupted run's port is free again"
    fi
else
    echo "FAIL: the daemon never came up, so the trap case proves nothing"
    kill -TERM "$runner_pid" 2>/dev/null
    wait "$runner_pid" 2>/dev/null
    fails=$((fails + 3))
fi
rm -rf "$work"

# --- Case 6: the sha is the committed config's, invariant across runs --
# If the runner hashed a port-patched copy instead, every run would carry
# a unique sha and `meta.config_sha` could no longer tell a config change
# from a fresh run -- the one question it exists to answer.
work="$(make_work)"
port_f="$(free_port)"
port_g="$(free_port)"
while [ "$port_g" = "$port_f" ]; do port_g="$(free_port)"; done
ROUTECTL_DRIVER_PORT_MIN="$port_f" ROUTECTL_DRIVER_PORT_MAX="$port_f" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-06 || true
sha_first="$(probe_get "$work" config_sha)"
port_first="$(probe_get "$work" port)"
ROUTECTL_DRIVER_PORT_MIN="$port_g" ROUTECTL_DRIVER_PORT_MAX="$port_g" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-06 || true
sha_second="$(probe_get "$work" config_sha)"
port_second="$(probe_get "$work" port)"
check_ne "the two runs used different ports" "$port_first" "$port_second"
check "the sha is the committed lane config's" "$EXPECTED_SHA" "$sha_first"
check "the sha is invariant across runs on different ports" "$sha_first" "$sha_second"
rm -rf "$work"

# --- Case 7: usage errors fail closed, before anything boots ----------
work="$(make_work)"
rc=0
runner_run "$work" --lane no-such-lane --case driver-selftest-07 || rc=$?
check "an unknown lane is a usage error" "2" "$rc"
check_log "the refusal names the missing lane config" "no committed config for lane" \
    "$work/runner.log"
rc=0
(
    cd "$work/repo" || exit 2
    bash scripts/capture_driver.sh --lane anthropic-api --case driver-selftest-07 \
        --expected-ingress anthropic
) >"$work/runner.log" 2>&1 || rc=$?
check "a missing driver command is a usage error" "2" "$rc"
check_log "the refusal names the missing driver command" "no driver command given" \
    "$work/runner.log"
rc=0
(
    cd "$work/repo" || exit 2
    bash scripts/capture_driver.sh --case driver-selftest-07 \
        --expected-ingress anthropic -- true
) >"$work/runner.log" 2>&1 || rc=$?
check "a missing lane is a usage error" "2" "$rc"
# An inverted window makes the modulo in the port draw a modulo by a
# non-positive number, which yields a candidate OUTSIDE the window: the
# caller silently gets a port it did not ask for.
rc=0
ROUTECTL_DRIVER_PORT_MIN=23000 ROUTECTL_DRIVER_PORT_MAX=22000 \
    runner_run "$work" --lane anthropic-api --case driver-selftest-07 || rc=$?
check "an inverted port window is a usage error" "2" "$rc"
check_log "the refusal names the inverted window" "is inverted" "$work/runner.log"
rm -rf "$work"

# --- Case 7b: the (lane, variant) convention resolves by the DOT -------
# A variant is a FILENAME, not a mechanism: `<lane>.<variant>` reads
# `config/<lane>.<variant>.toml` through the same one-line resolution every
# lane uses. Nothing here special-cases the dot, which is exactly why it
# needs pinning -- a contributor who commits
# `config/<lane>-<variant>.toml` must get a refusal rather than a run that
# boots the BASE lane and lands a fixture pinned to the wrong config sha.
#
# The accept leg asserts the SHA, not the exit status: a mis-resolve to the
# base lane would also exit 0, and the sha is the only value that names
# which file actually booted.
work="$(make_work)"
canned_trace_front_proxy >"$work/canned-trace.log"
VARIANT_CONFIG="$HERE/drivers/config/anthropic-api.front-proxy.toml"
VARIANT_SHA="$(sha256sum "$VARIANT_CONFIG" | cut -d' ' -f1)"
check_ne "the variant config is not byte-identical to its base lane" \
    "$EXPECTED_SHA" "$VARIANT_SHA"
pair_v="$(free_port_pair)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$pair_v" ROUTECTL_DRIVER_PORT_MAX="$((pair_v + 1))" \
    runner_run "$work" --lane anthropic-api.front-proxy \
    --case driver-selftest-02 --connection-mode front-proxy || rc=$?
check "a dotted lane name runs" "0" "$rc"
check "a dotted lane name resolves to the DOTTED config file" \
    "$VARIANT_SHA" "$(probe_get "$work" config_sha)"

# The hyphenated misspelling, with THAT file present and the dotted one
# gone: the refusal must come from resolution, not from an empty config
# dir. A runner that stripped or normalized the separator would boot the
# hyphenated file under the dotted name and land a fixture whose
# `config_sha` names a file the operator never chose.
mv "$work/repo/scripts/drivers/config/anthropic-api.front-proxy.toml" \
    "$work/repo/scripts/drivers/config/anthropic-api-front-proxy.toml"
# The accept leg above left this run's pid record behind, so it is cleared
# before the assertion that the refusal booted nothing.
rm -f "$work/stub.pid"
rc=0
runner_run "$work" --lane anthropic-api.front-proxy \
    --case driver-selftest-02 --connection-mode front-proxy || rc=$?
check "a dotted lane whose only committed file is hyphenated is a usage error" \
    "2" "$rc"
check_log "the refusal names the DOTTED path it looked for" \
    "anthropic-api.front-proxy.toml" "$work/runner.log"
check "the mis-resolved run booted no daemon" "no" \
    "$([ -f "$work/stub.pid" ] && echo yes || echo no)"

# The mirror leg: the hyphenated NAME must not reach the dotted file
# either. Without it, "the hyphen is refused" could hold merely because
# one file was missing rather than because the name is taken literally.
mv "$work/repo/scripts/drivers/config/anthropic-api-front-proxy.toml" \
    "$work/repo/scripts/drivers/config/anthropic-api.front-proxy.toml"
rc=0
runner_run "$work" --lane anthropic-api-front-proxy \
    --case driver-selftest-02 --connection-mode front-proxy || rc=$?
check "a hyphenated lane name never resolves to the dotted twin" "2" "$rc"
check_log "the mirror refusal names the HYPHENATED path" \
    "anthropic-api-front-proxy.toml" "$work/runner.log"
rm -rf "$work"

# --- Case 8: a failing driver aborts before the rig runs --------------
# A driver that failed produced no dialogue, so a fixture from its trace
# would be evidence of nothing.
work="$(make_work)"
port_h="$(free_port)"
rc=0
(
    cd "$work/repo" || exit 2
    ROUTECTL_BIN="$work/bin/routectl-stub" \
    STUB_PID_FILE="$work/stub.pid" \
    STUB_PORT_FILE="$work/stub.port" \
    STUB_TRACE_FILE="$work/canned-trace.log" \
    STUB_LISTENER="$work/bin/listener.py" \
    ROUTECTL_DRIVER_PORT_MIN="$port_h" \
    ROUTECTL_DRIVER_PORT_MAX="$port_h" \
        bash scripts/capture_driver.sh --lane anthropic-api \
        --work "$work/runs" --case driver-selftest-08 \
        --expected-ingress anthropic -- sh -c 'exit 7'
) >"$work/runner.log" 2>&1 || rc=$?
check "a failing driver aborts with the driver exit code" "4" "$rc"
check_log "the abort reports the driver's status" "driver command exited 7" \
    "$work/runner.log"
if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-08${PROBE_LEAF_SUFFIX}" ]; then
    echo "FAIL: a failing driver still landed a fixture"
    fails=$((fails + 1))
else
    echo "PASS: a failing driver lands no fixture"
fi
stub_pid="$(cat "$work/stub.pid" 2>/dev/null || true)"
if [ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null; then
    echo "FAIL: the failed run leaked its daemon (pid $stub_pid still alive)"
    kill -9 "$stub_pid" 2>/dev/null
    fails=$((fails + 1))
else
    echo "PASS: a failed driver run kills the daemon it started"
fi
rm -rf "$work"

# --- Case 8b: a repo-relative driver path resolves from the invoking dir
# The documented form is `-- scripts/drivers/<driver>.sh` from the repo
# root, but the driver is exec'd with cwd set to the run workspace, where
# that relative path names nothing. The probe is placed at a relative path
# that exists ONLY under the invoking directory, so a runner that leaves the
# path unanchored fails the driver step (exit 4) instead of running it.
work="$(make_work)"
cp "$work/bin/probe-driver" "$work/repo/scripts/drivers/probe-driver.sh"
port_r="$(free_port)"
relative_run() {
    local driver_path="$1"
    (
        cd "$work/repo" || exit 2
        ROUTECTL_BIN="$work/bin/routectl-stub" \
        STUB_PID_FILE="$work/stub.pid" \
        STUB_PORT_FILE="$work/stub.port" \
        STUB_TRACE_FILE="$work/canned-trace.log" \
        STUB_LISTENER="$work/bin/listener.py" \
        PROBE_OUT="$work/probe.txt" \
        PROBE_CLIENT_NAME=probe \
        ROUTECTL_DRIVER_PORT_MIN="$port_r" \
        ROUTECTL_DRIVER_PORT_MAX="$port_r" \
            bash scripts/capture_driver.sh --lane anthropic-api \
            --work "$work/runs" --case driver-selftest-08 \
            --expected-ingress anthropic -- "$driver_path"
    ) >"$work/runner.log" 2>&1
}
rc=0
relative_run scripts/drivers/probe-driver.sh || rc=$?
check "a repo-relative driver path runs from the run workspace" "0" "$rc"
check "the relative driver actually ran" "yes" \
    "$([ -f "$work/probe.txt" ] && echo yes || echo no)"
check "the relative driver still runs with cwd in the run workspace" "$work/runs" \
    "$(dirname "$(dirname "$(probe_get "$work" cwd)")")"
rm -f "$work/probe.txt"
rc=0
relative_run scripts/drivers/no-such-driver.sh || rc=$?
check "a relative driver path naming no file is a usage error" "2" "$rc"
check_log "the refusal names the unresolved driver" "is not an executable file" \
    "$work/runner.log"
rm -rf "$work"

# --- Case 9: the rig's verdict is MAPPED, not collapsed ---------------
# A trace holding no completed request and a trace holding a fixture the
# rig refuses are two different verdicts (retryable vs a defect), and a
# blanket non-zero -> 5 mapping in the runner makes the rig's distinction
# unobservable to anything calling this script. Both directions are
# asserted here because the pair IS the contract.
work="$(make_work)"
canned_trace_no_completion >"$work/canned-trace.log"
port_i="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_i" ROUTECTL_DRIVER_PORT_MAX="$port_i" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-09 || rc=$?
check "a run whose trace holds no completed request exits 7" "7" "$rc"
check_log "the exit-7 message names the case" "driver-selftest-09" \
    "$work/runner.log"
# Keyed on a substring UNIQUE to the RIG's message, not the shared
# "landed no fixture" phrase both producers emit: with the shared phrase this
# assertion passed when either producer's line was deleted, so the rig's
# machine-facing half (the one carrying the trace path) was unpinned here.
check_log "the rig's own zero-landing message reaches the runner log" \
    "holds no completed request" "$work/runner.log"
if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-09${PROBE_LEAF_SUFFIX}" ]; then
    echo "FAIL: a run that landed no fixture created a corpus directory"
    fails=$((fails + 1))
else
    echo "PASS: a run that landed no fixture creates no corpus directory"
fi
rm -rf "$work"

# The other half of the mapping: a rig REFUSAL still exits 5. Driver mode
# refuses a fixture carrying only half its structural evidence, so this
# trace completes a request and then loses it at the landing gate.
work="$(make_work)"
canned_trace_half_structural >"$work/canned-trace.log"
port_j="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_j" ROUTECTL_DRIVER_PORT_MAX="$port_j" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-09b || rc=$?
check "a rig refusal still exits 5, not 7" "5" "$rc"
check_log "the exit-5 message reports a refusal" "refused the fixture" \
    "$work/runner.log"
rm -rf "$work"

# THE THIRD WAY to land nothing, and the boundary that could collapse: the
# rig's wire-pattern check is a SELECTOR over the several requests one
# agentic turn produces, so `captured=0` now splits. Candidates existed and
# none exhibited the claim -> a CASE DEFECT (exit 5, never retry).
# Zero candidates -> retryable (exit 7, asserted above). Collapsed, the
# matrix runner would retry a case defect forever, spending real tokens each
# time to reach the same verdict.
#
# The case here claims `cache-breakpoints` while both completed requests are
# `baseline` in shape, so both are examined and both are skipped.
work="$(make_work)"
write_case "$work/repo/scripts/drivers/cases" driver-selftest-09c cache-breakpoints
canned_trace_no_candidate_matches >"$work/canned-trace.log"
port_k="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_k" ROUTECTL_DRIVER_PORT_MAX="$port_k" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-09c || rc=$?
check "candidates that all fail the claim exit 5 (a defect), not 7 (retryable)" \
    "5" "$rc"
check_log "the rig's all-skipped message names the candidate count" \
    "examined 2 candidate" "$work/runner.log"
check_log "the rig's selection line reaches the runner log" \
    "candidates_skipped=2" "$work/runner.log"
if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-09c${PROBE_LEAF_SUFFIX}" ]; then
    echo "FAIL: a run whose candidates all failed created a corpus directory"
    fails=$((fails + 1))
else
    echo "PASS: a run whose candidates all failed creates no corpus directory"
fi
rm -rf "$work"

# --- Case 10: the runner names nothing the operator's live daemon owns --
# The runner runs on a box where a real routectl serves the operator's own
# traffic. A name-based kill, the live port, or the live usage database
# appearing anywhere in this script is a defect no functional test would
# catch, because the hermetic path works fine right up until the run takes
# the operator's proxy down with it.
if grep -nE 'pkill|killall' "$RUNNER"; then
    echo "FAIL: the runner kills by NAME; it must kill only its own captured pid"
    fails=$((fails + 1))
else
    echo "PASS: the runner never kills by name"
fi
if grep -n '9100' "$RUNNER"; then
    echo "FAIL: the runner references the live daemon's port"
    fails=$((fails + 1))
else
    echo "PASS: the runner references no live daemon port"
fi
if grep -n 'usage\.db' "$RUNNER"; then
    echo "FAIL: the runner names a usage database"
    fails=$((fails + 1))
else
    echo "PASS: the runner names no usage database"
fi
# The driven client and the rig are the two children the runner does start in
# a session of their own; they are named here so that nothing else can.
daemon_setsid_lines() {
    code_lines "$1" | grep 'setsid' |
        grep -vE '^ *(exec setsid env \$\{credential_unsets|setsid bash "\$RIG" )'
}
if daemon_setsid_lines "$RUNNER"; then
    echo "FAIL: the runner launches under setsid; the captured pid would be the wrapper"
    fails=$((fails + 1))
else
    echo "PASS: the runner never launches the daemon under setsid"
fi
if grep -nE '^\s*(sqlite3|/usr/bin/sqlite3)\b' "$RUNNER"; then
    echo "FAIL: the runner opens a database with sqlite3"
    fails=$((fails + 1))
else
    echo "PASS: the runner opens no database"
fi

# Positive control for the four greps above: the same patterns MUST fire
# on a script that does contain them. Without it, a broken grep
# invocation would read as four passes.
control="$(mktemp)"
printf 'pkill routectl\ncurl 127.0.0.1:9100\nsqlite3 usage.db\nsetsid routectl serve\n' >"$control"
control_hits=0
daemon_setsid_lines "$control" >/dev/null && control_hits=1
for pattern in 'pkill|killall' '9100' 'usage\.db'; do
    if grep -qE "$pattern" "$control"; then
        control_hits=$((control_hits + 1))
    fi
done
check "the live-daemon greps fire on a script that does contain them" "4" "$control_hits"
rm -f "$control"

# --- Case 10b: neither capture script grows a container branch ---------
# A container is a CALLER of these scripts: a wrapper invokes the runner
# with the arguments it was given. The moment either script learns to
# branch on whether it is containerized, the host path stops being the
# supported one and dropping containers stops being a two-way door. An
# absence is what review is worst at enforcing, so it is enforced
# lexically here.
forbidden_literals=('container' 'docker' 'CONTAINER')
for script in "$RUNNER" "$RIG"; do
    for literal in "${forbidden_literals[@]}"; do
        check "$(basename "$script") carries no '$literal' literal" "0" \
            "$(grep -c -- "$literal" "$script" || true)"
    done
done

# Positive control for the six greps above: every pattern MUST fire on a
# file that does contain the word, in the placements a real regression
# would use -- a comment, a variable name, a string literal, a command,
# and mid-word. Built at runtime rather than committed, so the control
# itself is never a file the guard has to exempt.
lit_control="$(mktemp)"
printf '# container mode is unsupported\nCONTAINER_MODE=1\necho "inside a container"\ndocker run --rm true\ncontainerized_run() { :; }\n' >"$lit_control"
lit_control_hits=0
for literal in "${forbidden_literals[@]}"; do
    if grep -q -- "$literal" "$lit_control"; then
        lit_control_hits=$((lit_control_hits + 1))
    fi
done
check "the container-literal greps fire on a file that does contain them" "3" \
    "$lit_control_hits"

# Case-awareness, demonstrated one placement at a time: the lowercase and
# uppercase spellings are separate greps, so a failure names which
# spelling a regression used instead of folding both into one pattern.
case_control="$(mktemp)"
printf '# container\n' >"$case_control"
check "the lowercase grep catches a comment placement" "1" \
    "$(grep -c -- 'container' "$case_control" || true)"
check "the uppercase grep leaves a lowercase comment alone" "0" \
    "$(grep -c -- 'CONTAINER' "$case_control" || true)"
printf 'CONTAINER_MODE=1\n' >"$case_control"
check "the uppercase grep catches a variable-name placement" "1" \
    "$(grep -c -- 'CONTAINER' "$case_control" || true)"
check "the lowercase grep leaves an uppercase variable name alone" "0" \
    "$(grep -c -- 'container' "$case_control" || true)"
rm -f "$lit_control" "$case_control"

# --- Case 11: --help renders the header, sentinel included ------------
help_out="$(bash "$RUNNER" --help 2>&1 || true)"
if grep -q 'ROUTECTL_FIXTURE_CONFIG_SHA' <<<"$help_out" &&
    ! grep -q 'END USAGE' <<<"$help_out"; then
    echo "PASS: --help renders the driver contract without leaking the sentinel"
else
    echo "FAIL: --help output is truncated or leaks the sentinel"
    printf '%s\n' "$help_out" | tail -5
    fails=$((fails + 1))
fi

work_help="$(awk '/^#   --work /{on=1; print; next} on && /^#   --/{exit} on' <<<"$help_out")"
check "--help says the login file can stay under --work after a SIGKILL" "yes" \
    "$(grep -q 'login file' <<<"$work_help" && grep -q 'SIGKILL' <<<"$work_help" && echo yes || echo no)"

# --- Case 11b: the ROUTECTL_DRIVER_* namespace is fully classified -----
# The namespace is public the moment a stranger can contribute a driver,
# so the header's STABLE / INTERNAL-TUNING split has to match the names
# the scripts actually read. The lists are derived from the header and the
# namespace is derived from the scripts -- neither is restated here, or the
# assertion would only prove this file agrees with itself.
#
# Both directions matter. An unclassified name is a public surface nobody
# declared; a classified name no script reads is a promise about a variable
# that does nothing.
driver_env_section() {
    awk -v from="$1" -v to="$2" '
        $0 ~ from { on = 1; next }
        on && to != "" && $0 ~ to { on = 0 }
        on && /^#   ROUTECTL_DRIVER_[A-Z0-9_]+/ { print $2 }
    ' "$RUNNER" | sort -u
}
STABLE_NAMES="$(driver_env_section '^# STABLE --' '^# INTERNAL TUNING --')"
INTERNAL_NAMES="$(driver_env_section '^# INTERNAL TUNING --' '^# --- END USAGE ---$')"
check_ne "the header declares a non-empty STABLE list" "" "$STABLE_NAMES"
check_ne "the header declares a non-empty INTERNAL list" "" "$INTERNAL_NAMES"
check "no name is in both lists" "" \
    "$(comm -12 <(printf '%s\n' "$STABLE_NAMES") <(printf '%s\n' "$INTERNAL_NAMES"))"

# Every name the runner, the drivers, the shared library, the committed
# lane configs, and the capture-cell wrapper actually read. The runner
# contributes only the CODE below its usage sentinel: scanning its header
# too would make the header satisfy itself, and the direction that catches
# a promise about a variable nothing reads would be vacuous.
#
# The bare namespace PREFIX is dropped: the lane configs mention it as
# prose when naming the passthrough, and a prefix is not a variable.
runner_code() {
    sed '1,/^# --- END USAGE ---$/d' "$RUNNER"
}
DRIVER_ENV_SOURCES=(
    "$HERE/drivers/claude-code.sh"
    "$HERE/drivers/claude-code-print.sh"
    "$HERE/drivers/external-agent-cli.sh"
    "$HERE/drivers/codex.sh"
    "$HERE/drivers/hermes-anthropic.sh"
    "$HERE/drivers/hermes-responses.sh"
    "$HERE/drivers/hermes-chat.sh"
    "$HERE/drivers/pi-anthropic.sh"
    "$HERE/drivers/pi-responses.sh"
    "$HERE/drivers/pi-chat.sh"
    "$HERE/drivers/lib/common.sh"
    "$HERE/drivers/lib/mcp.sh"
    "$HERE/drivers/lib/hermes.sh"
    "$HERE/drivers/lib/pi.sh"
    "$HERE/drivers/lib/pi-continue-guard.sh"
    "$HERE/drivers/config/anthropic-api.toml"
    "$HERE/drivers/config/anthropic-api.front-proxy.toml"
    "$HERE/container/run_capture.sh"
)
USED_NAMES="$(cat <(runner_code) "${DRIVER_ENV_SOURCES[@]}" |
    grep -oh 'ROUTECTL_DRIVER_[A-Z0-9_]*' |
    grep -vx 'ROUTECTL_DRIVER_' | sort -u)"
check_ne "the scripts read a non-empty driver namespace" "" "$USED_NAMES"
CLASSIFIED_NAMES="$(printf '%s\n%s\n' "$STABLE_NAMES" "$INTERNAL_NAMES" | sort -u)"
check "every name the scripts read is classified" "" \
    "$(comm -23 <(printf '%s\n' "$USED_NAMES") <(printf '%s\n' "$CLASSIFIED_NAMES") | tr '\n' ' ' | sed 's/ $//')"
check "every classified name is one the scripts read" "" \
    "$(comm -13 <(printf '%s\n' "$USED_NAMES") <(printf '%s\n' "$CLASSIFIED_NAMES") | tr '\n' ' ' | sed 's/ $//')"

# The split is a CLAIM about what a fixture's wire shape depends on, so
# two of its members are pinned by name against the wrong side: the
# credential the client holds locally is the documented on-ramp, and the
# port window exists only so a self-test can boot without a daemon.
check "the local-client credential is STABLE" "yes" \
    "$(grep -qx ROUTECTL_DRIVER_CLIENT_API_KEY <<<"$STABLE_NAMES" && echo yes || echo no)"
check "the port window is INTERNAL" "yes" \
    "$(grep -qx ROUTECTL_DRIVER_PORT_MIN <<<"$INTERNAL_NAMES" && echo yes || echo no)"
check "the port window is not also STABLE" "no" \
    "$(grep -qx ROUTECTL_DRIVER_PORT_MIN <<<"$STABLE_NAMES" && echo yes || echo no)"

# The split reaches a driver author through `--help`, not only by reading
# the file: the header is the runner's own usage output. Asserted on a name
# from EACH list rather than on the section labels, which also appear in
# the header's own introduction and would pass on a header whose lists were
# gone.
check "--help renders a name from the STABLE list" "yes" \
    "$(grep -q 'ROUTECTL_DRIVER_CLIENT_BEARER' <<<"$help_out" && echo yes || echo no)"
check "--help renders a name from the INTERNAL list" "yes" \
    "$(grep -q 'ROUTECTL_DRIVER_SESSION_ID' <<<"$help_out" && echo yes || echo no)"

# The fixture pins are the THIRD stable list, and the one most likely to
# gain a member: every new pin is another mandatory export. Same derivation
# on both sides -- the header's list against the pins the runner actually
# exports -- so a sixth pin added without a header row is red.
FIXTURE_LISTED="$(awk '
    /^# The fixture pins are a THIRD stable list/ { on = 1; next }
    on && /^# STABLE --/ { on = 0 }
    on && /^#   ROUTECTL_FIXTURE_[A-Z0-9_]+$/ { print $2 }
' "$RUNNER" | sort -u)"
FIXTURE_EXPORTED="$(runner_code |
    grep -oh 'ROUTECTL_FIXTURE_[A-Z0-9_]*' | sort -u)"
check_ne "the header lists the fixture pins" "" "$FIXTURE_LISTED"
check_ne "the runner exports fixture pins" "" "$FIXTURE_EXPORTED"
check "every pin the runner exports is listed" "" \
    "$(comm -23 <(printf '%s\n' "$FIXTURE_EXPORTED") <(printf '%s\n' "$FIXTURE_LISTED") | tr '\n' ' ' | sed 's/ $//')"
check "every listed pin is one the runner exports" "" \
    "$(comm -13 <(printf '%s\n' "$FIXTURE_EXPORTED") <(printf '%s\n' "$FIXTURE_LISTED") | tr '\n' ' ' | sed 's/ $//')"

# --- Case 12: the lane config declares the bearer wire shape ----------
# `auth` decides how the captured egress sends its token: a subscription
# token sent as `x-api-key` is answered 401, so a silent revert would
# produce a lane nobody uses, or no fixture at all. Pinned here so that
# revert is a test failure instead of a capture-time surprise.
declares_oauth_bearer() {
    if grep -qE '^[[:space:]]*auth[[:space:]]*=[[:space:]]*"bearer"' "$1"; then
        printf 'yes\n'
    else
        printf 'no\n'
    fi
}
check "the committed lane config declares auth = bearer" "yes" \
    "$(declares_oauth_bearer "$LANE_CONFIG")"

# Paired control: the same matcher on a copy with the line stripped must
# report absence. A matcher broken into always-true would otherwise read
# as a pass above.
stripped="$(mktemp)"
grep -vE '^[[:space:]]*auth[[:space:]]*=' "$LANE_CONFIG" >"$stripped"
check "the matcher reports absence when the declaration is stripped" "no" \
    "$(declares_oauth_bearer "$stripped")"
rm -f "$stripped"

# --- Case 12b: the front-proxy config is a TWIN of the base config -----
# The front-proxy lane needs a `[mitm]` block and the base lane must not
# grow one (an unused block still binds a listener and mints a CA), so the
# two lanes are two committed files. That only works while they differ by
# NOTHING but the `[mitm]` table and their header comments: a provider,
# model, or alias that drifts between them silently confounds every
# comparison between a base-url fixture and a front-proxy one, since each
# file is hashed into its own fixtures' `config_sha` and nothing else
# records the difference. Welded here so a divergence is a test failure.
FRONT_PROXY_CONFIG="$HERE/drivers/config/anthropic-api.front-proxy.toml"
check "the front-proxy lane config is committed and readable" "yes" \
    "$([ -r "$FRONT_PROXY_CONFIG" ] && echo yes || echo no)"
check "the front-proxy config declares auth = bearer" "yes" \
    "$(declares_oauth_bearer "$FRONT_PROXY_CONFIG")"

# Comments and blank lines carry no wire meaning, so both sides are
# reduced to their key-bearing lines; the `[mitm]` table is dropped
# wherever it appears, which is what makes the twin comparable to a base
# config that has none.
config_wire_lines() {
    awk '
        /^[[:space:]]*#/ { next }
        /^[[:space:]]*$/ { next }
        /^\[/            { in_mitm = ($0 == "[mitm]") }
        in_mitm          { next }
        { print }
    ' "$1"
}

twins_agree() {
    if diff -q <(config_wire_lines "$1") <(config_wire_lines "$2") >/dev/null 2>&1; then
        printf 'yes\n'
    else
        printf 'no\n'
    fi
}

check "the two lane configs differ only by the [mitm] table and comments" "yes" \
    "$(twins_agree "$LANE_CONFIG" "$FRONT_PROXY_CONFIG")"

# PAIRED CONTROL: the same comparison on a twin whose provider block was
# mutated MUST report a difference. Without it the check above is
# satisfiable by a comparison that always passes -- e.g. an awk program
# that swallows every line, or a `diff` whose exit status is discarded.
mutated="$(mktemp)"
sed 's/^format     = "anthropic-messages"$/format     = "openai-chat"/' \
    "$FRONT_PROXY_CONFIG" >"$mutated"
check_ne "the mutation actually altered the twin" \
    "$(sha256sum <"$FRONT_PROXY_CONFIG" | cut -d' ' -f1)" \
    "$(sha256sum <"$mutated" | cut -d' ' -f1)"
check "the comparison reports a difference when the provider block drifts" "no" \
    "$(twins_agree "$LANE_CONFIG" "$mutated")"
rm -f "$mutated"

# The `[mitm]` table itself: present on the twin, absent from the base.
# Its upstream origin and host are pinned in code, so the table carries
# no egress key to check. The base-config direction is this matcher's
# positive control in reverse: it must report absence there or its
# presence report proves nothing.
declares_pinned_mitm() {
    if grep -q '^\[mitm\]$' "$1"; then
        printf 'yes\n'
    else
        printf 'no\n'
    fi
}
check "the front-proxy config carries a [mitm] table" \
    "yes" "$(declares_pinned_mitm "$FRONT_PROXY_CONFIG")"
check "the base lane config carries no [mitm] table" "no" \
    "$(declares_pinned_mitm "$LANE_CONFIG")"

# Both halves of the hashed-bytes contract have to be readable in the
# file: the header says an edit invalidates prior fixtures' comparability,
# and the port is marked as a placeholder the runner overrides on argv.
# Without the latter a maintainer "fixes" the port and re-keys every
# front-proxy fixture's identity.
check "the front-proxy header carries the editing-invalidates-comparability contract" \
    "1" "$(grep -c "invalidates every prior fixture's comparability" \
        "$FRONT_PROXY_CONFIG" || true)"
check "the front-proxy config names the argv override for the MITM port" "yes" \
    "$(grep -q -- 'serve --mitm-port' "$FRONT_PROXY_CONFIG" && echo yes || echo no)"

# --- Case 13: the wire pattern is DERIVED, never declared on argv -----
# A flag would let a caller record a pattern the case does not claim,
# which is the same lie as an unpinned claim one layer earlier. Both
# halves are asserted: the flag is refused as an unknown arg, and the
# runner names no wire-pattern flag in its own argv parser.
work="$(make_work)"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-01 \
    --wire-pattern baseline || rc=$?
check "a wire-pattern flag is an unknown arg" "2" "$rc"
check_log "the refusal names the rejected flag" "unknown arg: --wire-pattern" \
    "$work/runner.log"
rm -rf "$work"

if grep -nE -- '--wire.pattern\)' <(code_lines "$RUNNER"); then
    echo "FAIL: the runner parses a wire-pattern flag; the value must come from the case"
    fails=$((fails + 1))
else
    echo "PASS: the runner's argv parser names no wire-pattern flag"
fi

# Paired control for that grep: the same pattern MUST fire on a parser
# that does accept the flag, or a broken invocation reads as a pass.
control="$(mktemp)"
# shellcheck disable=SC2016 # the literal `$2` is the parser line under test
printf '    --wire-pattern) WIRE_PATTERN="$2"; shift 2 ;;\n' >"$control"
if grep -qE -- '--wire.pattern\)' "$control"; then
    echo "PASS: the wire-pattern-flag grep fires on a parser that does accept it"
else
    echo "FAIL: the wire-pattern-flag grep matches nothing, so its absence proves nothing"
    fails=$((fails + 1))
fi
rm -f "$control"

# --- Case 13b: --expected-ingress is REQUIRED, validated, and forwarded --
# The exception to case 13's derive-rather-than-accept rule, and the
# reasoning is the reason it is an exception: nothing the runner reads names
# the dialect. The lane config declares the EGRESS provider (a translation
# lane exists so the two differ) and a case describes a dialect-agnostic
# interaction, so the value belongs to the (driver, lane) pairing the caller
# chose. What must therefore be asserted here is that it cannot be omitted,
# cannot be a value this build does not parse, and does reach the rig.
work="$(make_work)"
rc=0
RUNNER_EXPECTED_INGRESS="" runner_run "$work" --lane anthropic-api \
    --case driver-selftest-13b || rc=$?
check "an omitted --expected-ingress is a usage error" "2" "$rc"
check_log "the refusal names the missing flag" "--expected-ingress is required" \
    "$work/runner.log"
# Before any daemon boots: a run that got as far as holding a port for a
# pin it could have refused from argv alone spends time and a port on a
# capture that can never land.
if [ -f "$work/stub.pid" ]; then
    echo "FAIL: the runner booted a daemon before checking the expected-ingress pin"
    fails=$((fails + 1))
else
    echo "PASS: the missing-pin refusal happens before any daemon boots"
fi
rm -rf "$work"

# A value outside the vocabulary is refused too, and NAMED: the pin is
# compared against a traced token downstream, so an unvalidated typo would
# refuse every capture with a message about the fixture rather than the
# flag. `anthropic-api` is the trap spelling -- it is a real token in the
# LANE vocabulary and in no ingress one.
work="$(make_work)"
rc=0
RUNNER_EXPECTED_INGRESS="anthropic-api" runner_run "$work" --lane anthropic-api \
    --case driver-selftest-13b || rc=$?
check "an out-of-vocabulary --expected-ingress is a usage error" "2" "$rc"
check_log "the refusal names the offending value" "'anthropic-api'" \
    "$work/runner.log"
check_log "the refusal lists what it would have accepted" "openai-responses" \
    "$work/runner.log"
if [ -f "$work/stub.pid" ]; then
    echo "FAIL: the runner booted a daemon on an out-of-vocabulary pin"
    fails=$((fails + 1))
else
    echo "PASS: the out-of-vocabulary refusal happens before any daemon boots"
fi
rm -rf "$work"

# PAIRED CONTROL, and the load-bearing half: the pin the caller passed is
# the one the RIG enforced, not a default the runner substituted. The canned
# trace is Anthropic-dialect, so a run pinning another dialect must be
# REFUSED by the rig (exit 5) -- which is only observable if the flag
# actually reached it. Asserted for every non-matching vocabulary member, so
# a runner that forwarded a hardcoded `anthropic` would fail here rather
# than pass on a single lucky value.
mapfile -t SELFTEST_INGRESS_KINDS < <(
    sed -n '/^# --- BEGIN INGRESS_KINDS ---$/,/^# --- END INGRESS_KINDS ---$/p' \
        "$INGRESS_KINDS" | sed -n 's/^ *"\([^"]*\)" *$/\1/p'
)
check "the ingress vocabulary parses to a non-empty set" "1" \
    "$([ "${#SELFTEST_INGRESS_KINDS[@]}" -gt 0 ] && echo 1 || echo 0)"
for kind in "${SELFTEST_INGRESS_KINDS[@]}"; do
    [ "$kind" = anthropic ] && continue
    work="$(make_work)"
    rc=0
    RUNNER_EXPECTED_INGRESS="$kind" runner_run "$work" --lane anthropic-api \
        --case driver-selftest-13b || rc=$?
    check "pinning '$kind' against an anthropic trace is a rig refusal (exit 5)" \
        "5" "$rc"
    check_log "the rig's refusal names the pin the runner forwarded" "$kind" \
        "$work/runner.log"
    if [ -d "$(default_landing_root "$work")/anthropic-api/driver-selftest-13b${PROBE_LEAF_SUFFIX}" ]; then
        echo "FAIL: a fixture landed under a pin the traced dialect contradicts"
        fails=$((fails + 1))
    else
        echo "PASS: nothing lands under a pin the traced dialect contradicts"
    fi
    rm -rf "$work"
done

# An absent ingress vocabulary is a hard failure, never an unvalidated pin.
# The removal is verified first: a delete that matched nothing would assert
# against the present-library path.
work="$(make_work)"
if [ -f "$work/repo/scripts/drivers/lib/ingress_kinds.sh" ] &&
    rm -f "$work/repo/scripts/drivers/lib/ingress_kinds.sh" &&
    [ ! -e "$work/repo/scripts/drivers/lib/ingress_kinds.sh" ]; then
    rc=0
    runner_run "$work" --lane anthropic-api --case driver-selftest-13b || rc=$?
    check "an absent ingress vocabulary refuses the run with exit 2" "2" "$rc"
    check_log "the refusal names the missing vocabulary" \
        "ingress vocabulary not found" "$work/runner.log"
else
    echo "FAIL: could not remove the ingress vocabulary from the throwaway repo"
    fails=$((fails + 1))
fi
rm -rf "$work"

# --- Case 13c: the driver's binary-version read crosses back to the rig -
# A driver writes the version it read off the running client binary into
# `<run>/client.txt`; the runner reads it back and forwards it to the rig.
# The read has to happen while the run workspace still exists -- `cleanup`
# removes it on exit unless `--keep` -- which is the whole defect this
# closes: the value used to die with the workspace, leaving the
# CLIENT-CONTROLLED user-agent as the only statement about the client.
#
# `runner_run` passes no `--keep`, so every leg here runs the production
# shape and the crossing is the only way the value can reach meta.json.
#
# The recorded version is the canned trace's own token under a DIFFERENT
# decoration -- the real asymmetry, a human binary line against a bare token
# out of `claude-cli/<v> (external, cli)`. So this leg proves the crossing
# and clears the promotion gate for the same reason a real capture does.
work="$(make_work)"
port_v="$(free_port)"
rc=0
PROBE_CLIENT_VERSION="2.1.167 (Probe Client)" \
ROUTECTL_DRIVER_PORT_MIN="$port_v" ROUTECTL_DRIVER_PORT_MAX="$port_v" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run whose driver recorded a client version exits 0" "0" "$rc"
# The precondition: the workspace the record lived in is gone, so the value
# below cannot have been read from it after the fact.
check "the run workspace was removed" "no" \
    "$([ -n "$(ls -A "$work/runs" 2>/dev/null)" ] && echo yes || echo no)"
meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    check "meta.client.binary_version carries the driver's own read" \
        "2.1.167 (Probe Client)" "$(meta_get "$meta" client.binary_version)"
else
    echo "FAIL: no fixture landed at $meta (runner log: $work/runner.log)"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 1))
fi
rm -rf "$work"

# PAIRED NEGATIVE: a driver that recorded NOTHING forwards an empty pin, and
# the fixture lands with the field empty rather than with a value nothing
# read. Without this leg the assertion above could pass against a runner
# that substituted the wire version whenever the record was missing.
work="$(make_work)"
port_v="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_v" ROUTECTL_DRIVER_PORT_MAX="$port_v" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run whose driver recorded no client version still exits 0" "0" "$rc"
meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    check "an unrecorded binary version lands as empty, not invented" "" \
        "$(meta_get "$meta" client.binary_version)"
    # The wire value IS present in this fixture, which is what makes the
    # emptiness above a statement about the forwarded pin rather than about
    # a rig that wrote no client block at all.
    check "the wire version is populated beside the empty binary version" \
        "2.1.167" "$(meta_get "$meta" client.version)"
else
    echo "FAIL: no fixture landed at $meta (runner log: $work/runner.log)"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 2))
fi
rm -rf "$work"

# --- Case 13d: client_config_sha is the named driver script's sha -------
# The runner hashes `scripts/drivers/<recorded name>.sh` from the committed
# tree. The script planted here has bytes unlike the lane config, so a
# runner hashing the config (or anything but the named script) is red.
work="$(make_work)"
printf '#!/usr/bin/env bash\n# probe driver script, hashed by name\nexit 0\n' \
    >"$work/repo/scripts/drivers/probe.sh"
expected_driver_sha="$(sha256sum "$work/repo/scripts/drivers/probe.sh" | cut -d' ' -f1)"
check_ne "the planted driver script differs from the lane config" \
    "$EXPECTED_SHA" "$expected_driver_sha"
port_v="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_v" ROUTECTL_DRIVER_PORT_MAX="$port_v" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run whose recorded name has a committed script exits 0" "0" "$rc"
meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    check "meta.client_config_sha is the sha256 of scripts/drivers/<name>.sh" \
        "$expected_driver_sha" "$(meta_get "$meta" client_config_sha)"
else
    echo "FAIL: no fixture landed at $meta (runner log: $work/runner.log)"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 1))
fi
if grep -qF "no committed driver script" "$work/runner.log"; then
    echo "FAIL: a run whose driver script exists still warned it was missing"
    fails=$((fails + 1))
else
    echo "PASS: a run whose driver script exists prints no missing-script warning"
fi
rm -rf "$work"

# PAIRED: a recorded name with no committed script records an EMPTY sha and
# says so, rather than hashing something else under that name.
work="$(make_work)"
port_v="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_v" ROUTECTL_DRIVER_PORT_MAX="$port_v" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run whose recorded name has no committed script still exits 0" "0" "$rc"
meta="$(default_landing_root "$work")/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json"
if [ -f "$meta" ]; then
    check "a name with no committed script records an empty client_config_sha" "" \
        "$(meta_get "$meta" client_config_sha)"
else
    echo "FAIL: no fixture landed at $meta (runner log: $work/runner.log)"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 1))
fi
check_log "a name with no committed script prints a warning naming it" \
    "no committed driver script for client name 'probe'" "$work/runner.log"
rm -rf "$work"

# A driver that recorded NO name gives the rig no driver token, and the
# rig refuses rather than landing a fixture under a partial key.
work="$(make_work)"
port_v="$(free_port)"
rc=0
PROBE_CLIENT_NAME="" \
ROUTECTL_DRIVER_PORT_MIN="$port_v" ROUTECTL_DRIVER_PORT_MAX="$port_v" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run whose driver recorded no name is a rig refusal" "5" "$rc"
check_log "the no-name refusal names the driver pin" \
    "ROUTECTL_FIXTURE_DRIVER" "$work/runner.log"
check "a run whose driver recorded no name lands nothing" "0" \
    "$(find "$(default_landing_root "$work")" -mindepth 1 -maxdepth 1 -type d ! -name '.*' 2>/dev/null | wc -l | tr -d ' ')"
rm -rf "$work"

# --- Case 14: an unreadable case file fails closed before any boot ----
# The runner reads the case file for the pattern. A run whose case is
# missing has no pattern to record, and a fixture with an empty claim is
# worse than none -- so it must abort as a usage error, before a daemon
# holds a port.
work="$(make_work)"
rm -f "$work/repo/scripts/drivers/cases/driver-selftest-01.json"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-01 || rc=$?
check "a missing case file is a usage error" "2" "$rc"
check_log "the refusal names the missing case file" "no case file for" \
    "$work/runner.log"
if [ -f "$work/stub.pid" ]; then
    echo "FAIL: the runner booted a daemon before reading the case file"
    fails=$((fails + 1))
else
    echo "PASS: the missing-case refusal happens before any daemon boots"
fi
rm -rf "$work"

# The same shape for a case file that exists and declares a pattern
# OUTSIDE the closed set: the validator refuses it, and the runner must
# surface that as its own usage error rather than recording the value.
work="$(make_work)"
write_case "$work/repo/scripts/drivers/cases" driver-selftest-01 freeform
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-01 || rc=$?
check "a case declaring an unknown wire pattern is a usage error" "2" "$rc"
check_log "the refusal names the invalid wire pattern" "wire_pattern" \
    "$work/runner.log"
rm -rf "$work"

# --- Case 15: --out is caller-supplied, so the runner confines it ------
# The runner hands the rig `--allow-unsafe-out` (every driver landing root
# is outside the rig's own `captured/` tree, so the rig's check would
# refuse every driver run), which means the rig performs NO containment on
# this path. The check therefore has to be the runner's own, and a fixture
# carries RAW headers -- auth included, since the daemon boots with
# ROUTECTL_TRACE_HEADERS -- so an unconfined `--out` is a write primitive
# aimed wherever the caller pointed it.

# The default with no `--out` is the gitignored scratch root, NOT the
# committed corpus: a rerun of a case overwrites that case's fixture, so a
# corpus default replaces a reviewed fixture in place.
work="$(make_work)"
port_o="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_o" ROUTECTL_DRIVER_PORT_MAX="$port_o" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 || rc=$?
check "a run with no --out exits 0" "0" "$rc"
check "with no --out the fixture lands in the scratch root" "yes" \
    "$([ -f "$(default_landing_root "$work")/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json" ] \
        && echo yes || echo no)"
check "with no --out nothing lands under tests/fixtures/" "no" \
    "$([ -e "$work/repo/crates/routectl-cli/tests/fixtures/driver" ] && echo yes || echo no)"
case "$(default_landing_root "$work")" in
    */tests/fixtures/*)
        echo "FAIL: the default landing root is inside tests/fixtures/"
        fails=$((fails + 1))
        ;;
    *) echo "PASS: the default landing root is outside tests/fixtures/" ;;
esac
rm -rf "$work"

# PAIRED CONTROL for every refusal below: a legitimate --out under the
# allowed root is ACCEPTED and lands a fixture. Without it the refusals
# are satisfiable by a guard that rejects everything.
work="$(make_work)"
scratch="$work/scratch"
port_p="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_p" ROUTECTL_DRIVER_PORT_MAX="$port_p" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 \
    --out "$scratch/land" --out-root "$scratch" || rc=$?
check "an --out under the allowed root exits 0" "0" "$rc"
check "an --out under the allowed root lands the fixture there" "yes" \
    "$([ -f "$scratch/land/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json" ] && echo yes || echo no)"
check_log "the accepted run reports the landing root it used" \
    "out=$scratch/land" "$work/runner.log"
rm -rf "$work"

# An --out OUTSIDE the allowed root is refused. Keyed on the refusal arm's
# own message, not merely on a non-zero exit: the runner calls
# `confine_out_under` bare under `set -e`, so several unrelated arms (a
# newline in the path, an unresolvable ancestor) abort the run identically
# and an exit-code-only assertion would pass against a guard that never
# performs the containment compare at all.
work="$(make_work)"
scratch="$work/scratch"
mkdir -p "$scratch"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-15b \
    --out "$work/outside-the-root" --out-root "$scratch" || rc=$?
check "an --out outside the allowed root is a usage error" "2" "$rc"
check_log "the refusal names the containment arm" "outside the default captured dir" \
    "$work/runner.log"
check "the refused run wrote nothing to the out-of-root path" "no" \
    "$([ -e "$work/outside-the-root" ] && echo yes || echo no)"
if [ -f "$work/stub.pid" ]; then
    echo "FAIL: the runner booted a daemon before confining --out"
    fails=$((fails + 1))
else
    echo "PASS: the --out refusal happens before any daemon boots"
fi

# A `..` traversal spelled under the root reaches the same arm.
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-15b \
    --out "$scratch/../outside-via-dots" --out-root "$scratch" || rc=$?
check "an --out escaping the allowed root via .. is a usage error" "2" "$rc"
check_log "the .. refusal names the containment arm" "outside the default captured dir" \
    "$work/runner.log"
rm -rf "$work"

# A symlinked component UNDER the root would redirect the write out of the
# tree, and a purely lexical compare cannot see it.
work="$(make_work)"
scratch="$work/scratch"
mkdir -p "$scratch" "$work/elsewhere"
ln -s "$work/elsewhere" "$scratch/linked"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-15c \
    --out "$scratch/linked/land" --out-root "$scratch" || rc=$?
check "an --out with a symlinked component under the root is refused" "2" "$rc"
check_log "the symlink refusal names the component" "symlink component" \
    "$work/runner.log"
check "the symlink target received nothing" "no" \
    "$([ -e "$work/elsewhere/land" ] && echo yes || echo no)"

# A DANGLING symlink component: physical resolution walks up to the
# nearest EXISTING ancestor, so a broken link slips past `cd -P` and only
# the library's per-component `[ -L ]` walk sees it.
ln -s "$work/no-such-target" "$scratch/dangling"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-15d \
    --out "$scratch/dangling/land" --out-root "$scratch" || rc=$?
check "an --out with a DANGLING symlink component is refused" "2" "$rc"
check_log "the dangling-symlink refusal names the component" "symlink component" \
    "$work/runner.log"
rm -rf "$work"

# `--out` with no value is a usage error naming the flag. Invoked directly
# rather than through `runner_run`, which always appends the driver
# command: `--out --` would consume the separator as a value.
work="$(make_work)"
rc=0
(
    cd "$work/repo" || exit 2
    bash scripts/capture_driver.sh --lane anthropic-api \
        --case driver-selftest-15 --out
) >"$work/runner.log" 2>&1 || rc=$?
check "--out with no value is a usage error" "2" "$rc"
check_log "the refusal names the valueless flag" "--out requires a value" \
    "$work/runner.log"
rc=0
(
    cd "$work/repo" || exit 2
    bash scripts/capture_driver.sh --lane anthropic-api \
        --case driver-selftest-15 --out-root
) >"$work/runner.log" 2>&1 || rc=$?
check "--out-root with no value is a usage error" "2" "$rc"
check_log "the refusal names the valueless root flag" "--out-root requires a value" \
    "$work/runner.log"
rm -rf "$work"

# The confinement logic lives in exactly ONE place. A second copy is a
# path-traversal surface that drifts from the first, so assert the runner
# CALLS the shared library and defines none of its parts -- with positive
# controls proving each matcher fires on the file that does define them.
CONFINE_LIB="$HERE/drivers/lib/confine.sh"
check "the runner defines no abspath_lexical" "0" \
    "$(grep -c '^abspath_lexical()' "$RUNNER")"
check "the runner defines no abspath_physical" "0" \
    "$(grep -c '^abspath_physical()' "$RUNNER")"
check "the runner defines no confine_out_under" "0" \
    "$(grep -c '^confine_out_under()' "$RUNNER")"
check "the runner runs no per-component symlink test" "0" \
    "$(grep -c '\[ -L ' "$RUNNER")"
check "positive control: the library DOES define abspath_lexical" "1" \
    "$(grep -c '^abspath_lexical()' "$CONFINE_LIB")"
check "positive control: the library DOES define abspath_physical" "1" \
    "$(grep -c '^abspath_physical()' "$CONFINE_LIB")"
check "positive control: the library DOES define confine_out_under" "1" \
    "$(grep -c '^confine_out_under()' "$CONFINE_LIB")"
check "positive control: the library DOES run the symlink test" "1" \
    "$(grep -q '\[ -L ' "$CONFINE_LIB" && echo 1 || echo 0)"
check "the runner sources the shared library" "1" \
    "$(grep -c 'drivers/lib/confine.sh"$' "$RUNNER")"

# --- Case 15c: --out-root is itself confined to a closed set ----------
# Without this, `--out` is confined against a root the SAME CALLER chose,
# so `--out /anywhere/x --out-root /anywhere` satisfies the containment
# check while landing raw fixture headers -- auth included -- wherever the
# caller pointed. The check below is what makes the `--out` confinement
# above mean something, so it needs its own refusal AND its own accept.
rm -rf "$work"
work="$(make_work)"
rc=0
# An empty seam means the closed set is the scratch root alone, which is
# what a run with no environment override gets.
ROUTECTL_DRIVER_OUT_ROOT="" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 \
    --out "$work/pirate/land" --out-root "$work/pirate" || rc=$?
check "an --out-root outside the closed set is a usage error" "2" "$rc"
check_log "the refusal names the root flag" "refusing --out-root" \
    "$work/runner.log"
check "the refused run wrote nothing to the caller-chosen root" "no" \
    "$([ -e "$work/pirate" ] && echo yes || echo no)"
check "the root refusal precedes any daemon boot" "no" \
    "$([ -f "$work/stub.pid" ] && echo yes || echo no)"

# A PARENT of an allowed root must not pass either: a suffix-stripped or
# prefix compare would accept it and re-open the same hole one level up.
rc=0
ROUTECTL_DRIVER_OUT_ROOT="$work/scratch" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 \
    --out "$work/land" --out-root "$work" || rc=$?
check "a PARENT of an allowed root is refused" "2" "$rc"

# ACCEPT CONTROL: the same shape with the root named by the seam is
# accepted, so the refusals above are not a gate that refuses everything.
rm -rf "$work"
work="$(make_work)"
scratch="$work/scratch"
port_r="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_r" ROUTECTL_DRIVER_PORT_MAX="$port_r" \
ROUTECTL_DRIVER_OUT_ROOT="$scratch" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-15 \
    --out "$scratch/land" --out-root "$scratch" || rc=$?
check "an --out-root named by the environment seam is accepted" "0" "$rc"
check "the accepted root lands the fixture under itself" "yes" \
    "$([ -f "$scratch/land/anthropic-api/driver-selftest-15${PROBE_LEAF_SUFFIX}/meta.json" ] &&
        echo yes || echo no)"

# --- Case 16: the resume marker is PER landing root -------------------
# The marker records how far a landing root has been captured. A shared
# marker would let an exploratory scratch run advance it past a corpus
# root's own timestamps, silently suppressing a corpus recapture -- and a
# recapture that lands nothing is precisely the drift signal the driver
# path exists to produce. Pinned here so a later refactor cannot "fix" the
# path into a constant.

# Run the rig the way the runner does but WITHOUT `--force`, which is what
# makes the marker observable at all: the runner always forces, so a
# runner-level assertion alone would pass against any marker path
# whatsoever.
rig_run() {
    local work="$1" out="$2" case_id="$3"
    shift 3
    local rc=0
    (
        cd "$work/repo" || exit 2
        ROUTECTL_FIXTURE_CASE_ID="$case_id" \
        ROUTECTL_FIXTURE_CONFIG_SHA="$EXPECTED_SHA" \
        ROUTECTL_FIXTURE_CONNECTION_MODE="base-url" \
        ROUTECTL_FIXTURE_WIRE_PATTERN="baseline" \
        ROUTECTL_FIXTURE_EXPECTED_INGRESS="anthropic" \
        ROUTECTL_FIXTURE_DRIVER="probe" \
        ROUTECTL_FIXTURE_CONFIG_VARIANT="anthropic-api" \
            bash scripts/capture_fixtures.sh --driver-mode \
            --log "$work/canned-trace.log" --out "$out" --allow-unsafe-out "$@"
    ) >>"$work/rig.log" 2>&1 || rc=$?
    return "$rc"
}

work="$(make_work)"
root_a="$work/root-a"
root_b="$work/root-b"
port_q="$(free_port)"
port_r="$(free_port)"
while [ "$port_r" = "$port_q" ]; do port_r="$(free_port)"; done

# Two real runs, two different landing roots, same case.
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_q" ROUTECTL_DRIVER_PORT_MAX="$port_q" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-16 \
    --out "$root_a" --out-root "$work" || rc=$?
check "a run into the first landing root exits 0" "0" "$rc"
check "the first landing root holds its OWN marker" "yes" \
    "$([ -f "$root_a/.last_capture_ts" ] && echo yes || echo no)"
check "the second landing root has no marker yet" "no" \
    "$([ -e "$root_b/.last_capture_ts" ] && echo yes || echo no)"

rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_r" ROUTECTL_DRIVER_PORT_MAX="$port_r" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-16 \
    --out "$root_b" --out-root "$work" || rc=$?
check "a run into the second landing root exits 0" "0" "$rc"
check "the second landing root holds its own marker too" "yes" \
    "$([ -f "$root_b/.last_capture_ts" ] && echo yes || echo no)"
check "each root's fixture landed under that root" "yes" \
    "$([ -f "$root_a/anthropic-api/driver-selftest-16${PROBE_LEAF_SUFFIX}/meta.json" ] &&
        [ -f "$root_b/anthropic-api/driver-selftest-16${PROBE_LEAF_SUFFIX}/meta.json" ] && echo yes || echo no)"

# The suppression pair, asserted without `--force` so the marker is
# load-bearing. First direction is the POSITIVE CONTROL: a marker whose
# timestamp postdates the trace DOES suppress a capture into its own root,
# so the assertions below are about which root the marker governs and not
# about a marker nothing reads.
rm -rf "$root_a" "$root_b"
mkdir -p "$root_a" "$root_b"
printf '2099-01-01T00:00:00.000000Z\n' >"$root_a/.last_capture_ts"
rc=0
rig_run "$work" "$root_a" driver-selftest-16b || rc=$?
check "a future marker suppresses a capture into ITS OWN root" "3" "$rc"
check "the suppressed capture landed nothing in that root" "no" \
    "$([ -e "$root_a/anthropic-api" ] && echo yes || echo no)"

# Second direction: the same marker must not reach across roots.
rc=0
rig_run "$work" "$root_b" driver-selftest-16b || rc=$?
check "the first root's marker does not suppress a capture into the second" "0" "$rc"
check "the second root's capture landed despite the first root's marker" "yes" \
    "$([ -f "$root_b/anthropic-api/driver-selftest-16b${PROBE_LEAF_SUFFIX}/meta.json" ] && echo yes || echo no)"
rm -rf "$work"

# --- Case 17: per-cell evidence lands beside the fixture ---------------
# The evidence is what a matrix aggregator reads after the run workspace
# (trace included) is gone, so every file is asserted from OUTSIDE the run.

# Status bodies the stub serves. Distinct, non-trivial bytes, so a
# byte-identity check cannot pass against a runner that wrote something of
# its own. The usage body counts two requests, so the trace the stub emits
# gets the two `request finished` lines that make the snapshot settled;
# write the trace first.
request_finished_line() {
    printf '2026-08-25T10:00:00.900000Z  INFO request{method=POST path=/v1/messages}: %s request finished request_id="%s" operation=%s outcome=ok http_status=200 harness=other probe=false\n' \
        "$(styled_target routectl_cli::handlers::request_finished_log)" "$1" "${2:-inference}"
}
write_status_bodies() {
    printf '{"schema_version":6,"data":{"wire_check":{"rows":[{"lane":"anthropic-api","path_class":"stub"}]}}}\n' \
        >"$1/status-health.json"
    printf '{"schema_version":3,"data":{"window":"all","totals":{"requests":2,"input_tokens":17},"observation":{"complete":true}}}\n' \
        >"$1/status-usage.json"
    { request_finished_line req-1; request_finished_line req-2; } >>"$1/canned-trace.log"
}

# Trace lines for a SECOND request that never completes (so the rig never
# selects it): an ingress line whose BODY quotes another dialect's field, and
# an upstream error whose body is longer than the excerpt cap. Spellings are
# welded to the emitters in the extractor rows below.
EVIDENCE_ID="019eab77-0000-4000-8000-0000000000f1"
# The event target as the production formatter draws it with styling on:
# dimmed target, dimmed separator. Only this spelling marks an event.
styled_target() {
    printf '\033[2m%s\033[0m\033[2m:\033[0m' "$1"
}
evidence_trace_lines() {
    local span="request{method=POST path=/v1/messages request_id=$EVIDENCE_ID}"
    local target
    target="$(styled_target routectl_core::log_safe)"
    local long
    long="$(printf 'x%.0s' $(seq 1 700))"
    cat <<TRACE
2026-08-25T10:00:00.600000Z TRACE $span:messages{ingress="anthropic"}: $target ingress request body ingress="anthropic" body={"messages":[{"content":"say ingress=\\"openai\\""}]} redact_prompts_enabled=false
2026-08-25T10:00:00.700000Z DEBUG $span:complete_with_options{alias=my-alias}:complete{provider=anthropic:p model=m}: $target upstream error body provider_kind="anthropic" provider="anthropic:p" status=429 body={"error":{"message":"$long"}}
TRACE
}

evidence_dir_of() {
    printf '%s\n' "$(default_landing_root "$1")/.cell-evidence"
}

result_get() {
    python3 -c 'import json,sys
v=json.load(open(sys.argv[1]))
for k in sys.argv[2].split("/"):
    v=v[k]
print(json.dumps(v))' "$1" "$2"
}

# 17: success. All five artifacts plus the result; health is byte-identical
# to what the daemon served; the fidelity line is in fidelity.log, which
# holds only if the snapshot was fetched while the daemon was up.
work="$(make_work)"
{ canned_trace; evidence_trace_lines; } >"$work/canned-trace.log"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
NO_COLOR=1 STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17 || rc=$?
ev="$(evidence_dir_of "$work")"
check "an evidence run exits 0" "0" "$rc"
check "the daemon boots with styling on even under a caller's NO_COLOR" "unset" \
    "$(cat "$work/stub.pid.no-color" 2>/dev/null)"
for f in health.json usage.json fidelity.log ingress_kinds.txt upstream_errors.jsonl client_result.json; do
    check "a successful run lands .cell-evidence/$f" "yes" "$([ -f "$ev/$f" ] && echo yes || echo no)"
done
check "health.json is byte-identical to what the daemon served" "yes" \
    "$(cmp -s "$work/status-health.json" "$ev/health.json" && echo yes || echo no)"
check "usage.json is byte-identical to the window=all body" "yes" \
    "$(cmp -s "$work/status-usage.json" "$ev/usage.json" && echo yes || echo no)"
check "fidelity.log holds the verdict snapshot line" "1" \
    "$(grep -c 'envelope field verdict snapshot .*rc_parser_unlocalized_total=3' "$ev/fidelity.log" 2>/dev/null)"
check "fidelity.log is ANSI-stripped" "0" "$(grep -c $'\x1b' "$ev/fidelity.log" 2>/dev/null)"
check "ingress_kinds.txt holds only the traced dialect" "anthropic" "$(cat "$ev/ingress_kinds.txt" 2>/dev/null)"
check "upstream_errors.jsonl has one row per error line" "1" "$(wc -l <"$ev/upstream_errors.jsonl" 2>/dev/null | tr -d ' ')"
row="$(head -1 "$ev/upstream_errors.jsonl" 2>/dev/null)"
check "an error row carries provider_kind and status" "anthropic 429" \
    "$(python3 -c 'import json,sys; r=json.loads(sys.argv[1]); print(r["provider_kind"], r["status"])' "$row" 2>/dev/null)"
check "an error excerpt is capped at 512 bytes" "512" \
    "$(python3 -c 'import json,sys; print(len(json.loads(sys.argv[1])["excerpt"].encode()))' "$row" 2>/dev/null)"
res="$ev/client_result.json"
check "client_result schema marker" '"routectl-cell-evidence/1"' "$(result_get "$res" schema 2>/dev/null)"
check "client_result records driver_rc" "0" "$(result_get "$res" driver_rc 2>/dev/null)"
check "client_result records rig_rc" "0" "$(result_get "$res" rig_rc 2>/dev/null)"
check "client_result records the final exit" "0" "$(result_get "$res" exit 2>/dev/null)"
check "client_result records the lane" '"anthropic-api"' "$(result_get "$res" lane 2>/dev/null)"
check "client_result records the case" '"driver-selftest-17"' "$(result_get "$res" case 2>/dev/null)"
check "client_result records expected_ingress" '"anthropic"' "$(result_get "$res" expected_ingress 2>/dev/null)"
check "client_result records connection_mode" '"base-url"' "$(result_get "$res" connection_mode 2>/dev/null)"
check "client_result records the case's turn count" "1" "$(result_get "$res" turns 2>/dev/null)"
check "a complete cell names nothing missing" "{}" "$(result_get "$res" missing 2>/dev/null)"
check "the fixture still lands beside the evidence" "yes" \
    "$([ -f "$(default_landing_root "$work")/anthropic-api/driver-selftest-17${PROBE_LEAF_SUFFIX}/meta.json" ] && echo yes || echo no)"
check "no temp snapshot is left behind" "" "$(find "$ev" -name '.*.tmp' 2>/dev/null)"
check "a run that ended by itself keeps no trace" "no" "$([ -e "$ev/stopped_trace.log" ] && echo yes || echo no)"
rm -rf "$work"

# 17b: a failing driver (exit 4) still lands both snapshots and the result.
work="$(make_work)"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
PROBE_EXIT=9 STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17b || rc=$?
ev="$(evidence_dir_of "$work")"
check "a failing driver still exits 4" "4" "$rc"
for f in health.json usage.json client_result.json; do
    check "a failing driver still lands .cell-evidence/$f" "yes" "$([ -f "$ev/$f" ] && echo yes || echo no)"
done
check "the failed run's result records the driver's own code" "9" "$(result_get "$ev/client_result.json" driver_rc 2>/dev/null)"
check "the failed run's result records that the rig never ran" "null" "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
check "the failed run's result records exit 4" "4" "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
rm -rf "$work"

# 17c: a rig refusal (exit 5) still lands both snapshots and the result.
work="$(make_work)"
canned_trace_half_structural >"$work/canned-trace.log"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17c || rc=$?
ev="$(evidence_dir_of "$work")"
check "a rig refusal still exits 5" "5" "$rc"
for f in health.json usage.json client_result.json; do
    check "a rig refusal still lands .cell-evidence/$f" "yes" "$([ -f "$ev/$f" ] && echo yes || echo no)"
done
check "the refused run's result records driver_rc 0" "0" "$(result_get "$ev/client_result.json" driver_rc 2>/dev/null)"
check "the refused run's result records the rig's code" "1" "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
check "the refused run's result records exit 5" "5" "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
rm -rf "$work"

# 17g: a case whose pattern this dialect and driver can never put on the
# wire (scripts/drivers/lib/pattern_applicability.tsv) is not checked: the
# rig does not run, nothing lands, and the result says why instead of
# recording a refusal. The run launches scripts/drivers/codex.sh (the
# probe, under that name) through the `env NAME=VALUE` prefix the
# wire-watch runner uses, the probe records the same name, and the
# baseline case runs on the Responses dialect, the pair the table lists;
# the trace shows that dialect only.
work="$(make_work)"
cp "$work/bin/probe-driver" "$work/repo/scripts/drivers/codex.sh"
canned_trace | sed 's/ingress="anthropic"/ingress="openai-responses"/g' >"$work/canned-trace.log"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
PROBE_CLIENT_NAME=codex RUNNER_EXPECTED_INGRESS=openai-responses \
RUNNER_DRIVER="$work/repo/scripts/drivers/codex.sh" RUNNER_DRIVER_ENV=ROUTECTL_DRIVER_REQUEST_MODEL=m \
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17g || rc=$?
ev="$(evidence_dir_of "$work")"
check "a pattern its dialect cannot show exits 0, not 5" "0" "$rc"
check "the skipped run's result records that the rig never ran" "null" \
    "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
check "the skipped run's result names the pattern, dialect and driver" \
    '"pattern-not-applicable:baseline/openai-responses/codex"' \
    "$(result_get "$ev/client_result.json" rig_skipped 2>/dev/null)"
check "the skipped run lands no fixture" "" \
    "$(find "$(default_landing_root "$work")" -name meta.json 2>/dev/null)"
check "the skipped run says the rig did not run" "1" \
    "$(grep -c "the capture rig did not run" "$work/runner.log")"
rm -rf "$work"

# 17g-2: the same listed pair on a trace whose client spoke ANOTHER dialect
# is not skipped: the rig runs and refuses it for the dialect, so a client
# that ignored its carrier is never hidden behind the table.
work="$(make_work)"
cp "$work/bin/probe-driver" "$work/repo/scripts/drivers/codex.sh"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
PROBE_CLIENT_NAME=codex RUNNER_EXPECTED_INGRESS=openai-responses \
RUNNER_DRIVER="$work/repo/scripts/drivers/codex.sh" \
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17g || rc=$?
ev="$(evidence_dir_of "$work")"
check "a listed pair on a wrong-dialect trace is still refused" "5" "$rc"
check "the wrong-dialect run records no skip" '""' \
    "$(result_get "$ev/client_result.json" rig_skipped 2>/dev/null)"
rm -rf "$work"

# 17g-3: the skip keys on the driver the runner launched, never on the name
# the run record carries, which the client can rewrite. The case claims
# `mcp-tools`, which the table lists for external-agent-cli on every
# dialect, and the canned Anthropic trace offers no MCP tool. Launching
# scripts/drivers/external-agent-cli.sh skips the rig (the control); a
# record claiming that name from a launched driver the table does not list,
# or from a command that is no committed driver, is checked and refused.
for launched in scripts/drivers/external-agent-cli.sh scripts/drivers/probe-driver.sh bin/probe-driver; do
    work="$(make_work)"
    write_case "$work/repo/scripts/drivers/cases" driver-selftest-17g3 mcp-tools
    cp "$work/bin/probe-driver" "$work/repo/scripts/drivers/external-agent-cli.sh"
    cp "$work/bin/probe-driver" "$work/repo/scripts/drivers/probe-driver.sh"
    write_status_bodies "$work"
    port_ev="$(free_port)"
    rc=0
    case "$launched" in
        scripts/*) launched_path="$work/repo/$launched" ;;
        *) launched_path="$work/$launched" ;;
    esac
    PROBE_CLIENT_NAME=external-agent-cli RUNNER_DRIVER="$launched_path" \
    STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
    ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-17g3 || rc=$?
    ev="$(evidence_dir_of "$work")"
    if [ "$launched" = scripts/drivers/external-agent-cli.sh ]; then
        check "a launched external-agent-cli driver skips the mcp-tools check" "0" "$rc"
        check "the launched external-agent-cli driver's skip names it" \
            '"pattern-not-applicable:mcp-tools/anthropic/external-agent-cli"' \
            "$(result_get "$ev/client_result.json" rig_skipped 2>/dev/null)"
    else
        check "a record claiming external-agent-cli from $launched is still refused" "5" "$rc"
        check "a record claiming external-agent-cli from $launched records no skip" '""' \
            "$(result_get "$ev/client_result.json" rig_skipped 2>/dev/null)"
        check "a record claiming external-agent-cli from $launched records the rig's code" "1" \
            "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
    fi
    rm -rf "$work"
done

# 17h: the positive control for 17g. On the Anthropic dialect the table
# lists no `thinking` row for any driver, so a capture lacking an active
# thinking block (the canned trace is baseline-shaped) is still checked and
# still refused, and records no skip.
work="$(make_work)"
write_case "$work/repo/scripts/drivers/cases" driver-selftest-17h thinking
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
PROBE_CLIENT_NAME=codex \
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17h || rc=$?
ev="$(evidence_dir_of "$work")"
check "an applicable pattern the capture lacks is still refused" "5" "$rc"
check "the applicable refusal is the pattern check" "1" \
    "$(grep -c "none exhibited the wire pattern it claims ('thinking')" "$work/runner.log")"
check "the refused applicable run records the rig's code" "1" \
    "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
check "the refused applicable run records no skip" '""' \
    "$(result_get "$ev/client_result.json" rig_skipped 2>/dev/null)"
rm -rf "$work"

# 17d: a daemon that never became healthy (exit 3) lands no evidence, and a
# previous run's evidence in the same landing root does not survive to be
# read as this run's.
work="$(make_work)"
write_status_bodies "$work"
ev="$(evidence_dir_of "$work")"
mkdir -p "$ev"
cp "$work/status-health.json" "$ev/health.json"
port_ev="$(free_port)"
rc=0
STUB_MODE=deaf STUB_HEALTH_BODY="$work/status-health.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17d --timeout 2 || rc=$?
check "a never-healthy daemon still exits 3" "3" "$rc"
check "a never-healthy run lands no evidence dir" "no" "$([ -e "$ev" ] && echo yes || echo no)"
rm -rf "$work"

# 17e: a /status/health that 500s lands no health.json, and the result names
# the missing snapshot. The exit code is the run's, not the fetch's.
work="$(make_work)"
write_status_bodies "$work"
port_ev="$(free_port)"
rc=0
STUB_STATUS_MODE=health-500 STUB_HEALTH_BODY="$work/status-health.json" \
STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17e || rc=$?
ev="$(evidence_dir_of "$work")"
check "a failed health fetch does not change the exit code" "0" "$rc"
check "a failed health fetch lands no health.json" "no" "$([ -e "$ev/health.json" ] && echo yes || echo no)"
check "a failed health fetch still lands client_result.json" "yes" "$([ -f "$ev/client_result.json" ] && echo yes || echo no)"
check "client_result names the missing health snapshot and why" '"http 500"' \
    "$(result_get "$ev/client_result.json" missing/health.json 2>/dev/null)"
check "the usage snapshot is unaffected by the health failure" "yes" "$([ -f "$ev/usage.json" ] && echo yes || echo no)"
rm -rf "$work"

# 17n: the usage writer lags the response. The stub's usage total reads one
# short for its first three GETs; the runner waits for it to equal the
# trace's two request rows, so usage.json is the settled body and nothing is
# named missing.
work="$(make_work)"
write_status_bodies "$work"
printf '{"schema_version":3,"data":{"window":"all","totals":{"requests":1,"input_tokens":9},"observation":{"complete":true}}}\n' \
    >"$work/status-usage-early.json"
port_ev="$(free_port)"
rc=0
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
STUB_USAGE_EARLY_BODY="$work/status-usage-early.json" STUB_USAGE_LAG=3 \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17e || rc=$?
ev="$(evidence_dir_of "$work")"
check "a lagging usage total does not change the exit code" "0" "$rc"
check "usage.json is the body taken once the total caught up" "yes" \
    "$(cmp -s "$work/status-usage.json" "$ev/usage.json" && echo yes || echo no)"
check "a settled cell names nothing missing" "{}" "$(result_get "$ev/client_result.json" missing 2>/dev/null)"
check "a settled cell prints no settle warning" "0" "$(grep -c 'usage snapshot is taken unsettled' "$work/runner.log")"
rm -rf "$work"

# 17o: a usage total that never reaches the trace's count. The wait gives
# up at its cap with a warning, the run's exit code is unchanged, the
# runner's own fetch still takes usage.json, and finalize names it missing
# so the cell reads as unknown use.
work="$(make_work)"
write_status_bodies "$work"
request_finished_line req-3 >>"$work/canned-trace.log"
request_finished_line req-4 count_tokens >>"$work/canned-trace.log"
port_ev="$(free_port)"
rc=0
started="$(date +%s)"
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17e || rc=$?
elapsed=$(( $(date +%s) - started ))
ev="$(evidence_dir_of "$work")"
check "an unsettled usage total does not change the exit code" "0" "$rc"
check_log "the runner warns the snapshot is unsettled" "usage snapshot is taken unsettled" "$work/runner.log"
check_log "the warning names both counts" "traced 3, ledger 2" "$work/runner.log"
check "the wait is bounded by its cap" "yes" "$([ "$elapsed" -lt 40 ] && echo yes || echo no)"
check "the runner's fetch still takes usage.json" "yes" "$([ -f "$ev/usage.json" ] && echo yes || echo no)"
check "client_result names usage.json missing as unsettled" '"unsettled 3/2"' \
    "$(result_get "$ev/client_result.json" missing/usage.json 2>/dev/null)"
rm -rf "$work"

# 17f: the evidence dir is confined like --out: a symlink in its place is
# refused before any boot, and its target receives nothing.
work="$(make_work)"
mkdir -p "$work/scratch/cell" "$work/elsewhere"
ln -s "$work/elsewhere" "$work/scratch/cell/.cell-evidence"
port_ev="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f \
    --out "$work/scratch/cell" --out-root "$work/scratch" || rc=$?
check "a symlinked evidence dir is refused as a usage error" "2" "$rc"
check_log "the refusal names the symlink" "symlink component" "$work/runner.log"
check "the refused run booted no daemon" "no" "$([ -f "$work/stub.pid" ] && echo yes || echo no)"
check "the symlink target received nothing" "" "$(ls -A "$work/elsewhere")"
rm -rf "$work"

# 17i: a daemon that ignores SIGTERM is still stopped, within the grace
# period, on the normal path: the rig runs and the run exits 0 rather than
# waiting on the daemon forever. The outer bound turns a hang into exit 124.
# A killed daemon can end with a request still open, which leaves neither a
# `request finished` line nor a usage row, so the counts can agree on a
# total that misses it: the cell's usage.json is named missing even though
# the stub's trace and usage body agree (the same bodies read as settled in
# the clean-stop control of case 17p), and the wire-watch reader takes the
# cell as unknown use.
cell_use_of() {
    python3 -B -I - "$HERE/wire_watch" "$1" <<'READ'
import sys
sys.path.insert(0, sys.argv[1])
import evidence, run
read = evidence.read_cell(sys.argv[2])
kind = "complete" if isinstance(read, evidence.CellEvidence) else read.reason.value + " " + str(read.artifact)
print(kind, "tokens" if run.cell_tokens(sys.argv[2]) is not None else "unknown")
READ
}
# Snapshot bodies the reader accepts and reads tokens from, taken from its
# own test fixtures (whose shape is welded to the daemon's source there),
# plus the trace's two matching request rows.
write_reader_bodies() {
    python3 -B -I - "$HERE/wire_watch" "$1" <<'BODIES'
import json, sys
sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[1] + "/tests")
import test_evidence, test_usage_settlement
for name, body in (("status-health.json", test_evidence.health_body()), ("status-usage.json", test_usage_settlement.usage_with(2))):
    with open(sys.argv[2] + "/" + name, "w") as fh:
        fh.write(json.dumps(body) + "\n")
BODIES
    { request_finished_line req-1; request_finished_line req-2; } >>"$1/canned-trace.log"
}
work="$(make_work)"
write_reader_bodies "$work"
port_ev="$(free_port)"
rc=0
started="$(date +%s)"
STUB_MODE=ignores-term RUNNER_BOUND=60 \
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
elapsed=$(( $(date +%s) - started ))
ev="$(evidence_dir_of "$work")"
check "a daemon ignoring SIGTERM does not hang the normal stop path" "0" "$rc"
check "the stop is bounded by the grace period" "yes" "$([ "$elapsed" -lt 30 ] && echo yes || echo no)"
stub_pid="$(cat "$work/stub.pid" 2>/dev/null)"
check "the daemon ignoring SIGTERM is dead after the run" "no" \
    "$([ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null && echo yes || echo no)"
[ -n "$stub_pid" ] && kill -9 "$stub_pid" 2>/dev/null
check "a killed daemon's usage.json is named missing" '"daemon killed after the stop grace"' \
    "$(result_get "$ev/client_result.json" missing/usage.json 2>/dev/null)"
check "a killed daemon's trace artifacts are still written" "yes" \
    "$([ -f "$ev/fidelity.log" ] && [ -f "$ev/upstream_errors.jsonl" ] && echo yes || echo no)"
check "a killed daemon's cell reads as unknown use" "artifact-missing usage.json unknown" \
    "$(cell_use_of "$(default_landing_root "$work")")"
rm -rf "$work"

# 17p: a daemon whose shutdown fails (it exits non-zero on SIGTERM) can also
# have dropped an open request, so its usage.json is named missing too. The
# control is a clean stop over the same bodies, read the same way.
work="$(make_work)"
write_reader_bodies "$work"
port_ev="$(free_port)"
rc=0
STUB_TERM_EXIT=3 \
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
ev="$(evidence_dir_of "$work")"
check "a daemon exiting non-zero on stop does not change the exit code" "0" "$rc"
check "a daemon exiting non-zero on stop names usage.json missing" '"daemon exited 3"' \
    "$(result_get "$ev/client_result.json" missing/usage.json 2>/dev/null)"
rm -rf "$work"
work="$(make_work)"
write_reader_bodies "$work"
port_ev="$(free_port)"
rc=0
STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
check "a clean stop over the same bodies names nothing missing" "{}" \
    "$(result_get "$(evidence_dir_of "$work")/client_result.json" missing 2>/dev/null)"
check "a clean stop over the same bodies reads the cell's tokens" "complete tokens" \
    "$(cell_use_of "$(default_landing_root "$work")")"
rm -rf "$work"

# 17j: a signal to the runner while the driver is still running. The driver
# itself exits 0, so a runner that reported the interrupted command's own
# status would call the cell a success. INT must read as 130, TERM as 143
# and HUP (a closed terminal) as 129, both in the process status and in
# client_result.json, and none may leave the daemon running.
for sig_pair in INT:130 TERM:143 HUP:129; do
    sig="${sig_pair%%:*}"
    want="${sig_pair#*:}"
    work="$(make_work)"
    port_ev="$(free_port)"
    rc=0
    PROBE_SIGNAL_RUNNER="$sig" \
    ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
    ev="$(evidence_dir_of "$work")"
    check "SIG$sig mid-drive exits $want" "$want" "$rc"
    check "SIG$sig mid-drive records exit $want in client_result.json" "$want" \
        "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
    stub_pid="$(cat "$work/stub.pid" 2>/dev/null)"
    check "SIG$sig mid-drive leaves no daemon behind" "no" \
        "$([ -n "$stub_pid" ] && kill -0 "$stub_pid" 2>/dev/null && echo yes || echo no)"
    rm -rf "$work"
done

# 17q: a signal while the client hangs and ignores SIGTERM. Bash holds a trap
# back until a foreground command ends, so the runner must not wait for the
# client in the foreground, and must end it itself: the client, and a child it
# put in a session of its own. The snapshots are taken after that, while the
# daemon still answers, so the evidence reads as complete, use included. The
# client never ends by itself, so only the runner's stop can end this case
# before RUNNER_BOUND does (137).
write_hung_driver() {
    cat >"$1" <<'HUNG'
#!/usr/bin/env bash
trap '' TERM INT HUP
setsid bash -c 'trap "" TERM INT HUP; echo $$ >"$1"; while :; do sleep 0.2; done' _ "$PROBE_OUT.child" &
echo $$ >"$PROBE_OUT.client"
while [ ! -s "$PROBE_OUT.child" ]; do sleep 0.05; done
kill -s "$PROBE_SIGNAL_RUNNER" "$PPID"
while :; do sleep 0.2; done
HUNG
    chmod +x "$1"
}
alive_pid() {
    [ -s "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null && echo yes || echo no
}
for sig_pair in INT:130 TERM:143 HUP:129; do
    sig="${sig_pair%%:*}"
    want="${sig_pair#*:}"
    work="$(make_work)"
    write_reader_bodies "$work"
    write_hung_driver "$work/bin/hung-driver"
    port_ev="$(free_port)"
    rc=0
    PROBE_SIGNAL_RUNNER="$sig" RUNNER_BOUND=60 RUNNER_DRIVER="$work/bin/hung-driver" \
    STUB_HEALTH_BODY="$work/status-health.json" STUB_USAGE_BODY="$work/status-usage.json" \
    ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
    ev="$(evidence_dir_of "$work")"
    check "SIG$sig with a hung client exits $want" "$want" "$rc"
    check "SIG$sig with a hung client records exit $want" "$want" \
        "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
    check "SIG$sig with a hung client leaves whole evidence and the cell's use" "complete tokens" \
        "$(cell_use_of "$(default_landing_root "$work")")"
    check "SIG$sig with a hung client keeps the trace" "yes" \
        "$(grep -q 'request finished' "$ev/stopped_trace.log" 2>/dev/null && echo yes || echo no)"
    check "the kept trace is owner-only" "600" "$(stat -c %a "$ev/stopped_trace.log" 2>/dev/null)"
    check "the hung client was started (control)" "yes" \
        "$([ -s "$work/probe.txt.client" ] && [ -s "$work/probe.txt.child" ] && echo yes || echo no)"
    check "SIG$sig ends the hung client" "no" "$(alive_pid "$work/probe.txt.client")"
    check "SIG$sig ends the child in its own session" "no" "$(alive_pid "$work/probe.txt.child")"
    check "SIG$sig with a hung client leaves no daemon" "no" "$(alive_pid "$work/stub.pid")"
    check "SIG$sig with a hung client leaves no workspace" "" "$(ls -A "$work/runs" 2>/dev/null)"
    for pid_file in probe.txt.client probe.txt.child stub.pid; do
        [ "$(alive_pid "$work/$pid_file")" = no ] || kill -9 "$(cat "$work/$pid_file")" 2>/dev/null
    done
    rm -rf "$work"
done

# 17r: the kept trace is dropped, with a line that says so, when it holds the
# credential the run holds. The daemon's trace never should; here it does.
work="$(make_work)"
write_hung_driver "$work/bin/hung-driver"
printf 'leaked %s here\n' "$SELFTEST_CELL_TOKEN" >>"$work/canned-trace.log"
port_ev="$(free_port)"
rc=0
PROBE_SIGNAL_RUNNER=TERM RUNNER_BOUND=60 RUNNER_DRIVER="$work/bin/hung-driver" \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
ev="$(evidence_dir_of "$work")"
check "a stopped run whose trace holds its credential exits 143" "143" "$rc"
check "its kept trace is one line that says why" "[trace dropped: it holds a credential of this run]" \
    "$(cat "$ev/stopped_trace.log" 2>/dev/null)"
check "the credential is nowhere in the evidence or the log" "0" \
    "$(cat "$ev"/* "$work/runner.log" | grep -cF -- "$SELFTEST_CELL_TOKEN")"
rm -rf "$work"

# 17k: a second, DIFFERENT signal landing inside cleanup must not replace
# the first one's status. Traps nest in bash, so a TERM handled while the
# INT cleanup is still running would re-enter it and exit 143. The second
# signal is sent once, right after cleanup reads its incoming status (the
# earliest point it can arrive), located by content in this case's own copy
# of the runner, so the window is hit every run rather than by timing.
inject_second_signal() {
    python3 -I - "$1" <<'INJECT'
import re, sys
path = sys.argv[1]
text = open(path).read()
anchor = re.compile(r"^(cleanup\(\) \{\n  local rc=\$\?\n)", re.M)
if len(anchor.findall(text)) != 1:
    sys.exit("cleanup anchor not found exactly once")
second = '  [ -n "${SECOND_SENT:-}" ] || [ $# -eq 0 ] || { SECOND_SENT=1; kill -TERM $$; }\n'
text = anchor.sub(lambda m: m.group(1) + second, text)
open(path, "w").write(text)
INJECT
}
work="$(make_work)"
rc=0
inject_second_signal "$work/repo/scripts/capture_driver.sh" || rc=$?
check "the second-signal injection found its anchor" "0" "$rc"
port_ev="$(free_port)"
rc=0
PROBE_SIGNAL_RUNNER=INT \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
ev="$(evidence_dir_of "$work")"
check "a TERM inside the INT cleanup keeps exit 130" "130" "$rc"
check "a TERM inside the INT cleanup keeps 130 in client_result.json" "130" \
    "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
rm -rf "$work"

# 17l: the evidence writer runs inside cleanup, where INT and TERM are
# ignored and that disposition is inherited, so a writer stuck past its
# bound shrugs off timeout's SIGTERM. The bound must still hold: the run
# finishes, keeps its own exit code, and says the evidence was not written.
# The case's repo copy carries a writer that ignores SIGTERM and never ends,
# and a runner whose writer bound is lowered (located by content) so the
# case does not wait out the full minute.
work="$(make_work)"
rc=0
python3 -I - "$work/repo/scripts/capture_driver.sh" <<'BOUND' || rc=$?
import re, sys
path = sys.argv[1]
text = open(path).read()
pattern = re.compile(r"^EVIDENCE_WRITE_SECONDS=60$", re.M)
if len(pattern.findall(text)) != 1:
    sys.exit("writer bound not found exactly once")
open(path, "w").write(pattern.sub("EVIDENCE_WRITE_SECONDS=2", text))
BOUND
check "the writer bound was found in the runner copy" "0" "$rc"
cat >"$work/repo/scripts/drivers/lib/cell_evidence.py" <<'WRITER'
import signal, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
time.sleep(600)
WRITER
port_ev="$(free_port)"
rc=0
started="$(date +%s)"
RUNNER_BOUND=90 \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
elapsed=$(( $(date +%s) - started ))
check "a writer ignoring SIGTERM does not hold the run" "0" "$rc"
check "the writer bound holds inside cleanup" "yes" "$([ "$elapsed" -lt 45 ] && echo yes || echo no)"
check_log "a killed writer is still reported" "could not write the cell evidence" "$work/runner.log"
rm -rf "$work"

# 17m: a daemon that survives SIGKILL (stuck in uninterruptible sleep, with
# the kill pending) cannot be produced without privileges, so the case
# reproduces its observable state: this case's runner copy has its SIGKILL
# line (located by content) removed, and the stub ignores SIGTERM. The
# runner must not wait on the pid forever, must not run the rig or parse a
# trace the daemon may still be writing, and must report the failure as its
# own exit code, in the process status and in client_result.json. Two
# paths reach the stop: the normal one after a clean driver, and cleanup
# entered with a nonzero status (a failing driver, exit 4) -- survival
# overrides that status too, since an unkillable daemon is the worse fault.
remove_sigkill() {
    python3 -I - "$1" <<'NOKILL'
import re, sys
path = sys.argv[1]
text = open(path).read()
pattern = re.compile(r'^(\s*)kill -9 "\$DAEMON_PID" 2>/dev/null \|\| true$', re.M)
if len(pattern.findall(text)) != 1:
    sys.exit("SIGKILL line not found exactly once")
open(path, "w").write(pattern.sub(r"\1:", text))
NOKILL
}
for unkillable_path in normal:0 failing-driver:9; do
    path_name="${unkillable_path%%:*}"
    probe_exit="${unkillable_path#*:}"
    work="$(make_work)"
    rc=0
    remove_sigkill "$work/repo/scripts/capture_driver.sh" || rc=$?
    check "[$path_name] the SIGKILL line was found in the runner copy" "0" "$rc"
    port_ev="$(free_port)"
    rc=0
    started="$(date +%s)"
    PROBE_EXIT="$probe_exit" STUB_MODE=ignores-term RUNNER_BOUND=60 \
    ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
    elapsed=$(( $(date +%s) - started ))
    ev="$(evidence_dir_of "$work")"
    check "[$path_name] a daemon that outlives SIGKILL exits 9" "9" "$rc"
    check "[$path_name] the unkillable-daemon stop is bounded" "yes" \
        "$([ "$elapsed" -lt 30 ] && echo yes || echo no)"
    check "[$path_name] the unkillable-daemon run records exit 9" "9" \
        "$(result_get "$ev/client_result.json" exit 2>/dev/null)"
    check "[$path_name] the unkillable-daemon run records the driver's code" "$probe_exit" \
        "$(result_get "$ev/client_result.json" driver_rc 2>/dev/null)"
    check "[$path_name] the unkillable-daemon run never ran the rig" "null" \
        "$(result_get "$ev/client_result.json" rig_rc 2>/dev/null)"
    check "[$path_name] the unkillable-daemon run lands no fixture" "no" \
        "$([ -e "$(default_landing_root "$work")/anthropic-api/driver-selftest-17f${PROBE_LEAF_SUFFIX}" ] && echo yes || echo no)"
    check "[$path_name] the unkillable-daemon run parses no live trace" '"daemon still running"' \
        "$(result_get "$ev/client_result.json" missing/fidelity.log 2>/dev/null)"
    check "[$path_name] the unkillable-daemon run writes no trace artifact" "no" \
        "$([ -e "$ev/fidelity.log" ] && echo yes || echo no)"
    check_log "[$path_name] the unkillable daemon is named in the log" "survived SIGKILL" "$work/runner.log"
    stub_pid="$(cat "$work/stub.pid" 2>/dev/null)"
    [ -n "$stub_pid" ] && kill -9 "$stub_pid" 2>/dev/null
    rm -rf "$work"
done

# 17n: the outer bound on the evidence writer must take the scrub checker
# down with it. The checker runs in its own session (so the writer's own
# bound can kill its whole group), which means killing the writer alone
# would orphan it. This case's repo copy carries a stand-in checker that
# forks a child and then blocks, and a runner with its writer bound lowered
# (both located by content); the driver fails so the rig, which also runs
# the scrubber, never starts. After the run neither process may survive.
work="$(make_work)"
{ canned_trace; evidence_trace_lines; } >"$work/canned-trace.log"
rc=0
python3 -I - "$work/repo/scripts/capture_driver.sh" <<'BOUND' || rc=$?
import re, sys
path = sys.argv[1]
text = open(path).read()
for name, value in (("EVIDENCE_WRITE_SECONDS", "60"), ("EVIDENCE_KILL_AFTER_SECONDS", "5")):
    pattern = re.compile(rf"^{name}={value}$", re.M)
    if len(pattern.findall(text)) != 1:
        sys.exit(name + " not found exactly once")
    text = pattern.sub(f"{name}=1", text)
open(path, "w").write(text)
BOUND
check "the writer bounds were found in the runner copy" "0" "$rc"
cat >"$work/repo/scripts/scrub-fixture.sh" <<CHECKER
sleep 300 &
printf '%s %s\n' "\$\$" "\$!" >"$work/checker.pids"
exec sleep 300
CHECKER
port_ev="$(free_port)"
rc=0
PROBE_EXIT=9 RUNNER_BOUND=60 \
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f || rc=$?
check "a bounded-out writer keeps the run's own exit code" "4" "$rc"
read -r checker_pid checker_child <"$work/checker.pids" 2>/dev/null
check "the stand-in checker was reached" "yes" "$([ -n "${checker_child:-}" ] && echo yes || echo no)"
check "no scrub checker outlives the writer bound" "no" \
    "$({ [ -n "${checker_pid:-}" ] && kill -0 "$checker_pid" 2>/dev/null; } ||
        { [ -n "${checker_child:-}" ] && kill -0 "$checker_child" 2>/dev/null; } && echo yes || echo no)"
[ -n "${checker_pid:-}" ] && kill -9 "$checker_pid" 2>/dev/null
[ -n "${checker_child:-}" ] && kill -9 "$checker_child" 2>/dev/null
rm -rf "$work"

# 17h: a previous run's evidence that cannot be removed is a usage error
# before any boot, never an older snapshot left to be read as this run's.
work="$(make_work)"
stale="$work/scratch/cell/.cell-evidence"
mkdir -p "$stale"
printf 'stale\n' >"$stale/health.json"
chmod 555 "$stale"
port_ev="$(free_port)"
rc=0
ROUTECTL_DRIVER_PORT_MIN="$port_ev" ROUTECTL_DRIVER_PORT_MAX="$port_ev" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-17f \
    --out "$work/scratch/cell" --out-root "$work/scratch" || rc=$?
check "an unremovable stale evidence dir is refused as a usage error" "2" "$rc"
check_log "the refusal names the evidence dir" "could not remove the previous evidence" "$work/runner.log"
check "the refused run booted no daemon" "no" "$([ -f "$work/stub.pid" ] && echo yes || echo no)"
chmod 755 "$stale"
rm -rf "$work"

# 17g: extractor rows. Each row is one trace line and the ingress tokens
# (or error rows) the extractor must read off it. A body that quotes a
# trace line or a field sits AFTER the first emitter target, and a span
# field sits BEFORE it, so neither may contribute.
xwork="$(mktemp -d)"
ingress_row() {
    local label="$1" expected="$2" line="$3"
    printf '%s\n' "$line" >"$xwork/trace.log"
    check "ingress row: $label" "$expected" \
        "$(python3 -I "$CELL_EVIDENCE" extract-lines ingress "$xwork/trace.log" | tr '\n' ' ')"
}
error_row_count() {
    local label="$1" expected="$2" line="$3"
    printf '%s\n' "$line" >"$xwork/trace.log"
    check "error row: $label" "$expected" \
        "$(python3 -I "$CELL_EVIDENCE" extract-lines errors "$xwork/trace.log" | wc -l | tr -d ' ')"
}
X_SPAN='request{method=POST path=/v1/chat/completions request_id=019eab77-0000-4000-8000-0000000000f2}:chat_completions{ingress="openai_compat"}'
# X_T is the target as plain text, the form a quoted or planted copy takes;
# X_S is the target as the formatter draws an event's own.
X_T='routectl_core::log_safe:'
X_S="$(styled_target routectl_core::log_safe)"
ingress_row "the anchored line yields its token" "openai " \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"openai\" body={} redact_prompts_enabled=false"
ingress_row "a body quoting ingress=\"openai\" adds no token" "anthropic " \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"anthropic\" body={\"content\":\"ingress=\\\"openai\\\"\"} redact_prompts_enabled=false"
# A truncated or non-JSON body can carry the field with RAW quotes, which
# an extractor that took the last (or any) `ingress="..."` on the line
# would read.
ingress_row "a raw-quoted ingress=\"openai\" in the body adds no token" "anthropic " \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"anthropic\" body=say ingress=\"openai\" ... [truncated at 64 bytes] redact_prompts_enabled=false"
ingress_row "a span-only ingress field is not an event token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S outgoing request body provider_kind=\"openai-compat\" provider=p body={} redact_prompts_enabled=false"
ingress_row "a body quoting a whole ingress line adds no token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S outgoing request body provider_kind=\"openai-compat\" provider=p body={\"c\":\"$X_T ingress request body ingress=\\\"openai-responses\\\"\"} redact_prompts_enabled=false"
# Raw (unescaped) quotes: a truncated or non-JSON body can carry a whole
# trace line verbatim, so only the FIRST emitter target on the line counts.
ingress_row "a raw-quoted ingress line in a body adds no token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S outgoing request body provider_kind=\"openai-compat\" provider=p body=say $X_T ingress request body ingress=\"openai\" body={} ... [truncated at 64 bytes] redact_prompts_enabled=false"
ingress_row "an ANSI-styled line is stripped before the anchor" "openai-responses " \
    $'\x1b[2m2026-08-25T10:00:00.000000Z\x1b[0m \x1b[35mTRACE\x1b[0m request\x1b[1m{\x1b[0mrequest_id=x\x1b[1m}\x1b[0m: \x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m ingress request body ingress="openai-responses" body={}'
error_row_count "the anchored error line yields a row" "1" \
    "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"openai-compat\" provider=\"openai-compat:up\" status=404 body={}"
error_row_count "a body quoting an error line yields no row" "0" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"openai\" body={\"c\":\"$X_T upstream error body provider_kind=\\\"x\\\" provider=p status=500 body={}\"}"
error_row_count "a raw-quoted error line in a body yields no row" "0" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"openai\" body=say $X_T upstream error body provider_kind=\"x\" provider=p status=500 body={} ... [truncated at 64 bytes] redact_prompts_enabled=false"
# The client-chosen model name is rendered raw (printable ASCII, braces
# included) as the `alias` span field, BEFORE the event's own target. A
# model name that spells a whole event must not be read as one: neither
# when the real event is another log_safe line, nor when the real target
# is a different module, nor when the planted text carries no brace.
X_ALIAS_SPAN='request{method=POST path=/v1/messages request_id=019eab77-0000-4000-8000-0000000000f3}:complete_with_options'
X_REAL_TAIL="complete{provider=anthropic:p model=m}: $X_S outgoing request body provider_kind=\"anthropic\" provider=p body={} redact_prompts_enabled=false"
error_row_count "an error event planted in the alias span yields no row" "0" \
    "2026-08-25T10:00:00.000000Z TRACE $X_ALIAS_SPAN{alias=x}: $X_T upstream error body provider_kind=\"anthropic\" provider=p status=500 body=forged}:$X_REAL_TAIL"
ingress_row "an ingress event planted in the alias span adds no token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_ALIAS_SPAN{alias=x}: $X_T ingress request body ingress=\"openai\" body={}}:$X_REAL_TAIL"
ingress_row "a brace-free planted ingress event adds no token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_ALIAS_SPAN{alias=x: $X_T ingress request body ingress=\"openai\" y}:$X_REAL_TAIL"
ingress_row "a planted ingress event over another module's event adds no token" "" \
    "2026-08-25T10:00:00.000000Z  INFO $X_ALIAS_SPAN{alias=x}: $X_T ingress request body ingress=\"openai\" }:complete{provider=anthropic:p model=m}: $(styled_target routectl_router::router::dispatch) dispatching attempt=1"
ingress_row "a benign alias span does not hide the real ingress event" "openai " \
    "2026-08-25T10:00:00.000000Z TRACE $X_ALIAS_SPAN{alias=my-alias}: $X_S ingress request body ingress=\"openai\" body={} redact_prompts_enabled=false"
# The sink writes an ESC inside field text as the visible four characters
# `\x1b`, so a span value spelling the STYLED target is still plain text.
ingress_row "a planted escaped-styled target in the alias span adds no token" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_ALIAS_SPAN{alias=\\x1b[2mroutectl_core::log_safe\\x1b[0m\\x1b[2m:\\x1b[0m ingress request body ingress=\"openai\" }:$X_REAL_TAIL"
# Fail closed: an unstyled trace has no boundary a field cannot forge.
ingress_row "an unstyled event line contributes nothing" "" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_T ingress request body ingress=\"openai\" body={} redact_prompts_enabled=false"

# Upstream error excerpts are written to disk beside the fixture, so a
# credential an upstream echoed into its error text (in a JSON message or
# in plain text, where no name-keyed redaction sees it) must never land
# there. Keys are assembled at runtime so no literal sits in this file.
error_excerpt() {
    local label="$1" expected="$2" body="$3"
    printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=401 body=$body" \
        >"$xwork/trace.log"
    check "error excerpt: $label" "$expected" \
        "$(python3 -I "$CELL_EVIDENCE" extract-lines errors "$xwork/trace.log" |
            python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["excerpt"])' 2>/dev/null)"
}
X_KEY="sk-ant-api03-$(printf 'Q%.0s' $(seq 1 24))"
X_BEARER="Bearer $(printf 'z%.0s' $(seq 1 24))"
X_OMITTED='[omitted: credential-shaped content]'
error_excerpt "a key inside a JSON error message is omitted" "$X_OMITTED" \
    "{\"error\":{\"message\":\"invalid key $X_KEY\"}}"
error_excerpt "a key in a plain-text error body is omitted" "$X_OMITTED" \
    "invalid x-api-key $X_KEY supplied"
error_excerpt "a bearer token in a plain-text error body is omitted" "$X_OMITTED" \
    "rejected Authorization: $X_BEARER"
error_excerpt "a key straddling the excerpt cap is omitted" "$X_OMITTED" \
    "$(printf 'p%.0s' $(seq 1 500)) $X_KEY"
error_excerpt "a clean error body keeps its excerpt" '{"error":{"message":"rate limited"}}' \
    '{"error":{"message":"rate limited"}}'
# One dirty row must not cost its clean neighbours their excerpts.
{
    printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=clean one"
    printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=401 body=bad $X_KEY"
    printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=500 body=clean two"
} >"$xwork/trace.log"
check "error excerpt: only the dirty row of a mixed batch is omitted" \
    "clean one|$X_OMITTED|clean two" \
    "$(python3 -I "$CELL_EVIDENCE" extract-lines errors "$xwork/trace.log" |
        python3 -c 'import json,sys; print("|".join(json.loads(l)["excerpt"] for l in sys.stdin))' 2>/dev/null)"
# Fail closed: with no checker beside the writer, nothing can be verified.
mkdir -p "$xwork/lone/scripts/drivers/lib"
cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$xwork/lone/scripts/drivers/lib/"
printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=rate limited" \
    >"$xwork/trace.log"
check "error excerpt: a body that cannot be checked is omitted" "$X_OMITTED" \
    "$(python3 -I "$xwork/lone/scripts/drivers/lib/cell_evidence.py" extract-lines errors "$xwork/trace.log" |
        python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["excerpt"])' 2>/dev/null)"

# Defense in depth for a credential no shape rule knows: an excerpt whose
# body carries the literal value of a credential the run holds is omitted.
# The key is random and prefix-less, so only this rule can see it; the same
# body with the variable unset is the control that attributes the omission.
X_ENV_KEY="$(head -c 400 /dev/urandom | tr -dc 'A-Za-z0-9' | head -c 40)"
X_ENV_LINE="2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"bedrock\" provider=p status=403 body={\"message\":\"key $X_ENV_KEY is not authorized\"}"
env_excerpt() {
    printf '%s\n' "$X_ENV_LINE" >"$xwork/trace.log"
    env "$@" python3 -I "$CELL_EVIDENCE" extract-lines errors "$xwork/trace.log" |
        python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["excerpt"])' 2>/dev/null
}
check "the run's random key is 40 chars" "40" "${#X_ENV_KEY}"
check "error excerpt: a held credential's value in a body is omitted" "$X_OMITTED" \
    "$(env_excerpt ROUTECTL_DRIVER_BEDROCK_API_KEY="$X_ENV_KEY")"
check "error excerpt: a held ollama key's value in a body is omitted" "$X_OMITTED" \
    "$(env_excerpt ROUTECTL_DRIVER_OLLAMA_API_KEY="$X_ENV_KEY")"
check "error excerpt: a held account id's value in a body is omitted" "$X_OMITTED" \
    "$(env_excerpt ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID="$X_ENV_KEY")"
check "error excerpt: the same body is kept when no credential holds it" \
    "{\"message\":\"key $X_ENV_KEY is not authorized\"}" \
    "$(env_excerpt -u ROUTECTL_DRIVER_BEDROCK_API_KEY ROUTECTL_DRIVER_OPENAI_API_KEY="other-$X_ENV_KEY-other")"
check "error excerpt: a held value under the length floor is ignored" \
    "{\"message\":\"key $X_ENV_KEY is not authorized\"}" \
    "$(env_excerpt ROUTECTL_DRIVER_BEDROCK_API_KEY="${X_ENV_KEY:0:15}")"
check "error excerpt: a non-credential driver variable is ignored" \
    "{\"message\":\"key $X_ENV_KEY is not authorized\"}" \
    "$(env_excerpt ROUTECTL_DRIVER_REQUEST_MODEL="$X_ENV_KEY")"

# An upstream request id (`req_` plus an opaque run) is a correlation id,
# not a credential: the writer rewrites it to `req_REDACTED` before the cut,
# so an Anthropic-format rejection keeps its reason. The credential checks
# never rely on the rewrite: held values are looked for in the original
# body, and the scrubber's verdict on the original counts for every class
# but the request id. Beside each kept body, the same body carrying a
# credential is still omitted. The ids are random and built at runtime.
X_REQ_ID="req_011C$(head -c 400 /dev/urandom | tr -dc 'A-Za-z0-9' | head -c 24)"
check "the run's random request id is 32 chars" "32" "${#X_REQ_ID}"
anthropic_rejection() {
    local kind="$1" message="$2" request_id="$3"
    printf '{"type":"error","error":{"type":"%s","message":"%s"},"request_id":"%s"}' \
        "$kind" "$message" "$request_id"
}
# The backticks are the upstream's own message text, not a substitution.
# shellcheck disable=SC2016
X_BETA_MSG='Unexpected value(s) `x` for the `anthropic-beta` header. Please consult our documentation at docs.anthropic.com or try again without the header.'
X_NOT_FOUND_MSG='model: claude-x-0'
req_excerpt() {
    local body="$1"
    shift
    printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=400 body=$body" \
        >"$xwork/trace.log"
    env "$@" python3 -I "$CELL_EVIDENCE" extract-lines errors "$xwork/trace.log" |
        python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["excerpt"])' 2>/dev/null
}
check "error excerpt: a rejection's request id is shown as req_REDACTED" \
    "$(anthropic_rejection invalid_request_error "$X_BETA_MSG" req_REDACTED)" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "$X_BETA_MSG" "$X_REQ_ID")")"
check "error excerpt: a not_found_error's request id is shown as req_REDACTED" \
    "$(anthropic_rejection not_found_error "$X_NOT_FOUND_MSG" req_REDACTED)" \
    "$(req_excerpt "$(anthropic_rejection not_found_error "$X_NOT_FOUND_MSG" "$X_REQ_ID")")"
check "error excerpt: an escaped request_id key is rewritten too" \
    '{\"request_id\":\"req_REDACTED\"}' \
    "$(req_excerpt "{\\\"request_id\\\":\\\"$X_REQ_ID\\\"}")"
check "error excerpt: a JSON-escaped rejection keeps its reason with req_REDACTED" \
    '{\"type\":\"error\",\"error\":{\"message\":\"model: claude-x-0\"},\"request_id\":\"req_REDACTED\"}' \
    "$(req_excerpt "{\\\"type\\\":\\\"error\\\",\\\"error\\\":{\\\"message\\\":\\\"$X_NOT_FOUND_MSG\\\"},\\\"request_id\\\":\\\"$X_REQ_ID\\\"}")"
check "error excerpt: a percent-encoded rejection keeps its reason with req_REDACTED" \
    '%7B%22error%22%3A%22model%3A%20claude-x-0%22%2C%22request_id%22%3A%22req_REDACTED%22%7D' \
    "$(req_excerpt "%7B%22error%22%3A%22model%3A%20claude-x-0%22%2C%22request_id%22%3A%22$X_REQ_ID%22%7D")"
# The id starts 8 bytes before the 512-byte cap: the cut is taken from the
# rewritten body, so the excerpt ends inside the placeholder and holds no
# run of the original id.
X_STRADDLE_HEAD='{"type":"error","error":{"type":"invalid_request_error","message":"'
X_STRADDLE_TAIL='"},"request_id":"'
X_STRADDLE_PAD="$(printf 'p%.0s' $(seq 1 $((504 - ${#X_STRADDLE_HEAD} - ${#X_STRADDLE_TAIL}))))"
X_STRADDLE_PREFIX="$X_STRADDLE_HEAD$X_STRADDLE_PAD$X_STRADDLE_TAIL"
check "the straddling id starts 8 bytes before the cap" "504" "${#X_STRADDLE_PREFIX}"
X_STRADDLE_KEPT="$(req_excerpt "$X_STRADDLE_PREFIX$X_REQ_ID\"}")"
check "error excerpt: a request id straddling the cap is cut after the rewrite" \
    "${X_STRADDLE_PREFIX}req_REDA" "$X_STRADDLE_KEPT"
check "error excerpt: no fragment of a straddling id survives the cut" "" \
    "$(printf '%s' "$X_STRADDLE_KEPT" | grep -o "${X_REQ_ID:0:8}" || true)"
check "error excerpt: a request id beside a key is still omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "invalid key $X_KEY" "$X_REQ_ID")")"
check "error excerpt: a request id beside a bearer token is still omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "rejected Authorization: $X_BEARER" "$X_REQ_ID")")"
check "error excerpt: a request id beside a held credential is still omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "key $X_ENV_KEY is not authorized" "$X_REQ_ID")" \
        ROUTECTL_DRIVER_ANTHROPIC_API_KEY="$X_ENV_KEY")"
check "error excerpt: the held-credential body is kept when no credential holds it" \
    "$(anthropic_rejection invalid_request_error "key $X_ENV_KEY is not authorized" req_REDACTED)" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "key $X_ENV_KEY is not authorized" "$X_REQ_ID")" \
        -u ROUTECTL_DRIVER_ANTHROPIC_API_KEY)"
# A `req_` run inside a longer token is not a request id: a key whose
# opaque run is one is left whole for the credential check, which a
# rewrite would leave too short to flag.
check "error excerpt: a key whose opaque run is a req_ id is still omitted" "$X_OMITTED" \
    "$(req_excerpt "invalid key ${X_KEY%%Q*}$X_REQ_ID")"
# A held credential the rewrite would change: one whose whole value has the
# request-id shape, and ones whose value carries a request-id run after a
# percent-encoded or JSON-escaped separator, which the rewrite treats as a
# token boundary. Each is omitted whole, so no fragment of it is written;
# the same body with no credential held is the control.
X_HELD_PCT="$X_ENV_KEY%2F$X_REQ_ID"
X_HELD_NL="$X_ENV_KEY\\n$X_REQ_ID"
check "the escaped held value carries a literal backslash-n" "1" \
    "$(printf '%s' "$X_HELD_NL" | grep -cF "$X_ENV_KEY\\n")"
check "error excerpt: a held credential shaped as a request id is omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "$X_BETA_MSG" "$X_REQ_ID")" \
        ROUTECTL_DRIVER_ANTHROPIC_API_KEY="$X_REQ_ID")"
check "error excerpt: a held credential with a %2F request-id run is omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "invalid key $X_HELD_PCT" "$X_REQ_ID")" \
        ROUTECTL_DRIVER_ANTHROPIC_API_KEY="$X_HELD_PCT")"
check "error excerpt: a held credential with an escaped-newline request-id run is omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "invalid key $X_HELD_NL" "$X_REQ_ID")" \
        ROUTECTL_DRIVER_ANTHROPIC_API_KEY="$X_HELD_NL")"
check "error excerpt: the %2F body is kept rewritten when no credential holds it" \
    "$(anthropic_rejection invalid_request_error "invalid key $X_ENV_KEY%2Freq_REDACTED" req_REDACTED)" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "invalid key $X_HELD_PCT" "$X_REQ_ID")" \
        -u ROUTECTL_DRIVER_ANTHROPIC_API_KEY)"
# A shape rule's floor can sit between a token and its rewrite: a bearer
# token whose run ends in a request id is 16+ characters as traced and 15
# once rewritten, so only the scrubber's verdict on the original sees it.
X_SHORT_BEARER="Bearer ab.$X_REQ_ID"
check "the rewritten bearer run is under the scrubber's 16-char floor" "15" \
    "$(printf '%s' "ab.req_REDACTED" | wc -c | tr -d ' ')"
check "error excerpt: a bearer token the rewrite cuts below its floor is omitted" "$X_OMITTED" \
    "$(req_excerpt "$(anthropic_rejection invalid_request_error "rejected Authorization: $X_SHORT_BEARER" "$X_REQ_ID")")"

# The held-credential name pattern is a vocabulary the lane configs must
# fit: every secret a lane resolves through an `env://` ref is a credential
# the run holds, and a name the pattern missed would be one whose echo the
# writer could not omit. Welded here against every committed lane config,
# so a lane added with a new suffix is red rather than silently uncovered.
# The positive control: the configs must yield refs, or the loop is vacuous.
held_pattern="$(sed -n 's/^HELD_CREDENTIAL_NAME = re.compile(r"\(.*\)")$/\1/p' "$CELL_EVIDENCE")"
check_ne "the writer declares a held-credential name pattern" "" "$held_pattern"
lane_refs="$(cat "$HERE"/drivers/config/*.toml |
    grep -v '^[[:space:]]*#' | grep -oE '"env://[A-Za-z0-9_]+"' | tr -d '"' | sed 's|^env://||' | sort -u)"
check_ne "the lane configs carry env:// credential refs" "" "$lane_refs"
unmatched="$(printf '%s\n' "$lane_refs" | python3 -I -c 'import re, sys
pattern = re.compile(sys.argv[1])
print(" ".join(name for name in sys.stdin.read().split() if not pattern.match(name)))' "$held_pattern")"
check "every lane config env:// ref is a held credential name" "" "$unmatched"

# The scratch copy of the error bodies the checker scans must live beside
# the trace (inside the run workspace the runner removes), never in the
# shared temp root, where a writer killed mid-check would leave full error
# bodies behind. A stand-in checker records the directory it was handed and
# its pid, then blocks so the writer can be SIGKILLed mid-check.
mkdir -p "$xwork/scratchcase/scripts/drivers/lib" "$xwork/scratchcase/run" "$xwork/tmp"
cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$xwork/scratchcase/scripts/drivers/lib/"
cat >"$xwork/scratchcase/scripts/scrub-fixture.sh" <<'CHECKER'
printf '%s %s\n' "$$" "$2" >>"$SCRUB_SEEN"
exec sleep 30
CHECKER
printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=rate limited" \
    >"$xwork/scratchcase/run/trace.log"
SCRUB_SEEN="$xwork/scrub-seen" TMPDIR="$xwork/tmp" \
    python3 -I "$xwork/scratchcase/scripts/drivers/lib/cell_evidence.py" \
    extract-lines errors "$xwork/scratchcase/run/trace.log" >/dev/null 2>&1 &
writer_pid=$!
i=0
while [ ! -s "$xwork/scrub-seen" ] && [ "$i" -lt 100 ]; do
    sleep 0.1
    i=$((i + 1))
done
kill -9 "$writer_pid" 2>/dev/null
wait "$writer_pid" 2>/dev/null
read -r checker_pid scratch_seen <"$xwork/scrub-seen" 2>/dev/null
[ -n "${checker_pid:-}" ] && kill -9 "$checker_pid" 2>/dev/null
check "the checker was reached" "yes" "$([ -n "${scratch_seen:-}" ] && echo yes || echo no)"
check "the scrub scratch lives beside the trace" "yes" \
    "$(case "${scratch_seen:-}" in "$xwork/scratchcase/run/"*) echo yes ;; *) echo no ;; esac)"
check "a writer killed mid-check leaves nothing in the temp root" "" "$(ls -A "$xwork/tmp")"

# The checker can exit, and be reaped, between its timeout firing and the
# group kill, so the kill finds no group. A controlled seam makes that race
# certain: the first bounded wait reaps the stand-in checker, then reports a
# timeout. Finalization must still fail closed (the excerpt omitted), still
# write client_result.json, and still take the checker's verdict path to
# the end (its streams drained) rather than abandon it at the failed kill.
mkdir -p "$xwork/racecase/scripts/drivers/lib" "$xwork/racecase/run" "$xwork/racecase/out"
cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$xwork/racecase/scripts/drivers/lib/"
printf 'exit 0\n' >"$xwork/racecase/scripts/scrub-fixture.sh"
printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=rate limited" \
    >"$xwork/racecase/run/trace.log"
python3 -I - "$xwork/racecase" <<'RACE' >"$xwork/race.log" 2>&1
import importlib.util, subprocess, sys
root = sys.argv[1]
spec = importlib.util.spec_from_file_location("cell_evidence", root + "/scripts/drivers/lib/cell_evidence.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
real = subprocess.Popen.communicate
drained = []
def late(self, input=None, timeout=None):
    if timeout is not None:
        self.wait()
        raise subprocess.TimeoutExpired(self.args, timeout)
    drained.append(self.pid)
    return real(self, input, timeout)
subprocess.Popen.communicate = late
mod.finalize(["--dir", root + "/out", "--trace", root + "/run/trace.log", "--exit", "0"])
print("drained=%d" % len(drained))
RACE
check "a checker gone before its group kill does not crash finalization" "0" "$?"
check "a checker gone before its group kill still lands client_result.json" "yes" \
    "$([ -f "$xwork/racecase/out/client_result.json" ] && echo yes || echo no)"
check "a checker gone before its group kill is still drained" "drained=1" \
    "$(grep -o 'drained=[0-9]*' "$xwork/race.log")"
check "a checker gone before its group kill fails closed" "$X_OMITTED" \
    "$(python3 -c 'import json,sys; print(json.loads(open(sys.argv[1]).readline())["excerpt"])' \
        "$xwork/racecase/out/upstream_errors.jsonl" 2>/dev/null)"

# A terminating signal can arrive after the checker is started but before
# the writer has recorded its group. The writer must still take the group
# down on its way out, and the checker must not start with those signals
# blocked. A seam delivers SIGTERM to the writer inside that window, once
# the stand-in checker has exec'd into sleep and the seam has read that
# process's blocked-signal mask (bash's own mask is not a fair reading: it
# blocks signals transiently around the commands it runs).
mkdir -p "$xwork/sigcase/scripts/drivers/lib" "$xwork/sigcase/run" "$xwork/sigcase/out"
cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$xwork/sigcase/scripts/drivers/lib/"
cat >"$xwork/sigcase/scripts/scrub-fixture.sh" <<'CHECKER'
exec sleep 30
CHECKER
printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=rate limited" \
    >"$xwork/sigcase/run/trace.log"
rc=0
SCRUB_SEEN="$xwork/sig-seen" python3 -I - "$xwork/sigcase" <<'SIGWINDOW' >/dev/null 2>&1 || rc=$?
import importlib.util, os, signal, subprocess, sys, time
root = sys.argv[1]
spec = importlib.util.spec_from_file_location("cell_evidence", root + "/scripts/drivers/lib/cell_evidence.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
real = subprocess.Popen
class SignalledPopen(real):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        blocked = "unknown"
        for _ in range(100):
            try:
                with open("/proc/%d/comm" % self.pid) as fh:
                    if fh.read().strip() == "sleep":
                        with open("/proc/%d/status" % self.pid) as st:
                            blocked = next(l.split()[1] for l in st if l.startswith("SigBlk:"))
                        break
            except OSError:
                pass
            time.sleep(0.1)
        with open(os.environ["SCRUB_SEEN"], "w") as out:
            out.write("%d %s\n" % (self.pid, blocked))
        os.kill(os.getpid(), signal.SIGTERM)
subprocess.Popen = SignalledPopen
for signum in mod.TERMINATING:
    signal.signal(signum, mod._on_terminate)
mod.finalize(["--dir", root + "/out", "--trace", root + "/run/trace.log", "--exit", "0"])
SIGWINDOW
read -r sig_checker sig_blocked <"$xwork/sig-seen" 2>/dev/null
i=0
while [ -n "${sig_checker:-}" ] && kill -0 "$sig_checker" 2>/dev/null && [ "$i" -lt 20 ]; do
    sleep 0.1
    i=$((i + 1))
done
check "a writer signalled before it records the checker exits on the signal" "143" "$rc"
check "the signalled checker was reached" "yes" "$([ -n "${sig_checker:-}" ] && echo yes || echo no)"
check "a writer signalled before it records the checker leaves no checker group" "no" \
    "$([ -n "${sig_checker:-}" ] && kill -0 "$sig_checker" 2>/dev/null && echo yes || echo no)"
if [ -r /proc/self/status ]; then
    check "the checker starts with no signals blocked" "0000000000000000" "${sig_blocked:-}"
else
    echo "PASS: no /proc on this host; the checker's blocked-signal mask is not asserted"
fi
[ -n "${sig_checker:-}" ] && kill -9 "$sig_checker" 2>/dev/null

# The other side of that window: the checker has exited and been reaped,
# but the writer has not yet cleared the group when the signal lands. Its
# pid is free for reuse then, so the handler must not kill by it. The seam
# records group kills instead of sending them.
mkdir -p "$xwork/reapcase/scripts/drivers/lib" "$xwork/reapcase/run" "$xwork/reapcase/out"
cp "$CELL_EVIDENCE" "$REFUSED_REPLIES" "$xwork/reapcase/scripts/drivers/lib/"
printf 'exit 0\n' >"$xwork/reapcase/scripts/scrub-fixture.sh"
printf '%s\n' "2026-08-25T10:00:00.000000Z DEBUG $X_SPAN: $X_S upstream error body provider_kind=\"anthropic\" provider=p status=429 body=rate limited" \
    >"$xwork/reapcase/run/trace.log"
rc=0
python3 -I - "$xwork/reapcase" "$xwork/reap-kills" <<'REAPWINDOW' >/dev/null 2>&1 || rc=$?
import importlib.util, os, signal, subprocess, sys
root, kills = sys.argv[1], sys.argv[2]
spec = importlib.util.spec_from_file_location("cell_evidence", root + "/scripts/drivers/lib/cell_evidence.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
open(kills, "w").close()
def record_killpg(pgid, signum):
    with open(kills, "a") as fh:
        fh.write("%d\n" % pgid)
os.killpg = record_killpg
real = subprocess.Popen.communicate
def reaped_then_signalled(self, input=None, timeout=None):
    result = real(self, input, timeout)
    os.kill(os.getpid(), signal.SIGTERM)
    return result
subprocess.Popen.communicate = reaped_then_signalled
for signum in mod.TERMINATING:
    signal.signal(signum, mod._on_terminate)
mod.finalize(["--dir", root + "/out", "--trace", root + "/run/trace.log", "--exit", "0"])
REAPWINDOW
check "a writer signalled after the checker is reaped exits on the signal" "143" "$rc"
check "a writer signalled after the checker is reaped kills no group by its pid" "0" \
    "$(wc -l <"$xwork/reap-kills" 2>/dev/null | tr -d ' ')"

fidelity_row_count() {
    local label="$1" expected="$2" line="$3"
    printf '%s\n' "$line" >"$xwork/trace.log"
    check "fidelity row: $label" "$expected" \
        "$(python3 -I "$CELL_EVIDENCE" extract-lines fidelity "$xwork/trace.log" | wc -l | tr -d ' ')"
}
X_F='routectl_cli::handlers::status::field_verdict_log:'
fidelity_row_count "the anchored snapshot line is kept" "1" \
    "2026-08-25T10:00:01.000000Z  INFO request{method=GET path=/status/health}: $(styled_target routectl_cli::handlers::status::field_verdict_log) envelope field verdict snapshot rc_parser_unlocalized_total=0"
fidelity_row_count "a body quoting the snapshot line raw is not kept" "0" \
    "2026-08-25T10:00:00.000000Z TRACE $X_SPAN: $X_S ingress request body ingress=\"openai\" body=say $X_F envelope field verdict snapshot rc_parser_unlocalized_total=0 ... [truncated at 64 bytes] redact_prompts_enabled=false"
rm -rf "$xwork"

# The extractor's spellings are replicas of the emitters'; weld them where
# the crates tree exists. A positive control first: each needle must be
# readable out of the extractor, or the weld compares nothing.
LOG_SAFE_SRC="$HERE/../crates/routectl-core/src/log_safe.rs"
FIDELITY_SRC="$HERE/../crates/routectl-cli/src/handlers/status/field_verdict_log.rs"
if [ -f "$LOG_SAFE_SRC" ] && [ -f "$FIDELITY_SRC" ]; then
    for pair in 'INGRESS_MESSAGE:"ingress request body"' 'ERROR_MESSAGE:"upstream error body"'; do
        name="${pair%%:*}"
        spelled="$(sed -n "s/^$name = \"\(.*\) \"$/\"\1\"/p" "$CELL_EVIDENCE")"
        check "the extractor's $name is the emitter's message" "${pair#*:}" "$spelled"
        check "log_safe.rs emits $spelled" "yes" "$(grep -qF -- "$spelled" "$LOG_SAFE_SRC" && echo yes || echo no)"
    done
    fid="$(sed -n 's/^FIDELITY_MESSAGE = \(".*"\)$/\1/p' "$CELL_EVIDENCE")"
    check "the extractor's fidelity message is the emitter's constant" "yes" \
        "$([ -n "$fid" ] && grep -qF "FIDELITY_SNAPSHOT_MESSAGE: &str = $fid;" "$FIDELITY_SRC" && echo yes || echo no)"
    check "the fidelity target names the emitting module" "yes" \
        "$(grep -qF 'FIDELITY_TARGET = "routectl_cli::handlers::status::field_verdict_log"' "$CELL_EVIDENCE" && echo yes || echo no)"
    check "the ingress body trace records its dialect as the first field" "yes" \
        "$(grep -A3 'tracing::trace!(' "$LOG_SAFE_SRC" | grep -B1 -A1 '^        ingress,$' | grep -F 'body = %truncated' >/dev/null && echo yes || echo no)"
else
    echo "PASS: no crates tree in this checkout; the extractor weld is not asserted"
fi

# The request-row count's spellings: the `request finished` line's target
# (its emitting module's path), message, the `operation=` field that
# follows the request id, and the one operation token /status/usage leaves
# out of its totals.
FINISHED_SRC="$HERE/../crates/routectl-cli/src/handlers/request_finished_log.rs"
HANDLERS_MOD="$HERE/../crates/routectl-cli/src/handlers/mod.rs"
RECORD_SRC="$HERE/../crates/routectl-usage/src/record.rs"
USAGE_QUERY_SRC="$HERE/../crates/routectl-usage/src/query/mod.rs"
evidence_const() {
    sed -n "s/^$1 = \(\".*\"\)\$/\1/p" "$CELL_EVIDENCE"
}
if [ -f "$FINISHED_SRC" ] && [ -f "$RECORD_SRC" ]; then
    target="$(evidence_const REQUEST_FINISHED_TARGET)"
    message="$(evidence_const REQUEST_FINISHED_MESSAGE)"
    uncounted="$(evidence_const UNCOUNTED_OPERATION)"
    check "the extractor names the request_finished_log module" '"routectl_cli::handlers::request_finished_log"' "$target"
    check "that module is handlers/request_finished_log.rs" "yes" \
        "$(grep -qx 'mod request_finished_log;' "$HANDLERS_MOD" && echo yes || echo no)"
    check "the extractor's message is the emitter's constant" "yes" \
        "$([ -n "$message" ] && grep -qF "pub const REQUEST_FINISHED: &str = $message;" "$FINISHED_SRC" && echo yes || echo no)"
    check "the line's first two fields are request_id then operation" "yes" \
        "$(grep -A2 'tracing::info!(' "$FINISHED_SRC" | sed -n 2,3p | tr -d ' ' | tr '\n' '|' |
            grep -xF 'request_id=?quoted(Some(&record.request_id)),|operation=%record.operation.as_str(),|' >/dev/null && echo yes || echo no)"
    check "the extractor's uncounted operation is the CountTokens token" "yes" \
        "$([ -n "$uncounted" ] && grep -qF "Self::CountTokens => $uncounted," "$RECORD_SRC" && echo yes || echo no)"
    check "the usage totals leave out that operation and no other" "yes" \
        "$(grep -A2 'macro_rules! count_tokens_operation' "$USAGE_QUERY_SRC" | grep -xF "        $uncounted" >/dev/null && echo yes || echo no)"
else
    echo "PASS: no crates tree in this checkout; the request-row weld is not asserted"
fi

# --- Case 18: the driven client holds no upstream credential -----------
# The daemon resolves the lane's real credential from its own environment;
# the driven client must not inherit it, nor any provider key the clients
# read natively. Every name below is exported into the runner's
# environment, so the daemon's dump is the positive control (each arrived)
# and the driver's dump must hold none of them. The names are the
# runner's own convention plus what claude, codex, pi and hermes read
# from the environment, and one name bash cannot represent as a variable
# (a `-` in it), which only an exec-time `env -u` can remove.
STRIPPED_NAMES=(
    ROUTECTL_DRIVER_ANTHROPIC_API_KEY ROUTECTL_DRIVER_OPENAI_API_KEY
    ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID ROUTECTL_DRIVER_GEMINI_API_KEY
    ROUTECTL_DRIVER_BEDROCK_API_KEY ROUTECTL_DRIVER_OLLAMA_API_KEY
    ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT
    AWS_BEARER_TOKEN_BEDROCK AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY
    AWS_SESSION_TOKEN AWS_PROFILE AWS_CONFIG_FILE AWS_SHARED_CREDENTIALS_FILE
    AWS_WEB_IDENTITY_TOKEN_FILE AWS_CONTAINER_CREDENTIALS_FULL_URI
    AWS_DEFAULT_PROFILE AWS_REGION AWS_DEFAULT_REGION AWS_ROLE_ARN
    OPENAI_API_KEY OLLAMA_API_KEY GEMINI_API_KEY GOOGLE_APPLICATION_CREDENTIALS
    ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_OAUTH_TOKEN ANTHROPIC_TOKEN
    ANTHROPIC_PROFILE ANTHROPIC_FOUNDRY_API_KEY CLAUDE_CODE_OAUTH_TOKEN
    CLAUDE_CODE_OAUTH_REFRESH_TOKEN CLAUDE_CODE_CLIENT_KEY CODEX_API_KEY
    CODEX_ACCESS_TOKEN OPENROUTER_API_KEY AZURE_CLIENT_SECRET HF_TOKEN
    ROUTECTL-SELFTEST_API_KEY OPENAI_KEY HERMES_SESSION_KEY ROUTECTL_DRIVER_UPSTREAM_KEYS
)
# Names that must SURVIVE: the local placeholders a driver presents to the
# daemon, and two knobs whose names merely resemble a credential. Without
# these rows a runner that cleared the whole environment would pass.
KEPT_NAMES=(
    ROUTECTL_DRIVER_CLIENT_API_KEY ROUTECTL_DRIVER_CLIENT_BEARER
    ROUTECTL_DRIVER_THINKING_TOKENS MAX_THINKING_TOKENS
)
work="$(make_work)"
port_s="$(free_port)"
strip_env=()
for name in "${STRIPPED_NAMES[@]}" "${KEPT_NAMES[@]}"; do
    strip_env+=("$name=selftest-value-$name")
done
# The expiry must parse for the managed-login lane to boot at all.
strip_env+=("ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=$SELFTEST_CELL_EXPIRY")
rc=0
env "${strip_env[@]}" \
    STUB_ENV_DUMP="$work/daemon.env" PROBE_ENV_DUMP="$work/driver.env" \
    ROUTECTL_DRIVER_PORT_MIN="$port_s" ROUTECTL_DRIVER_PORT_MAX="$port_s" \
    bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane anthropic-api --case driver-selftest-18" \
    _ "$work" || rc=$?
check "a run with upstream credentials in its environment exits 0" "0" "$rc"
env_names() {
    tr '\0' '\n' <"$1" | sed -n 's/^\([^=]*\)=.*/\1/p' | sort -u
}
if [ -s "$work/daemon.env" ] && [ -s "$work/driver.env" ]; then
    daemon_names="$(env_names "$work/daemon.env")"
    driver_names="$(env_names "$work/driver.env")"
    for name in "${STRIPPED_NAMES[@]}"; do
        check "the daemon env still holds $name" "yes" \
            "$(grep -qxF -- "$name" <<<"$daemon_names" && echo yes || echo no)"
        check "the driven client env does not hold $name" "no" \
            "$(grep -qxF -- "$name" <<<"$driver_names" && echo yes || echo no)"
    done
    for name in "${KEPT_NAMES[@]}"; do
        check "the driven client env keeps $name" "yes" \
            "$(grep -qxF -- "$name" <<<"$driver_names" && echo yes || echo no)"
    done
    # Counted over VALUES, not names: a stripped value copied under some
    # other name would survive every per-name row above.
    check "the only planted values left in the driven client env are the kept ones" \
        "${#KEPT_NAMES[@]}" \
        "$(tr '\0' '\n' <"$work/driver.env" | grep -c 'selftest-value-')"
else
    echo "FAIL: the daemon or the driver env dump is missing (runner log: $work/runner.log)"
    sed -n '1,20p' "$work/runner.log"
    fails=$((fails + 1))
fi
rm -rf "$work"

# --- Case 19: --aws-config reaches the daemon and never the client -------
# The capture-cell wrapper hands the daemon its one-profile AWS config by
# argv. The daemon must hold AWS_CONFIG_FILE at exactly that path and
# AWS_SHARED_CREDENTIALS_FILE at /dev/null (the positive control); the
# driven client must hold no AWS_* name at all, including ones planted in
# the runner's own environment that the old named list did not cover.
AWS_CELL_CONFIG="/nonexistent/routectl-selftest-aws/config"
work="$(make_work)"
port_s="$(free_port)"
rc=0
env AWS_DEFAULT_PROFILE=selftest-planted AWS_REGION=selftest-planted \
    STUB_ENV_DUMP="$work/daemon.env" PROBE_ENV_DUMP="$work/driver.env" \
    ROUTECTL_DRIVER_PORT_MIN="$port_s" ROUTECTL_DRIVER_PORT_MAX="$port_s" \
    bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane anthropic-api --case driver-selftest-18 --aws-config \"\$2\"" \
    _ "$work" "$AWS_CELL_CONFIG" || rc=$?
check "a run given --aws-config exits 0" "0" "$rc"
if [ -s "$work/daemon.env" ] && [ -s "$work/driver.env" ]; then
    check "the daemon env holds AWS_CONFIG_FILE at the given path" "yes" \
        "$(tr '\0' '\n' <"$work/daemon.env" | grep -xF "AWS_CONFIG_FILE=$AWS_CELL_CONFIG" >/dev/null && echo yes || echo no)"
    check "the daemon env points AWS_SHARED_CREDENTIALS_FILE at /dev/null" "yes" \
        "$(tr '\0' '\n' <"$work/daemon.env" | grep -xF "AWS_SHARED_CREDENTIALS_FILE=/dev/null" >/dev/null && echo yes || echo no)"
    check "the driven client env holds no AWS_* name" "0" \
        "$(tr '\0' '\n' <"$work/driver.env" | grep -c '^AWS_' || true)"
    check "the driven client env does not hold the daemon's AWS config path" "0" \
        "$(tr '\0' '\n' <"$work/driver.env" | grep -cF "$AWS_CELL_CONFIG" || true)"
else
    echo "FAIL: the daemon or the driver env dump is missing (runner log: $work/runner.log)"
    sed -n '1,20p' "$work/runner.log"
    fails=$((fails + 1))
fi
rm -rf "$work"

# --- Case 20: every lane's daemon checks every attempt ---------------------
# The runner assigns ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 on the daemon it
# boots, for the base-url and the front-proxy lane alike. A caller's own
# value is planted first: the daemon must still hold 1, which a runner that
# merely inherited the variable would fail.
for lane_case in "anthropic-api base-url" "anthropic-api.front-proxy front-proxy"; do
    read -r wc_lane wc_mode <<<"$lane_case"
    work="$(make_work)"
    if [ "$wc_mode" = front-proxy ]; then
        canned_trace_front_proxy >"$work/canned-trace.log"
        port_s="$(free_port_pair)"
        window=(ROUTECTL_DRIVER_PORT_MIN="$port_s" ROUTECTL_DRIVER_PORT_MAX="$((port_s + 1))")
    else
        port_s="$(free_port)"
        window=(ROUTECTL_DRIVER_PORT_MIN="$port_s" ROUTECTL_DRIVER_PORT_MAX="$port_s")
    fi
    rc=0
    env ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=100 "${window[@]}" \
        STUB_ENV_DUMP="$work/daemon.env" PROBE_ENV_DUMP="$work/driver.env" \
        bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane \"\$2\" --connection-mode \"\$3\" --case driver-selftest-18" \
        _ "$work" "$wc_lane" "$wc_mode" || rc=$?
    check "$wc_lane: a run exits 0" "0" "$rc"
    check "$wc_lane: the daemon env holds ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 over the caller's 100" "yes" \
        "$(tr '\0' '\n' <"$work/daemon.env" 2>/dev/null | grep -xF 'ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1' >/dev/null && echo yes || echo no)"
    check "$wc_lane: the daemon env carries no other ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN" "1" \
        "$(tr '\0' '\n' <"$work/daemon.env" 2>/dev/null | grep -c '^ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=' || true)"
    check "$wc_lane: the driven client env does not hold the daemon's rate" "0" \
        "$(tr '\0' '\n' <"$work/driver.env" 2>/dev/null | grep -cxF 'ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1' || true)"
    rm -rf "$work"
done

# Without --aws-config the daemon gets neither variable from the runner.
work="$(make_work)"
port_s="$(free_port)"
rc=0
env -u AWS_CONFIG_FILE -u AWS_SHARED_CREDENTIALS_FILE \
    STUB_ENV_DUMP="$work/daemon.env" \
    ROUTECTL_DRIVER_PORT_MIN="$port_s" ROUTECTL_DRIVER_PORT_MAX="$port_s" \
    bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane anthropic-api --case driver-selftest-18" \
    _ "$work" || rc=$?
check "a run without --aws-config exits 0" "0" "$rc"
check "without --aws-config the daemon env holds no AWS config variable" "0" \
    "$(tr '\0' '\n' <"$work/daemon.env" 2>/dev/null | grep -cE '^AWS_(CONFIG|SHARED_CREDENTIALS)_FILE=' || true)"
rm -rf "$work"

# A second --aws-config is refused before any daemon boots: the daemon reads
# exactly one AWS config, the one the wrapper vetted.
work="$(make_work)"
rc=0
runner_run "$work" --lane anthropic-api --case driver-selftest-18 \
    --aws-config /nonexistent/a --aws-config /nonexistent/b || rc=$?
check "a repeated --aws-config is a usage error" "2" "$rc"
check "the repeated --aws-config refusal names itself" "yes" \
    "$(grep -qF -- '--aws-config given twice' "$work/runner.log" && echo yes || echo no)"
rm -rf "$work"

# --- Case 21: the managed-login lanes boot on a throwaway login file -----
# The anthropic-api twins name `oauth://anthropic`, so the runner writes a
# one-entry routectl login file into the run's throwaway config root BEFORE
# `serve` starts. The stub daemon reports that file as it finds it at boot,
# which is the boundary the property is about: written after the daemon
# starts, the daemon would boot logged out.
login_get() {
    sed -n "s/^$2=//p" "$1/login.txt" | head -1
}
SELFTEST_CELL_TOKEN_SHA="$(printf '%s' "$SELFTEST_CELL_TOKEN" | sha256sum | cut -d' ' -f1)"

for lane_mode in "anthropic-api base-url" "anthropic-api.front-proxy front-proxy"; do
    set -- $lane_mode
    lane="$1" mode="$2"
    work="$(make_work)"
    [ "$mode" = base-url ] || canned_trace_front_proxy >"$work/canned-trace.log"
    port_l="$(free_port_pair)"
    rc=0
    STUB_LOGIN_REPORT="$work/login.txt" \
        ROUTECTL_DRIVER_PORT_MIN="$port_l" ROUTECTL_DRIVER_PORT_MAX="$((port_l + 1))" \
        runner_run "$work" --lane "$lane" --connection-mode "$mode" \
        --case driver-selftest-18 --keep || rc=$?
    check "$lane: a managed-login run exits 0" "0" "$rc"
    check "$lane: the login file exists when the daemon starts" "yes" "$(login_get "$work" present)"
    check "$lane: the login file is a regular file" "yes" "$(login_get "$work" regular)"
    check "$lane: the login file is owner-only (0600)" "600" "$(login_get "$work" mode)"
    check "$lane: the login file is routectl's schema 1" "1" "$(login_get "$work" schema)"
    check "$lane: the login file holds exactly the anthropic seat" "anthropic" "$(login_get "$work" seats)"
    check "$lane: the seat holds the forwarded token, compared by digest" \
        "$SELFTEST_CELL_TOKEN_SHA" "$(login_get "$work" token_sha)"
    check "$lane: the seat's refresh token is EMPTY" "[]" "$(login_get "$work" refresh_token)"
    check "$lane: the seat's expiry is the forwarded one" "$SELFTEST_CELL_EXPIRY" \
        "$(login_get "$work" expires_at)"
    check "$lane: the record has the fields routectl requires" \
        "access_token,account,expires_at_unix,obtained_at_unix,refresh_token,scopes,token_type" \
        "$(login_get "$work" fields)"
    # --keep keeps the workspace for debugging, never the token.
    kept="$(sed -n 's/^capture_driver: run workspace kept at //p' "$work/runner.log" | head -1)"
    check_ne "$lane: the kept workspace is named" "" "$kept"
    check "$lane: the login file is removed even from a kept workspace" "no" \
        "$([ -n "$kept" ] && [ -e "$kept/daemon-xdg/routectl/credentials.json" ] && echo yes || echo no)"
    check "$lane: the kept workspace still holds the copied config (control)" "yes" \
        "$([ -n "$kept" ] && [ -f "$kept/daemon-xdg/routectl/config.toml" ] && echo yes || echo no)"
    check "$lane: no file of the kept workspace holds the token" "" \
        "$([ -n "$kept" ] && grep -rlF -- "$SELFTEST_CELL_TOKEN" "$kept")"
    check "$lane: the token value appears nowhere in the runner's output" "0" \
        "$(grep -cF -- "$SELFTEST_CELL_TOKEN" "$work/runner.log" || true)"
    # The login file lives in the daemon's config root only: the driven
    # client's own XDG root has none, while the daemon's had one at boot
    # (the present=yes row above is the positive control).
    check "$lane: the driven client's XDG root holds no login file" "no" \
        "$(probe_get "$work" xdg_login_present)"
    check "$lane: the driven client's XDG root is empty" "" "$(probe_get "$work" xdg_entries)"
    rm -rf "$work"
done

# The driven client never sees either value: both are stripped from its
# environment like every other upstream credential, and only the daemon's
# login file holds the token.
work="$(make_work)"
port_l="$(free_port)"
rc=0
STUB_ENV_DUMP="$work/daemon.env" PROBE_ENV_DUMP="$work/driver.env" \
    ROUTECTL_DRIVER_PORT_MIN="$port_l" ROUTECTL_DRIVER_PORT_MAX="$port_l" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-18 || rc=$?
check "a managed-login run with the driver env dumped exits 0" "0" "$rc"
check "the driven client holds no expiry variable" "0" \
    "$(tr '\0' '\n' <"$work/driver.env" 2>/dev/null | grep -c '^ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=' || true)"
check "the driven client holds no anthropic token variable" "0" \
    "$(tr '\0' '\n' <"$work/driver.env" 2>/dev/null | grep -c '^ROUTECTL_DRIVER_ANTHROPIC_API_KEY=' || true)"
check "the dumped driver env is non-empty (control)" "yes" \
    "$([ -s "$work/driver.env" ] && echo yes || echo no)"
rm -rf "$work"

# A missing or malformed expiry, or a missing token, refuses the run by
# name before any daemon boots. Each row runs one value away from the
# accepted run above.
login_refusal() {
    local label="$1" needle="$2"
    shift 2
    local work rc=0
    work="$(make_work)"
    env "$@" bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane anthropic-api --case driver-selftest-18" \
        _ "$work" || rc=$?
    check "$label is refused with exit 2" "2" "$rc"
    check "$label: the refusal names the variable" "yes" \
        "$(grep -qF -- "$needle" "$work/runner.log" && echo yes || echo no)"
    check "$label: no daemon started" "no" "$([ -s "$work/stub.pid" ] && echo yes || echo no)"
    rm -rf "$work"
}
login_refusal "an unset expiry" '$ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT is missing' \
    -u ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT
login_refusal "an empty expiry" '$ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT is missing' \
    ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=
login_refusal "a non-numeric expiry" '$ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT is missing' \
    ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=soon
login_refusal "a zero expiry" '$ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT is missing' \
    ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=0
login_refusal "a thirteen-digit expiry" '$ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT is missing' \
    ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT=4102444800000
login_refusal "an unset token" '$ROUTECTL_DRIVER_ANTHROPIC_API_KEY is unset or empty' \
    -u ROUTECTL_DRIVER_ANTHROPIC_API_KEY

# A lane that does not name the managed login writes no login file and
# needs neither value: the cell login is the managed-login lanes' alone.
work="$(make_work)"
sed 's|^credential = "oauth://anthropic"$|credential = "env://ROUTECTL_DRIVER_ANTHROPIC_API_KEY"|' \
    "$LANE_CONFIG" >"$work/repo/scripts/drivers/config/static-selftest.toml"
port_l="$(free_port)"
rc=0
env -u ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT STUB_LOGIN_REPORT="$work/login.txt" \
    ROUTECTL_DRIVER_PORT_MIN="$port_l" ROUTECTL_DRIVER_PORT_MAX="$port_l" \
    bash -c "$(declare -f runner_run); runner_run \"\$1\" --lane static-selftest --case driver-selftest-18" \
    _ "$work" || rc=$?
check "a static-credential lane runs without an expiry" "0" "$rc"
check "a static-credential lane boots with no login file" "no" "$(login_get "$work" present)"
rm -rf "$work"

# --- Case 22: cleanup finishes whatever fails in it ----------------------
# The usage wait and both evidence writers fail, so cleanup has messages to
# write before and after it stops the daemon, and its stderr takes none of
# them: a full device, a closed descriptor, a pipe nobody reads.
# The daemon is still stopped, the login file still goes and the exit code is
# still the run's, after a signal, a clean run and a failed driver. stderr is
# replaced at the start of cleanup in this case's own copy of the runner,
# located by content, so that nothing before cleanup is changed by it.
break_cleanup_stderr() {
    python3 -I - "$1" "$2" <<'BREAK'
import sys
path, redirect = sys.argv[1:]
text = open(path).read()
anchor = "cleanup() {\n  local rc=$?\n"
if text.count(anchor) != 1:
    sys.exit("cleanup anchor not found exactly once")
open(path, "w").write(text.replace(anchor, anchor + "  exec " + redirect + "\n  sleep 0.2\n"))
BREAK
}
for stderr_case in "full:2>/dev/full" "closed:2>&-" "broken pipe:2> >(exit 0)"; do
    for end in signal:143 clean:0 failed-driver:4; do
        label="cleanup with stderr ${stderr_case%%:*}, ${end%%:*}"
        work="$(make_work)"
        rc=0
        break_cleanup_stderr "$work/repo/scripts/capture_driver.sh" "${stderr_case#*:}" || rc=$?
        check "$label: the anchor was found" "0" "$rc"
        printf 'import sys\nsys.exit(sys.argv[1] in ("settle", "finalize"))\n' >"$work/repo/scripts/drivers/lib/cell_evidence.py"
        printf 'import sys\nsys.exit(1)\n' >"$work/repo/scripts/drivers/lib/kept_trace.py"
        case "$end" in
            signal:*) stop_with=TERM probe_exit="" ;;
            clean:*) stop_with="" probe_exit="" ;;
            *) stop_with="" probe_exit=3 ;;
        esac
        port_c="$(free_port)"
        rc=0
        PROBE_SIGNAL_RUNNER="$stop_with" PROBE_EXIT="$probe_exit" STUB_LOGIN_REPORT="$work/login.txt" RUNNER_BOUND=60 \
        ROUTECTL_DRIVER_PORT_MIN="$port_c" ROUTECTL_DRIVER_PORT_MAX="$port_c" \
            runner_run "$work" --lane anthropic-api --case driver-selftest-18 || rc=$?
        check "$label: the exit code is the run's" "${end#*:}" "$rc"
        check "$label: the login file existed (control)" "yes" "$(login_get "$work" present)"
        check "$label: the workspace and its login file are gone" "" "$(ls -A "$work/runs")"
        check "$label: no daemon is left" "no" "$(alive_pid "$work/stub.pid")"
        [ "$(alive_pid "$work/stub.pid")" = no ] || kill -9 "$(cat "$work/stub.pid")" 2>/dev/null
        rm -rf "$work"
    done
done

# --- Case 23: a run stopped while it lists its environment leaves no copy -
# The listing holds the provider credentials. The `env` first on PATH writes
# it, stops the runner and stays, so the runner ends with the listing on disk;
# the workspace it is in goes with the run, and the temp dir holds nothing. A
# workspace kept by --keep holds neither the listing nor the names read from it.
for keep in "" --keep; do
label="a run stopped while it lists its environment${keep:+, $keep}"
work="$(make_work)"
mkdir "$work/tmp" "$work/shim"
cat >"$work/shim/env" <<'SHIM'
#!/usr/bin/env bash
[ "$1" = -0 ] || exec /usr/bin/env "$@"
/usr/bin/env -0
readlink /proc/self/fd/1 >"$LISTING_PATH_FILE"
grep -czF "$ROUTECTL_DRIVER_ANTHROPIC_API_KEY" "$(readlink /proc/$$/fd/1)" >"$LISTING_PATH_FILE.held"
kill -s TERM "$(ps -o ppid= -p "$PPID" | tr -d ' ')"
sleep 2
SHIM
chmod +x "$work/shim/env"
port_c="$(free_port)"
rc=0
PATH="$work/shim:$PATH" TMPDIR="$work/tmp" LISTING_PATH_FILE="$work/listing" RUNNER_BOUND=60 \
ROUTECTL_DRIVER_PORT_MIN="$port_c" ROUTECTL_DRIVER_PORT_MAX="$port_c" \
    runner_run "$work" --lane anthropic-api --case driver-selftest-18 $keep || rc=$?
check "$label: exits 143" "143" "$rc"
check "$label: the listing was on disk and held the token (control)" "1" "$(cat "$work/listing.held" 2>/dev/null)"
check "$label: the temp dir holds nothing afterwards" "" "$(ls -A "$work/tmp")"
if [ -z "$keep" ]; then
    check "$label: the workspace is gone, the listing with it" "" "$(ls -A "$work/runs")"
else
    check "$label: the workspace is kept (control)" "1" "$(find "$work/runs" -name client-home | wc -l)"
    check "$label: the listing and the names file are gone" "" "$(find "$work/runs" -name 'env-*')"
    check "$label: no kept file holds the token" "" "$(grep -rlF -- "$SELFTEST_CELL_TOKEN" "$work/runs")"
fi
rm -rf "$work"
done

# --- Case 24: a login file that cannot be removed fails a clean run -------
# The driver takes the write permission off the login file's directory. A run
# that would exit 0 exits 1; a failed or stopped run keeps its own code.
for end in clean:1 failed-driver:4 signal:143; do
    label="a login file that stays, ${end%%:*}"
    work="$(make_work)"
    cat >"$work/bin/locking-driver" <<'LOCK'
#!/usr/bin/env bash
chmod 500 "$ROUTECTL_DRIVER_RUN/daemon-xdg/routectl"
exec "$(dirname "$0")/probe-driver"
LOCK
    chmod +x "$work/bin/locking-driver"
    case "$end" in
        signal:*) stop_with=TERM probe_exit="" ;;
        clean:*) stop_with="" probe_exit="" ;;
        *) stop_with="" probe_exit=3 ;;
    esac
    port_c="$(free_port)"
    rc=0
    PROBE_SIGNAL_RUNNER="$stop_with" PROBE_EXIT="$probe_exit" RUNNER_DRIVER="$work/bin/locking-driver" RUNNER_BOUND=60 \
    ROUTECTL_DRIVER_PORT_MIN="$port_c" ROUTECTL_DRIVER_PORT_MAX="$port_c" \
        runner_run "$work" --lane anthropic-api --case driver-selftest-18 || rc=$?
    check "$label: the file could not be removed (control)" "1" \
        "$(find "$work/runs" -name credentials.json | wc -l)"
    check "$label: exits ${end#*:}" "${end#*:}" "$rc"
    chmod -R u+w "$work/runs"
    rm -rf "$work"
done

if [ "$fails" -gt 0 ]; then
    echo "capture_driver self-test: $fails failure(s)"
    exit 1
fi
echo "capture_driver self-test: all assertions passed"
