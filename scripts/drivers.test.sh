#!/usr/bin/env bash
# Self-test for the canonical interaction set and the harness drivers.
# Exits 0 when all assertions pass, non-zero on the first failure.
#
# NO REAL CLIENT AND NO REAL DAEMON. A real run needs a provider
# credential; CI has none and a driven session spends tokens. So every
# end-to-end case runs the REAL runner and the REAL driver against a STUB
# `routectl` (injected through the runner's `ROUTECTL_BIN`) and a STUB
# client (injected through each driver's documented binary override). The
# stub daemon emits a canned trace on the same stderr the runner captures
# from a real daemon, so the driver -> runner -> rig -> landing path is
# exercised whole.
#
# Every case runs inside a throwaway repo carrying copies of the runner,
# the rig, the scrub script, and the whole scripts/drivers tree, exactly as
# the runner's own self-test does: the runner and the case validator both
# resolve their roots from their own location, so a throwaway repo is what
# keeps the real corpus out of the blast radius.
#
# The stub client dumps its argv and the environment it was handed to a
# file OUTSIDE the run workspace, since the runner removes that workspace
# on exit. Asserting the connection mode from inside the client's own
# environment is the only honest place to assert it: that environment is
# what decides which wire shape a real client would emit.
#
# Requires python3 (the case validator and the stub listener), `ss` (the
# runner's port probe), and `script` (the interactive driver's pty).
#
# Run it from anywhere:
#   bash scripts/drivers.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
RUNNER="$HERE/capture_driver.sh"
RIG="$HERE/capture_fixtures.sh"
SCRUB="$HERE/scrub-fixture.sh"
DRIVERS="$HERE/drivers"
CASES="$DRIVERS/cases"
VALIDATOR="$DRIVERS/lib/validate_case.py"
VERIFIER="$DRIVERS/lib/verify_pattern.py"
INGRESS_KINDS="$DRIVERS/lib/ingress_kinds.sh"
CLIENT_VERSION="$DRIVERS/lib/client_version.py"
CLASSIFICATION="$DRIVERS/lib/wire_pattern_classification.tsv"

# shellcheck source=scripts/drivers/lib/structural_shape.sh
. "$DRIVERS/lib/structural_shape.sh"
EMITTER_SRC="$(structural_emitter_source "$ROOT")"

DRIVER_FILES=(
    "$DRIVERS/claude-code.sh"
    "$DRIVERS/claude-code-print.sh"
    "$DRIVERS/external-agent-cli.sh"
    "$DRIVERS/codex.sh"
    "$DRIVERS/hermes-anthropic.sh"
    "$DRIVERS/hermes-responses.sh"
    "$DRIVERS/hermes-chat.sh"
    "$DRIVERS/pi-anthropic.sh"
    "$DRIVERS/pi-responses.sh"
    "$DRIVERS/pi-chat.sh"
)
DRIVER_LIBS=(
    "$DRIVERS/lib/common.sh"
    "$DRIVERS/lib/mcp.sh"
    "$DRIVERS/lib/hermes.sh"
    "$DRIVERS/lib/pi.sh"
    "$DRIVERS/lib/pi-continue-guard.sh"
)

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

fail() {
    echo "FAIL: $1"
    fails=$((fails + 1))
}

# Assert the validator ACCEPTS a case.
accepts() {
    local label="$1" path="$2" out
    if out="$(python3 "$VALIDATOR" --check "$path" 2>&1)"; then
        echo "PASS: $label"
    else
        fail "$label -- validator refused it: $out"
    fi
}

# Assert the validator REFUSES a case, and that its refusal names the
# reason rather than crashing: an unhandled traceback also exits non-zero.
refuses() {
    local label="$1" path="$2" needle="$3" out rc=0
    out="$(python3 "$VALIDATOR" --check "$path" 2>&1)" || rc=$?
    if [ "$rc" = 0 ]; then
        fail "$label -- the validator ACCEPTED it"
    elif ! grep -qF -- "$needle" <<<"$out"; then
        fail "$label -- refused, but the reason did not mention '$needle': $out"
    else
        echo "PASS: $label"
    fi
}

for tool in python3 ss git curl sha256sum script; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "FAIL: $tool not found; this self-test cannot exercise the drivers"
        exit 1
    fi
done

# ---------------------------------------------------------------------
# Part 1: the canonical interaction set, as data
# ---------------------------------------------------------------------

case_files=()
while IFS= read -r path; do
    case_files+=("$path")
done < <(find "$CASES" -maxdepth 1 -name '*.json' | sort)

if [ "${#case_files[@]}" -lt 4 ]; then
    fail "the case set holds only ${#case_files[@]} files; it must cover four wire patterns"
else
    echo "PASS: the case set holds ${#case_files[@]} case files"
fi

# Every committed case conforms to the documented schema. This is the
# positive control the rejection assertions below need: without it a
# validator that refused EVERYTHING would read as a clean sweep.
for path in "${case_files[@]}"; do
    accepts "$(basename "$path") conforms to the schema" "$path"
done

# Ids are unique. Two cases sharing an id would key on one landing
# directory and the second capture would silently replace the first.
id_count="${#case_files[@]}"
uniq_count="$(
    for path in "${case_files[@]}"; do
        python3 "$VALIDATOR" --field case_id "$path"
    done | sort -u | wc -l
)"
check "every case id is unique" "$id_count" "$uniq_count"

# Ids are path-safe and neutral BY CHARSET, asserted on the committed set
# rather than only inside the validator: the id names a directory under the
# corpus root and is scanned by the scrub gate as part of meta.json.
for path in "${case_files[@]}"; do
    id="$(python3 "$VALIDATOR" --field case_id "$path")"
    if grep -qE '^[a-z0-9]+(-[a-z0-9]+)*$' <<<"$id"; then
        echo "PASS: case id '$id' is path-safe and neutral"
    else
        fail "case id '$id' is outside the documented charset"
    fi
    check "case id '$id' matches its filename stem" "$(basename "$path" .json)" "$id"
done

# The set covers the PATTERNS the corpus exists to pin. A set missing one
# is a corpus that cannot detect drift in that shape at all.
patterns="$(
    for path in "${case_files[@]}"; do
        python3 "$VALIDATOR" --field wire_pattern "$path"
    done | sort -u
)"
for pattern in tool-use-multiturn cache-breakpoints thinking large-context mcp-tools effort model-switch; do
    if grep -qx "$pattern" <<<"$patterns"; then
        echo "PASS: the set covers the $pattern wire pattern"
    else
        fail "no case covers the $pattern wire pattern"
    fi
done

# A case names no model: which model serves a pattern is the lane config's
# business, and a model id in a case file would make the set a snapshot of
# a model list instead of of a wire shape.
if grep -rlE 'claude-[a-z]+-[0-9]|gpt-[0-9]|gemini-[0-9]' "$CASES" >/dev/null 2>&1; then
    fail "a case file names a specific model"
else
    echo "PASS: no case file names a specific model"
fi

# A case embeds no harness invocation: that is a driver's job, and a case
# that named a binary could only ever be replayed through one client. The
# pattern is the SHAPE of an invocation -- a field that would carry a
# command line -- rather than a list of client names: an enumeration here
# would have to hold every harness's name in tracked content, which is the
# thing the one-file-per-harness layout exists to avoid.
invocation_re='"(harness|client|binary|bin|command|cmd|argv|exec|flags?|args)"[[:space:]]*:'
if grep -qE "$invocation_re" "$CASES"/*.json; then
    fail "a case file carries a harness invocation field"
else
    echo "PASS: no case file embeds a harness invocation"
fi

# --- The front-proxy twin is welded to its base case --------------------
# The cross-mode comparison needs the SAME interaction captured in both
# connection modes, so `plain-turn-01-fp` is a full copy of
# `plain-turn-01`: a symlink would break the filename-stem weld on
# `case_id`, and suffixing at the runner would split the case identity
# between the run record and `meta.json`. The cost of a copy is drift, and
# a drifted twin turns a mode comparison into an unattributable diff --
# the difference could be the mode or could be the case. Welded here, as a
# test rather than a mechanism, so a divergence in `turns`, `knobs` or
# `wire_pattern` is a failure instead of a silently wrong comparison.
BASE_PAIR="$CASES/plain-turn-01.json"
TWIN_PAIR="$CASES/plain-turn-01-fp.json"

# Only the three identity/prose fields may differ; everything else is
# compared as PARSED JSON, so key order and whitespace cannot mask a
# difference and cannot manufacture one either.
twin_matches_base() {
    if python3 - "$1" "$2" <<'PY'
import json, sys

IDENTITY = ("case_id", "title", "notes")


def interaction(path):
    with open(path, encoding="utf-8") as handle:
        case = json.load(handle)
    return {key: value for key, value in case.items() if key not in IDENTITY}


sys.exit(0 if interaction(sys.argv[1]) == interaction(sys.argv[2]) else 1)
PY
    then
        printf 'yes\n'
    else
        printf 'no\n'
    fi
}

check "the front-proxy twin carries the base case's interaction" "yes" \
    "$(twin_matches_base "$BASE_PAIR" "$TWIN_PAIR")"
check_ne "the twin's case_id differs from the base's" \
    "$(python3 "$VALIDATOR" --field case_id "$BASE_PAIR")" \
    "$(python3 "$VALIDATOR" --field case_id "$TWIN_PAIR")"

# PAIRED CONTROL: the same comparison against a twin whose knob was
# flipped MUST report a difference. Without it the weld above is
# satisfiable by a comparison that always agrees -- a field filter that
# drops everything, or an exit status nobody reads.
twin_mut="$(mktemp -d)"
drifted="$twin_mut/plain-turn-01-fp.json"
python3 - "$TWIN_PAIR" "$drifted" <<'PY'
import json, sys

with open(sys.argv[1], encoding="utf-8") as handle:
    case = json.load(handle)
case["knobs"]["thinking"] = not case["knobs"]["thinking"]
with open(sys.argv[2], "w", encoding="utf-8") as handle:
    json.dump(case, handle)
PY
check_ne "the mutation actually altered the twin" \
    "$(sha256sum <"$TWIN_PAIR" | cut -d' ' -f1)" \
    "$(sha256sum <"$drifted" | cut -d' ' -f1)"
check "the weld reports a difference when a twin knob drifts" "no" \
    "$(twin_matches_base "$BASE_PAIR" "$drifted")"
rm -rf "$twin_mut"

# --- The rejection half, each paired against the accepted original ------
# A malformed case that reached a driver would be caught only after a
# daemon was booted and a client was mid-session.
mut="$(mktemp -d)"
BASE_CASE="$CASES/tools-multiturn-01.json"

# The rejections are asserted against MUTATIONS of a case the validator
# just accepted, so a refusal can only be attributed to the mutation.
#
# The copy's `case_id` is rewritten to its own filename stem BEFORE the
# mutation is applied. Otherwise every mutation would trip the stem rule
# first and each assertion would pass for the wrong reason -- a mutation
# that changes the id still wins, since it runs after.
mutate() {
    local name="$1" expr="$2"
    local dest="$mut/$name.json"
    python3 - "$BASE_CASE" "$dest" "$expr" "$name" <<'PY'
import json, sys
with open(sys.argv[1]) as fh:
    case = json.load(fh)
case["case_id"] = sys.argv[4]
exec(sys.argv[3], {"case": case})
with open(sys.argv[2], "w") as fh:
    json.dump(case, fh)
PY
    printf '%s\n' "$dest"
}

# The id charset. A `../` or a `/` in an id escapes the lane directory the
# rig confined the landing to, and the rig's own guard runs on OUT alone.
#
# The needle is the CHARSET message's own wording, not the field name: the
# stem rule below also names `case_id`, so a laxer needle let all five of
# these pass on the stem check alone -- confirmed by deleting the charset
# check, which left them green.
charset_needle="names the landing directory"
refuses "an id with a traversal segment is refused" \
    "$(mutate 'traversal' 'case["case_id"] = "../escaped"')" "$charset_needle"
refuses "an id with a path separator is refused" \
    "$(mutate 'separator' 'case["case_id"] = "lane/case"')" "$charset_needle"

# These two are named so the file's own STEM is the offending id, which
# leaves the charset rule as the only rule that can refuse them.
refuses "an id with an uppercase character is refused" \
    "$(mutate 'Tools-Multiturn-01' 'pass')" "$charset_needle"
refuses "an id with an underscore is refused" \
    "$(mutate 'tools_multiturn_01' 'pass')" "$charset_needle"
refuses "an id that does not match its filename stem is refused" \
    "$(mutate 'mismatched' 'case["case_id"] = "some-other-id"')" "filename stem"

# The schema.
refuses "a case missing a required key is refused" \
    "$(mutate 'no-knobs' 'del case["knobs"]')" "missing keys"
refuses "a case carrying an unknown key is refused" \
    "$(mutate 'extra-key' 'case["harness"] = "some-cli"')" "unknown keys"
# A case still carrying the retired `lane` key must fail LOUDLY rather than
# be tolerated: the lane now comes from the runner's `--lane` alone, so a
# case that still names one would silently disagree with the run it drives.
refuses "a case still carrying a lane key is refused" \
    "$(mutate 'stale-lane' 'case["lane"] = "anthropic-api"')" "unknown keys"
refuses "a case on an unknown schema version is refused" \
    "$(mutate 'wrong-version' 'case["schema_version"] = 2')" "schema_version"
refuses "a case with an unknown wire pattern is refused" \
    "$(mutate 'unknown-pattern' 'case["wire_pattern"] = "freeform"')" "wire_pattern"
refuses "a case with an empty turn list is refused" \
    "$(mutate 'no-turns' 'case["turns"] = []')" "turns"
refuses "a turn carrying a key other than prompt is refused" \
    "$(mutate 'extra-turn-key' 'case["turns"][0]["role"] = "user"')" "prompt"
refuses "an empty prompt is refused" \
    "$(mutate 'empty-prompt' 'case["turns"][0]["prompt"] = "  "')" "empty"
refuses "a prompt carrying a newline is refused" \
    "$(mutate 'multiline-prompt' 'case["turns"][0]["prompt"] = "one\ntwo"')" "single-line"
refuses "an unknown knob is refused" \
    "$(mutate 'unknown-knob' 'case["knobs"]["stream"] = True')" "unknown knobs"
refuses "a missing knob is refused" \
    "$(mutate 'missing-knob' 'del case["knobs"]["thinking"]')" "missing knobs"
refuses "a non-boolean capability knob is refused" \
    "$(mutate 'stringy-knob' 'case["knobs"]["tools"] = "yes"')" "boolean"
refuses "a boolean where padding bytes belong is refused" \
    "$(mutate 'boolean-padding' 'case["knobs"]["context_padding_bytes"] = True')" "integer"
refuses "negative padding is refused" \
    "$(mutate 'negative-padding' 'case["knobs"]["context_padding_bytes"] = -1')" "negative"
refuses "padding past the cap is refused" \
    "$(mutate 'huge-padding' 'case["knobs"]["context_padding_bytes"] = 1 << 30')" "cap"

# The two knobs every case must carry even when it does not use them, so a
# case written before they existed fails here, by name, rather than reading
# as "no effort, no switch" by omission.
refuses "a case missing the effort knob is refused by name" \
    "$(mutate 'no-effort' 'del case["knobs"]["effort"]')" "missing knobs: effort"
refuses "a case missing the switch_model knob is refused by name" \
    "$(mutate 'no-switch-model' 'del case["knobs"]["switch_model"]')" "missing knobs: switch_model"
accepts "an effort level from the product's vocabulary is accepted" \
    "$(mutate 'effort-low' 'case["knobs"]["effort"] = "low"')"
refuses "an effort level outside the vocabulary is refused" \
    "$(mutate 'effort-turbo' 'case["knobs"]["effort"] = "turbo"')" "knobs.effort"
refuses "a numeric effort is refused" \
    "$(mutate 'effort-number' 'case["knobs"]["effort"] = 1')" "knobs.effort"
refuses "a boolean effort is refused" \
    "$(mutate 'effort-bool' 'case["knobs"]["effort"] = True')" "knobs.effort"
refuses "a list effort is refused, not crashed on" \
    "$(mutate 'effort-list' 'case["knobs"]["effort"] = ["low"]')" "knobs.effort"
refuses "a non-boolean switch_model is refused" \
    "$(mutate 'switch-yes' 'case["knobs"]["switch_model"] = "yes"')" "knobs.switch_model must be a boolean"

# Drivers read knobs through --field, so a null has to print as an empty
# line; Python's own rendering, "None", would read as a set level. The
# byte dump makes the newline part of the assertion: $(...) strips it.
field_bytes() {
    python3 "$VALIDATOR" --field "$1" "$2" | od -An -c | tr -s ' ' | sed 's/^ //;s/ $//'
}
check "--field effort prints an empty line for a null effort" '\n' \
    "$(field_bytes effort "$(mutate 'effort-null' 'pass')")"
check "--field effort prints the level for a set effort" 'l o w \n' \
    "$(field_bytes effort "$(mutate 'effort-low' 'case["knobs"]["effort"] = "low"')")"

# --- The effort vocabulary is welded to the product's -------------------
# validate_case.py keeps a local copy of VALID_EFFORT_TOKENS so a rig run
# needs no Rust build. The weld reads the crate's declaration line as TEXT
# and compares the parsed token list with the Python set. It fails loudly
# on a missing or reshaped line: a parse that quietly found nothing would
# make the comparison vacuous.
EFFORT_RS="$ROOT/crates/routectl-providers/src/effort.rs"

# Prints "match", or a reason; exits non-zero on anything but a match.
effort_weld() {
    python3 -B - "$1" "$DRIVERS/lib" <<'PY'
import re, sys

sys.path.insert(0, sys.argv[2])
import validate_case

DECL = re.compile(r'^pub const VALID_EFFORT_TOKENS: \[&str; (\d+)\] = \[([^\]]*)\];$')
with open(sys.argv[1], encoding="utf-8") as handle:
    hits = [DECL.match(line.strip()) for line in handle if "VALID_EFFORT_TOKENS:" in line]
hits = [hit for hit in hits if hit]
if len(hits) != 1:
    print(f"expected one VALID_EFFORT_TOKENS declaration line, found {len(hits)}")
    sys.exit(2)
declared, body = int(hits[0].group(1)), hits[0].group(2)
tokens = re.findall(r'"([^"]*)"', body)
if len(tokens) != declared:
    print(f"parsed {len(tokens)} tokens from an array declared with {declared}")
    sys.exit(2)
if set(tokens) != set(validate_case.EFFORT_TOKENS):
    print(f"crate {sorted(tokens)} != validator {sorted(validate_case.EFFORT_TOKENS)}")
    sys.exit(1)
print("match")
PY
}

check "the validator's effort tokens equal the crate's VALID_EFFORT_TOKENS" "match" \
    "$(effort_weld "$EFFORT_RS" 2>&1)"

# PAIRED CONTROLS on planted copies of the crate file: a copy with the
# declaration line removed must refuse (never a silent empty match), and a
# copy with one token changed must report the drift.
weld_mut="$(mktemp -d)"
grep -v 'pub const VALID_EFFORT_TOKENS' "$EFFORT_RS" >"$weld_mut/no-decl.rs"
sed 's/"xhigh"/"extra"/' "$EFFORT_RS" >"$weld_mut/drifted.rs"
check_ne "the drift copy actually changed the declaration" \
    "$(grep 'pub const VALID_EFFORT_TOKENS' "$EFFORT_RS")" \
    "$(grep 'pub const VALID_EFFORT_TOKENS' "$weld_mut/drifted.rs")"
weld_rc=0
weld_out="$(effort_weld "$weld_mut/no-decl.rs" 2>&1)" || weld_rc=$?
check "the weld fails loudly when the declaration line is absent" \
    "2: expected one VALID_EFFORT_TOKENS declaration line, found 0" "$weld_rc: $weld_out"
weld_rc=0
weld_out="$(effort_weld "$weld_mut/drifted.rs" 2>&1)" || weld_rc=$?
check "the weld reports a drifted crate vocabulary" "1" "$weld_rc"
rm -rf "$weld_mut"

# Malformed JSON, and a non-object document.
printf '{"schema_version": 1,\n' >"$mut/broken.json"
refuses "a case that is not valid JSON is refused" "$mut/broken.json" "not valid JSON"
printf '[]\n' >"$mut/array.json"
refuses "a case that is not a JSON object is refused" "$mut/array.json" "JSON object"
refuses "a missing case file is refused" "$mut/absent.json" "unreadable"

# The paired positive control for every mutation above: the SAME machinery
# that produced them, applied as a no-op, still yields an accepted case.
accepts "an unmutated copy of the base case is still accepted" \
    "$(mutate 'tools-multiturn-01' 'pass')"

rm -rf "$mut"

# ---------------------------------------------------------------------
# Part 1b: the wire-pattern predicate
# ---------------------------------------------------------------------
# `meta.wire_pattern` is a recorded CLAIM; this is the code that decides
# whether the captured bytes back it. Every leg below runs the predicate
# against a staged fixture directory built here, so a refusal can only be
# attributed to the one clause the leg flips -- a fixture-reading assertion
# alone cannot distinguish a real check from one that passes on any input.

pat="$(mktemp -d)"

# Assert the verifier ACCEPTS a staged fixture as exhibiting a pattern.
exhibits() {
    local label="$1" dir="$2" pattern="$3" out
    if out="$(python3 "$VERIFIER" "$dir" "$pattern" 2>&1)"; then
        echo "PASS: $label"
    else
        fail "$label -- the verifier refused it: $out"
    fi
}

# Assert the verifier REFUSES, and that its reason names the clause rather
# than crashing: an unhandled traceback also exits non-zero.
denies() {
    local label="$1" dir="$2" pattern="$3" needle="$4" out rc=0
    out="$(python3 "$VERIFIER" "$dir" "$pattern" 2>&1)" || rc=$?
    if [ "$rc" = 0 ]; then
        fail "$label -- the verifier ACCEPTED it"
    elif ! grep -qF -- "$needle" <<<"$out"; then
        fail "$label -- refused, but the reason did not mention '$needle': $out"
    else
        echo "PASS: $label"
    fi
}

# One ingress structural summary line in the real field order, with the
# three predicate fields supplied by the caller. A `-` thinking argument
# OMITS the token, which is a distinct input from an empty value.
s_line() {
    local direction="$1" tools_len="$2" thinking="$3" cache="$4" thinking_token=""
    [ "$thinking" = "-" ] || thinking_token="thinking_shape=$thinking "
    printf 'structural summary direction="%s" kind="ingress" id="anthropic" ' "$direction"
    printf 'model=claude-sonnet-4-5 max_tokens=32000 %s' "$thinking_token"
    printf 'output_config_effort= tool_choice_shape= cache_control_count=%s ' "$cache"
    printf 'messages_len=1 tools_len=%s anthropic_beta= provider_extras_keys= stream=true\n' "$tools_len"
}

# Stage a fixture directory holding a structural file and/or an ingress
# body. An empty argument leaves that file ABSENT, which is the input the
# fail-closed legs need.
stage() {
    local name="$1" structural="$2" body="$3"
    local dir="$pat/$name"
    mkdir -p "$dir"
    [ -n "$structural" ] && printf '%s' "$structural" >"$dir/structural.txt"
    [ -n "$body" ] && printf '%s' "$body" >"$dir/ingress_request.json"
    printf '%s\n' "$dir"
}

# --- canned structural lines are welded to the emitter ------------------
# Every self-test's canned structural line is checked by
# structural_shape.sh against a shape it derives from the emitter's own
# field list. The derivation is a reading of Rust source, so it is welded
# here to what the emitter really wrote: every line of every committed
# driver capture must have exactly the derived shape.
if [ -n "$EMITTER_SRC" ]; then
    emitter_shape="$(emitter_structural_shape "$EMITTER_SRC")"
    check "the emitter field list parses to a shape with no unread field" "0" \
        "$(printf '%s\n' "$emitter_shape" | grep -c 'UNPARSED:')"
    captured_lines=0
    captured_mismatches=0
    for captured in "$ROOT"/crates/routectl-cli/tests/fixtures/driver/*/*/structural.txt; do
        [ -f "$captured" ] || continue
        while IFS= read -r line; do
            captured_lines=$((captured_lines + 1))
            if [ "$(structural_line_shape "$line")" != "$emitter_shape" ]; then
                captured_mismatches=$((captured_mismatches + 1))
                echo "  shape mismatch in $captured: $(structural_line_shape "$line")"
            fi
        done <"$captured"
    done
    check "the committed corpus carries structural lines to weld against" "1" \
        "$([ "$captured_lines" -gt 0 ] && echo 1 || echo 0)"
    check "every committed capture's structural line has the derived shape" "0" \
        "$captured_mismatches"
    unset emitter_shape captured captured_lines captured_mismatches line
else
    echo "PASS: no crates tree in this checkout; the structural-shape weld is not asserted"
fi

# The drift check must refuse what it exists to catch. Each row is one way
# a hand-written replica has drifted or could: a quoted empty value the
# emitter never writes, a bare dialect token, a dropped field, a renamed
# one, and fields out of order. The accept row is s_line itself, which is
# also a replica and so is held to the same check.
assert_structural_replica "s_line is a faithful baseline replica" \
    "$(s_line ingress 0 disabled 0)" baseline "$VERIFIER" "$EMITTER_SRC" ||
    fails=$((fails + 1))
if [ -n "$EMITTER_SRC" ]; then
    while IFS='|' read -r drift_label drift_sed; do
        if structural_line_drift "$(s_line ingress 0 disabled 0 | sed "$drift_sed")" \
            - "$VERIFIER" "$EMITTER_SRC" >/dev/null; then
            fail "the drift check accepted a replica with $drift_label"
        else
            echo "PASS: the drift check refuses a replica with $drift_label"
        fi
    done <<'ROWS'
a quoted empty value|s/output_config_effort= /output_config_effort="" /
an unquoted dialect id|s/id="anthropic"/id=anthropic/
a dropped field|s/messages_len=1 //
a renamed field|s/tools_len=/tool_count=/
two fields swapped|s/max_tokens=32000 thinking_shape=disabled/thinking_shape=disabled max_tokens=32000/
ROWS
    unset drift_label drift_sed
fi
# A line faithful in shape but not exhibiting its claim is refused too.
if structural_line_drift "$(s_line ingress 16 disabled 0)" baseline \
    "$VERIFIER" "$EMITTER_SRC" >/dev/null; then
    fail "the drift check accepted a replica that contradicts its claimed pattern"
else
    echo "PASS: the drift check refuses a replica that contradicts its claimed pattern"
fi

# --- baseline: accept legs, then one leg per clause ---------------------

exhibits "baseline accepts an explicitly disabled thinking shape" \
    "$(stage baseline-disabled "$(s_line ingress 0 disabled 0)" "")" baseline
exhibits "baseline accepts an absent thinking shape" \
    "$(stage baseline-absent "$(s_line ingress 0 - 0)" "")" baseline
denies "baseline refuses a line carrying tools" \
    "$(stage baseline-tools "$(s_line ingress 16 disabled 0)" "")" baseline "tools_len"
denies "baseline refuses an enabled thinking shape" \
    "$(stage baseline-thinking "$(s_line ingress 0 enabled:31999 0)" "")" baseline "thinking_shape"
denies "baseline refuses cache breakpoints" \
    "$(stage baseline-cache "$(s_line ingress 0 disabled 3)" "")" baseline "cache_control_count"

# An absent count token is not a zero: a summary the emitter did not write
# describes no observed shape, and reading it as zero would let a truncated
# capture satisfy the pattern with the easiest possible line.
absent_count="$(s_line ingress 0 disabled 0 | sed 's/cache_control_count=0 //')"
denies "baseline refuses a line with no cache_control_count token" \
    "$(stage baseline-no-count "$absent_count" "")" baseline "absent"

# --- baseline is ANTHROPIC-ONLY, scoped off the line's own id -----------
# A non-Anthropic client's floor request carries tools its runtime requires
# rather than tools a case permitted, so `tools_len == 0` describes a
# request that client cannot send. The scope is a NAMED refusal rather than
# a per-dialect tool-count floor: a floor keyed on a measured client tool
# count would pin that client's version into the predicate and lie at its
# next release. The accept legs above are the paired positive control --
# without them a predicate refusing every dialect would read as this scope.

for dialect in openai openai-responses; do
    other_dialect="$(s_line ingress 0 disabled 0 | \
        sed "s/id=\"anthropic\"/id=\"$dialect\"/")"
    denies "baseline refuses the $dialect ingress dialect by name" \
        "$(stage "baseline-$dialect" "$other_dialect" "")" baseline "$dialect"
    denies "the $dialect refusal names the Anthropic-only scope" \
        "$pat/baseline-$dialect" baseline "Anthropic-only"
    # Every other baseline clause is satisfied on that line, so a reason
    # blaming the tool count would mean the scope check never fired.
    out="$(python3 "$VERIFIER" "$pat/baseline-$dialect" baseline 2>&1)" || true
    if grep -qF "tools_len" <<<"$out"; then
        fail "the $dialect refusal blames a tool count instead of the scope: $out"
    else
        echo "PASS: the $dialect refusal does not blame a tool count"
    fi
done
unset other_dialect dialect

# An ABSENT id token is not the Anthropic one: a line naming no dialect
# cannot be scoped, and defaulting it would let any dialect's capture
# satisfy the pattern by omitting one field.
no_dialect="$(s_line ingress 0 disabled 0 | sed 's/id="anthropic" //')"
denies "baseline refuses a line carrying no ingress dialect token" \
    "$(stage baseline-no-dialect "$no_dialect" "")" baseline "id token absent"

# --- thinking -----------------------------------------------------------

exhibits "thinking accepts an enabled block with a budget" \
    "$(stage thinking-enabled "$(s_line ingress 0 enabled:31999 0)" "")" thinking
exhibits "thinking accepts an adaptive block" \
    "$(stage thinking-adaptive "$(s_line ingress 0 adaptive:high 0)" "")" thinking
denies "thinking refuses an explicitly disabled block" \
    "$(stage thinking-disabled "$(s_line ingress 0 disabled 0)" "")" thinking "disabled"
denies "thinking refuses an absent thinking token" \
    "$(stage thinking-none "$(s_line ingress 0 - 0)" "")" thinking "absent"

# --- cache-breakpoints --------------------------------------------------

exhibits "cache-breakpoints accepts a single breakpoint" \
    "$(stage cache-one "$(s_line ingress 0 disabled 1)" "")" cache-breakpoints
denies "cache-breakpoints refuses a line with no breakpoint" \
    "$(stage cache-zero "$(s_line ingress 0 disabled 0)" "")" cache-breakpoints "cache_control_count"

# --- the ingress line is selected by its direction token ----------------
# The outgoing summary carries the same fields with DIFFERENT values (the
# committed baseline fixture's outgoing line already reports two cache
# breakpoints its ingress line does not), so a predicate reading the wrong
# line answers a question about traffic the case does not control.

both_ingress_baseline="$(printf '%s\n%s\n' \
    "$(s_line outgoing 16 enabled:31999 3)" "$(s_line ingress 0 disabled 0)")"
exhibits "the predicate reads the ingress line past a non-baseline outgoing one" \
    "$(stage direction-ingress-good "$both_ingress_baseline" "")" baseline

both_ingress_tools="$(printf '%s\n%s\n' \
    "$(s_line outgoing 0 disabled 0)" "$(s_line ingress 16 disabled 0)")"
denies "the predicate does not satisfy itself from the outgoing line" \
    "$(stage direction-ingress-bad "$both_ingress_tools" "")" baseline "tools_len"

denies "a fixture whose structural file carries no ingress line is refused" \
    "$(stage direction-none "$(s_line outgoing 0 disabled 0)" "")" baseline "no direction"
# The needle is the UNREADABLE reason, not the filename: a predicate that
# read a missing file as an empty one would still refuse -- for having no
# ingress line -- and a filename-shaped needle would call that a pass.
denies "a fixture with no structural file is refused" \
    "$(stage no-structural "" '{}')" baseline "unreadable"

# --- token parsing is exact on the name, not a substring ----------------
# A substring search for `thinking_shape=` also matches
# `output_thinking_shape=`, which would let an unrelated field satisfy a
# clause about a missing one. Both directions of that mistake are asserted:
# the substring reading would reject this line as baseline AND accept it as
# thinking, so one leg alone would not catch it.

substring_line="$(s_line ingress 0 - 0 | \
    sed 's/output_config_effort=/output_thinking_shape=enabled:31999 output_config_effort=/')"
exhibits "an output_thinking_shape token does not disqualify a baseline line" \
    "$(stage exact-baseline "$substring_line" "")" baseline
denies "an output_thinking_shape token does not satisfy the thinking pattern" \
    "$(stage exact-thinking "$substring_line" "")" thinking "absent"

# --- tool-use-multiturn: an ingress body census ------------------------
# The census, not the offered tool list: the client offers its tools on
# every request once they are permitted, so a tools-array check is
# satisfied by the committed baseline fixture. Only a LATER turn replaying
# an earlier exchange puts a tool_use block and its tool_result on the wire.

tool_pair='{"tools":[{"name":"Read"}],"messages":[
 {"role":"user","content":[{"type":"text","text":"read it"}]},
 {"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"Read","input":{}}]},
 {"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"7"}]},
 {"role":"user","content":[{"type":"text","text":"and the next one"}]}]}'
exhibits "tool-use-multiturn accepts a resent tool_use / tool_result pair" \
    "$(stage tools-pair "" "$tool_pair")" tool-use-multiturn

tools_only="$(printf '%s' "$tool_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
body["messages"] = [t for t in body["messages"] if t["content"][0]["type"] == "text"]
json.dump(body, sys.stdout)
')"
denies "an offered tools array alone does not satisfy tool-use-multiturn" \
    "$(stage tools-array-only "" "$tools_only")" tool-use-multiturn "tool-call"

call_only="$(printf '%s' "$tool_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
body["messages"] = [t for t in body["messages"] if t["content"][0]["type"] != "tool_result"]
json.dump(body, sys.stdout)
')"
denies "a tool call with no result turn does not satisfy tool-use-multiturn" \
    "$(stage tools-call-only "" "$call_only")" tool-use-multiturn "tool result"

# Ordering is a clause of its own: a result turn BEFORE the call it answers
# is not the resent pair, and a census that ignored order would accept it.
reversed_pair="$(printf '%s' "$tool_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
turns = body["messages"]
turns[1], turns[2] = turns[2], turns[1]
json.dump(body, sys.stdout)
')"
denies "a tool result preceding its call does not satisfy tool-use-multiturn" \
    "$(stage tools-reversed "" "$reversed_pair")" tool-use-multiturn "no later turn"

# The needle is the ABSENCE reason, not the filename: a predicate that let
# a missing body through to the JSON read would still refuse -- for an
# unreadable file -- and a filename-shaped needle would call that a pass.
denies "a fixture with no ingress body is refused for tool-use-multiturn" \
    "$(stage tools-no-body "$(s_line ingress 0 disabled 0)" "")" \
    tool-use-multiturn "recorded no ingress body"
denies "a fixture with no ingress body is refused for large-context" \
    "$pat/tools-no-body" large-context "recorded no ingress body"

# --- the census answers for every ingress dialect ----------------------
# A Responses-shape body carries its turns under `input` and spells the
# pair as `function_call` / `function_call_output` ITEMS, which carry no
# role at all. Same census, same ordering clause, one predicate: the turn
# list is picked by which key the body carries, never by a recorded dialect
# claim -- `meta.ingress_kind` sits beside the `wire_pattern` claim this
# module checks, so reading one to decide the other verifies nothing.

responses_pair='{"tools":[{"type":"function","name":"read"}],"input":[
 {"type":"message","role":"user","content":[{"type":"input_text","text":"read it"}]},
 {"type":"function_call","call_id":"call_1","name":"read","arguments":"{}"},
 {"type":"function_call_output","call_id":"call_1","output":"7"},
 {"type":"message","role":"user","content":[{"type":"input_text","text":"and the next one"}]}]}'
exhibits "tool-use-multiturn accepts a Responses function_call / output pair" \
    "$(stage responses-pair "" "$responses_pair")" tool-use-multiturn

# A freeform (grammar) tool's pair is spelled `custom_tool_call` /
# `custom_tool_call_output`, the shape Codex's code-mode `exec` loop
# resends. Either spelling missing from the census reads that loop as no
# tool loop at all.
responses_custom_pair='{"tools":[{"type":"custom","name":"exec"}],"input":[
 {"type":"message","role":"user","content":[{"type":"input_text","text":"read it"}]},
 {"type":"custom_tool_call","call_id":"call_1","name":"exec","input":"text(1)"},
 {"type":"custom_tool_call_output","call_id":"call_1","output":"7"},
 {"type":"message","role":"user","content":[{"type":"input_text","text":"and the next one"}]}]}'
exhibits "tool-use-multiturn accepts a Responses custom_tool_call / output pair" \
    "$(stage responses-custom-pair "" "$responses_custom_pair")" tool-use-multiturn

# The chat-completions spelling of the same pair -- an assistant
# `tool_calls` array plus a `role: "tool"` turn -- under `messages`. The
# predicate has always read it; asserted here because the census now
# claims to answer for every ingress dialect.
chat_pair='{"tools":[{"type":"function","function":{"name":"read"}}],"messages":[
 {"role":"user","content":"read it"},
 {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read","arguments":"{}"}}]},
 {"role":"tool","tool_call_id":"call_1","content":"7"}]}'
exhibits "tool-use-multiturn accepts a chat-completions tool_calls / tool pair" \
    "$(stage chat-pair "" "$chat_pair")" tool-use-multiturn

responses_call_only="$(printf '%s' "$responses_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
body["input"] = [i for i in body["input"] if i["type"] != "function_call_output"]
json.dump(body, sys.stdout)
')"
denies "a Responses call with no later output does not satisfy the census" \
    "$(stage responses-call-only "" "$responses_call_only")" \
    tool-use-multiturn "tool result"

# The ordering clause holds on the Responses shape too, and the refusal
# names the LIST it read: a census that reported `messages` here would be
# describing a body it never parsed.
responses_reversed="$(printf '%s' "$responses_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
items = body["input"]
items[1], items[2] = items[2], items[1]
json.dump(body, sys.stdout)
')"
denies "a Responses output preceding its call does not satisfy the census" \
    "$(stage responses-reversed "" "$responses_reversed")" \
    tool-use-multiturn "no later turn"
denies "the Responses refusal names the input list it read" \
    "$pat/responses-reversed" tool-use-multiturn "input[2]"

# An offered Responses tool list alone is not the pattern, the same way an
# Anthropic `tools` array alone is not: the client offers its tools on
# every request once they are permitted.
responses_tools_only="$(printf '%s' "$responses_pair" | python3 -c '
import json, sys
body = json.load(sys.stdin)
body["input"] = [i for i in body["input"] if i["type"] == "message"]
json.dump(body, sys.stdout)
')"
denies "an offered Responses tool list alone does not satisfy the census" \
    "$(stage responses-tools-only "" "$responses_tools_only")" \
    tool-use-multiturn "tool-call"

# A body carrying NEITHER turn list is refused naming both keys it looked
# for. The turn list is what the census reads, so its absence is the wrong
# input rather than a body that fails the pattern.
denies "a body carrying neither turn list is refused naming both keys" \
    "$(stage no-turn-list "" '{"model":"gpt-5","tools":[{"name":"read"}]}')" \
    tool-use-multiturn "no turn list under any of messages, input"

# A body carrying BOTH turn-list keys is refused as AMBIGUOUS rather than
# resolved by precedence. No dialect emits two, so such a body is
# hand-edited or hybrid, and satisfying the claim from one list while the
# other contradicts it is the lie this gate exists to refuse. Both legs
# matter: the second proves an EMPTY sibling key still counts as present,
# which a presence check written as "non-empty" would miss.
both_keys_populated='{"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"read"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1"}]}],"input":[{"type":"function_call","call_id":"c1","name":"read"}]}'
denies "a body carrying both turn lists is refused as ambiguous" \
    "$(stage both-turn-lists "" "$both_keys_populated")" \
    tool-use-multiturn "more than one turn list"
both_keys_one_empty='{"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"read"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1"}]}],"input":[]}'
denies "an empty sibling turn-list key still counts as present" \
    "$(stage both-turn-lists-one-empty "" "$both_keys_one_empty")" \
    tool-use-multiturn "more than one turn list"

# An EMPTY turn list under either key is the same refusal: an empty list
# carries no census, and treating it as present would make the reason
# point at an ordering clause no turn could have failed.
for empty in '{"messages":[]}' '{"input":[]}'; do
    denies "an empty turn list is refused as no turn list ($empty)" \
        "$(stage "empty-turns-$(printf '%s' "$empty" | tr -dc 'a-z')" "" "$empty")" \
        tool-use-multiturn "no turn list"
done
unset empty

# --- large-context: a non-tool body floor plus the case's filler rows ----
# The floor is measured over the parsed body with `tools` removed, and the
# body must carry the rows lib/common.sh writes: tool declarations ride on
# every request once tools are enabled, so a body can be large without any
# context in it.

floor="$(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import verify_pattern
print(verify_pattern.MIN_LARGE_CONTEXT_BYTES)
' "$DRIVERS/lib")"
check "the large-context floor is stated as a named constant" "1" \
    "$(grep -c '^MIN_LARGE_CONTEXT_BYTES' "$VERIFIER")"

# The filler comes from the real writer, so a change to the row text that
# the predicate does not follow turns these legs red.
lc_filler="$pat/large-filler.txt"
(
    . "$DRIVERS/lib/common.sh"
    _driver_write_filler "$lc_filler" "$((floor + 8192))"
)

# Each body carries a tools array well over the floor, so the file itself
# is far above it either way: only the non-tool measure separates them.
# The tool_result text is the filler trimmed, then topped up with `-`, until
# the compact non-tool serialization is exactly the named size.
python3 - "$pat" "$floor" "$lc_filler" <<'PY'
import json, os, sys
root, floor, filler_path = sys.argv[1], int(sys.argv[2]), sys.argv[3]
with open(filler_path, encoding="utf-8") as handle:
    filler = handle.read()
tools = [{"name": f"tool_{i}", "description": "d" * 4096} for i in range(80)]

def non_tool_size(body):
    rest = {k: v for k, v in body.items() if k != "tools"}
    return len(json.dumps(rest, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))

def body_of(text):
    return {"tools": tools, "messages": [
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "tu_1", "content": text}]}]}

for name, size in (("large-over", floor + 1), ("large-at", floor), ("large-under", floor - 1)):
    text = filler
    while non_tool_size(body_of(text)) > size:
        text = text[: len(text) - (non_tool_size(body_of(text)) - size)]
    text += "-" * (size - non_tool_size(body_of(text)))
    body = body_of(text)
    assert non_tool_size(body) == size, (name, non_tool_size(body), size)
    directory = os.path.join(root, name)
    os.makedirs(directory, exist_ok=True)
    path = os.path.join(directory, "ingress_request.json")
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(body, handle)
    assert os.path.getsize(path) > 2 * floor, (name, os.path.getsize(path))
PY
exhibits "large-context accepts a filler body one byte over the non-tool floor" \
    "$pat/large-over" large-context
exhibits "large-context accepts a filler body exactly at the non-tool floor" \
    "$pat/large-at" large-context
denies "large-context refuses a filler body one byte under the non-tool floor" \
    "$pat/large-under" large-context "non-tool floor"

# Tool declarations alone, however large, are not context. Refused for the
# FLOOR: a predicate that counted `tools` would get past it and refuse for
# the missing rows instead, which this needle tells apart.
python3 - "$pat" "$floor" <<'PY'
import json, os, sys
root, floor = sys.argv[1], int(sys.argv[2])
tools = [{"name": f"tool_{i}", "description": "d" * 4096} for i in range(80)]
body = {"tools": tools, "messages": [{"role": "user", "content": "quote the filler"}]}
assert len(json.dumps(tools).encode("utf-8")) >= 256 * 1024
directory = os.path.join(root, "large-tools-only")
os.makedirs(directory, exist_ok=True)
with open(os.path.join(directory, "ingress_request.json"), "w", encoding="utf-8") as handle:
    json.dump(body, handle)
PY
denies "large-context refuses a body whose only bulk is its tools array" \
    "$pat/large-tools-only" large-context "non-tool floor"

# Over the non-tool floor but none of it the case's padding: large for some
# other reason, so it does not exhibit the case's shape.
python3 - "$pat" "$floor" <<'PY'
import json, os, sys
root, floor = sys.argv[1], int(sys.argv[2])
text = "unrelated context line\n" * (floor // 20)
body = {"messages": [{"role": "user", "content": [
    {"type": "tool_result", "tool_use_id": "tu_1", "content": text}]}]}
directory = os.path.join(root, "large-no-filler")
os.makedirs(directory, exist_ok=True)
with open(os.path.join(directory, "ingress_request.json"), "w", encoding="utf-8") as handle:
    json.dump(body, handle)
PY
denies "large-context refuses a body over the floor that carries no filler rows" \
    "$pat/large-no-filler" large-context "no synthetic filler rows"

# A byte count is not a shape. These two are OVER the floor, and the
# truncated one carries filler rows, so a predicate that measured or
# searched the raw file would promote both -- a truncated capture and a
# binary blob, each claiming a wire shape neither carries.
python3 -c '
import json, os, sys
floor = int(sys.argv[2])
with open(sys.argv[3], encoding="utf-8") as handle:
    filler = handle.read()
valid = json.dumps({"messages": [{"role": "user", "content": filler}]})
for name, payload in (
    # A capture cut off mid-write: valid UTF-8, unparseable JSON.
    ("large-truncated", valid[: floor + 2048].encode("utf-8")),
    # Not text at all, which fails one step earlier than the JSON parse.
    ("large-binary", b"\xff\xfe" + b"\x00\x01" * (floor // 2)),
):
    directory = os.path.join(sys.argv[1], name)
    os.makedirs(directory, exist_ok=True)
    path = os.path.join(directory, "ingress_request.json")
    with open(path, "wb") as handle:
        handle.write(payload)
    size = os.path.getsize(path)
    assert size >= floor, (name, size, floor)
' "$pat" "$floor" "$lc_filler"
denies "large-context refuses an oversized body that is not valid JSON" \
    "$pat/large-truncated" large-context "not valid JSON"
denies "large-context refuses an oversized body that is not valid UTF-8" \
    "$pat/large-binary" large-context "not valid UTF-8"

# A body carrying ONLY the case's prompt plus the client's own preamble is
# under the floor. That is what a large-context case produces when nothing
# draws the padding INTO the body. Kept as the paired control for the
# floor: it fixes what "not large" looks like from this client, so the
# floor cannot be lowered to meet it. Built from the committed baseline
# fixture's real captured body plus the case's own first-turn prompt.
lc_prompt="$(python3 "$VALIDATOR" --turns "$CASES/large-context-01.json" | head -1)"
lc_dir="$pat/large-context-01-shape"
mkdir -p "$lc_dir"
lc_corpus="$ROOT/crates/routectl-cli/tests/fixtures/driver"
lc_baseline="$lc_corpus/anthropic-api/plain-turn-01__claude-code__anthropic-api"
# The stand-in body below is for a scripts-only tree. A checkout carrying
# the corpus but not this fixture has lost or renamed it, and must fail
# here rather than quietly measure the stand-in.
if [ -d "$lc_corpus" ]; then
    check "the committed baseline body is present for the large-context floor control" "1" \
        "$([ -f "$lc_baseline/ingress_request.json" ] && echo 1 || echo 0)"
fi
python3 - "$lc_baseline" \
         "$lc_dir/ingress_request.json" "$lc_prompt" <<'PY'
import json, os, sys
source = os.path.join(sys.argv[1], "ingress_request.json")
if os.path.isfile(source):
    with open(source, encoding="utf-8") as handle:
        body = json.load(handle)
else:
    # No driver corpus in this checkout. The preamble size a real first
    # request carries is the point of the leg, so stand in an explicit
    # figure rather than skipping: the committed baseline fixture measured
    # ~28 KB, and any value in that range is under the floor.
    body = {"system": [{"type": "text", "text": "p" * 28000}], "messages": []}
body["messages"] = [{"role": "user", "content": [{"type": "text", "text": sys.argv[3]}]}]
with open(sys.argv[2], "w", encoding="utf-8") as handle:
    json.dump(body, handle)
PY
denies "a body carrying only the prompt and the client preamble is refused" \
    "$lc_dir" large-context "non-tool floor"

# --- the table covers the closed set ----------------------------------
# Every token in WIRE_PATTERNS resolves to a predicate. The "no predicate"
# refusal is what a missing entry produces, so its absence here is the
# assertion -- and its PRESENCE for the deferred token is the paired
# control proving the check can fire at all.

uncovered=0
while IFS= read -r token; do
    out="$(python3 "$VERIFIER" "$pat/baseline-disabled" "$token" 2>&1)" || true
    if grep -qF "no predicate" <<<"$out"; then
        uncovered=$((uncovered + 1))
        echo "  uncovered wire pattern: $token"
    fi
done < <(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import validate_case
print("\n".join(sorted(validate_case.WIRE_PATTERNS)))
' "$DRIVERS/lib")
check "every wire pattern in the closed set has a predicate" "0" "$uncovered"

# A stage directory name for a row's label.
eff_slug() {
    printf '%s' "$1" | tr -c 'a-z' '-'
}

# --- mcp-tools: a fixture tool offered, called, and its result sent back --
# The request body a client sends with the fixture server connected, as far
# as `stage` says the session got. Each shape is one a client put on the wire
# offline against a loopback upstream, cut to the fields the predicate reads:
#   search      Claude Code 2.1.358: ToolSearch loads the tool first
#   messages    pi 1.12.0 and hermes 1.1.3 on the Messages dialect
#   chat        pi and hermes on Chat Completions
#   responses   pi and hermes on Responses
#   namespace   codex 0.180.0: the tools in a namespace, in the top-level list
#   additional  codex for a model it runs in code mode: the same namespace in
#               an `additional_tools` input item
# Stages: offered (no call), called (no result), other-result (the result
# answers another call), early-result (the result precedes its call),
# finished.
# args: <shape> <stage>
mcp_body() {
    python3 - "$@" <<'PY'
import json, sys

shape, stage = sys.argv[1:3]
CALL, OTHER = "call_add", "call_other"
result_id = OTHER if stage == "other-result" else CALL
user = {"role": "user", "content": "add them"}
args = {"a": 17, "b": 25}
if shape in ("search", "messages"):
    call = {"role": "assistant", "content": [
        {"type": "tool_use", "id": CALL, "name": "mcp__fixture__add", "input": args}]}
    result = {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": result_id, "content": [{"type": "text", "text": "42"}]}]}
    body = {"tools": [{"name": "Bash"}, {"name": "mcp__fixture__add"}]}
elif shape == "chat":
    call = {"role": "assistant", "content": None, "tool_calls": [
        {"id": CALL, "type": "function",
         "function": {"name": "mcp__fixture__add", "arguments": json.dumps(args)}}]}
    result = {"role": "tool", "tool_call_id": result_id, "content": "42"}
    body = {"tools": [{"type": "function", "function": {"name": name}} for name in ("read", "mcp__fixture__add")]}
else:
    call = {"type": "function_call", "call_id": CALL, "name": "mcp__fixture__add", "arguments": json.dumps(args)}
    result = {"type": "function_call_output", "call_id": result_id, "output": "42"}
    body = {"tools": [{"type": "function", "name": "read"}, {"type": "function", "name": "mcp__fixture__add"}]}
head = [user]
if shape == "search":
    body["tools"] = [{"name": "ToolSearch"}, {"name": "mcp__fixture__add", "defer_loading": True}]
    head += [{"role": "assistant", "content": [{"type": "tool_use", "id": "call_search", "name": "ToolSearch",
                                                "input": {"query": "select:mcp__fixture__add"}}]},
             {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_search",
                                           "content": [{"type": "tool_reference", "tool_name": "mcp__fixture__add"}]}]}]
if shape in ("namespace", "additional"):
    call.update(name="add", namespace="mcp__fixture")
    group = {"type": "namespace", "name": "mcp__fixture",
             "tools": [{"type": "function", "name": "add"}, {"type": "function", "name": "echo"}]}
    body["tools"] = [{"type": "function", "name": "exec_command"}, group]
    if shape == "additional":
        del body["tools"]
        head.insert(0, {"type": "additional_tools", "role": "developer", "tools": [
            {"type": "namespace", "name": "functions", "tools": [{"type": "custom", "name": "exec"}]}, group]})
turns = {"offered": [], "called": [call], "other-result": [call, result],
         "early-result": [result, call], "finished": [call, result]}[stage]
body["input" if "responses" == shape or shape in ("namespace", "additional") else "messages"] = head + turns
print(json.dumps({"model": "m", **body}))
PY
}
for mcp_shape in search messages chat responses namespace additional; do
    exhibits "mcp-tools accepts a finished $mcp_shape round trip" \
        "$(stage "mcp-finished-$mcp_shape" "" "$(mcp_body "$mcp_shape" finished)")" mcp-tools
    while IFS='|' read -r mcp_stage mcp_needle; do
        denies "mcp-tools refuses a $mcp_shape body that got as far as $mcp_stage" \
            "$(stage "mcp-$mcp_stage-$mcp_shape" "" "$(mcp_body "$mcp_shape" "$mcp_stage")")" \
            mcp-tools "$mcp_needle"
    done <<'ROWS'
offered|was offered but never called
called|was called but its result was never sent back
other-result|was called but its result was never sent back
early-result|was called but its result was never sent back
ROWS
done

# A call that is not to a fixture tool, or text about one, is no call.
MCP_OFFER='"tools":[{"name":"mcp__fixture__add"}]'
MCP_R_OFFER='"tools":[{"type":"namespace","name":"mcp__fixture","tools":[{"type":"function","name":"add"}]}]'
while IFS='|' read -r mcp_label mcp_body_text; do
    denies "mcp-tools does not count $mcp_label as a call" \
        "$(stage "mcp-nocall-$(eff_slug "$mcp_label")" "" "$mcp_body_text")" mcp-tools "was offered but never called"
done <<ROWS
text naming the tool|{$MCP_OFFER,"messages":[{"role":"user","content":"use mcp__fixture__add"},{"role":"assistant","content":[{"type":"text","text":"mcp__fixture__add returned 42"}]}]}
another tool's finished call|{$MCP_OFFER,"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"mcp__fixture__add"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"42"}]}]}
another namespace's add|{$MCP_R_OFFER,"input":[{"type":"function_call","call_id":"c1","name":"add","namespace":"functions"},{"type":"function_call_output","call_id":"c1","output":"42"}]}
an add with no namespace|{$MCP_R_OFFER,"input":[{"type":"function_call","call_id":"c1","name":"add"},{"type":"function_call_output","call_id":"c1","output":"42"}]}
a script naming the tool|{$MCP_R_OFFER,"input":[{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"tools.mcp__fixture__add({})"},{"type":"custom_tool_call_output","call_id":"c1","output":"42"}]}
a user turn holding a call block|{$MCP_OFFER,"messages":[{"role":"user","content":[{"type":"tool_use","id":"t1","name":"mcp__fixture__add"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"42"}]}]}
ROWS
denies "mcp-tools does not pair a call and a result that carry no id" \
    "$(stage mcp-no-id "" "{$MCP_OFFER,\"messages\":[{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"name\":\"mcp__fixture__add\"}]},{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"42\"}]}]}")" \
    mcp-tools "its result was never sent back"
denies "mcp-tools gives a reused id to the call it last named" \
    "$(stage mcp-reused-id "" "{$MCP_OFFER,\"messages\":[{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"mcp__fixture__add\"}]},{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\"}]},{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"42\"}]}]}")" \
    mcp-tools "its result was never sent back"
denies "mcp-tools refuses a finished round trip in a body that offers no fixture tool" \
    "$(stage mcp-unoffered "" '{"tools":[{"name":"Bash"}],"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__fixture__add"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"42"}]}]}')" \
    mcp-tools "never offered"

# The same shapes with the fixture server's tools absent.
while IFS='|' read -r mcp_label mcp_body mcp_needle; do
    denies "mcp-tools refuses $mcp_label" \
        "$(stage "mcp-no-$(eff_slug "$mcp_label")" "" "$mcp_body")" mcp-tools "$mcp_needle"
done <<'ROWS'
a body whose tools are all built-ins|{"tools":[{"name":"Bash"},{"name":"Read"}],"messages":[{"role":"user","content":"add them"}]}|is the fixture MCP server's
a body that offers no tools at all|{"messages":[{"role":"user","content":"hi"}]}|offers no tools
a tool only named in the text|{"tools":[{"name":"ToolSearch"}],"messages":[{"role":"user","content":"search for mcp__fixture__add"}]}|is the fixture MCP server's
another server's tool|{"tools":[{"name":"mcp__other__add"}],"messages":[{"role":"user","content":"add them"}]}|is the fixture MCP server's
a client's own helper in the server's prefix|{"tools":[{"name":"mcp__fixture__list_resources"}],"messages":[{"role":"user","content":"add them"}]}|is the fixture MCP server's
a built-in namespace holding an add tool|{"input":[{"type":"additional_tools","tools":[{"type":"namespace","name":"functions","tools":[{"type":"function","name":"add"}]}]},{"role":"user","content":"add them"}]}|is the fixture MCP server's
the namespace with none of the server's tools|{"tools":[{"type":"namespace","name":"mcp__fixture","tools":[]},{"type":"function","name":"add"}],"input":[{"role":"user","content":"add them"}]}|is the fixture MCP server's
tools listed in an input item of another type|{"input":[{"type":"message","role":"user","tools":[{"type":"function","name":"mcp__fixture__add"}]}]}|offers no tools
ROWS

denies "a fixture with no ingress body is refused for mcp-tools" \
    "$pat/tools-no-body" mcp-tools "recorded no ingress body"

# --- effort: the body's effective level equals the case's knob ----------
# The expected level is the `knobs.effort` of the case meta.json's case_id
# names, resolved beside the verifier. A throwaway tree holds copies of the
# verifier and the validator plus planted cases, so the committed case set
# is never the input.
eff_tree="$pat/effort-tree"
mkdir -p "$eff_tree/lib" "$eff_tree/cases"
cp "$VERIFIER" "$DRIVERS/lib/validate_case.py" "$eff_tree/lib/"
EFF_VERIFIER="$eff_tree/lib/verify_pattern.py"
plant_case() {
    python3 - "$CASES/tools-multiturn-01.json" "$eff_tree/cases/$1.json" "$1" "$2" <<'PY'
import json, sys
with open(sys.argv[1]) as fh:
    case = json.load(fh)
case["case_id"] = sys.argv[3]
case["knobs"]["effort"] = json.loads(sys.argv[4])
with open(sys.argv[2], "w") as fh:
    json.dump(case, fh)
PY
}
plant_case effort-low '"low"'
plant_case effort-null 'null'

# Stage a fixture whose meta.json names `$2` as its case (an empty `$2`
# writes no meta.json at all), whose ingress structural line records the
# dialect id `$3` (an empty `$3` writes no structural.txt; `-` writes a
# line with the id token dropped), and whose ingress body is `$4`.
stage_effort() {
    local name="$1" case_id="$2" dialect="$3" body="$4" dir line=""
    case "$dialect" in
    "") ;;
    -) line="$(s_line ingress 0 disabled 0 | sed 's/ id="anthropic"//')" ;;
    *) line="$(s_line ingress 0 disabled 0 | sed "s/id=\"anthropic\"/id=\"$dialect\"/")" ;;
    esac
    dir="$(stage "$name" "$line" "$body")"
    [ -n "$case_id" ] && printf '{"case_id":"%s","wire_pattern":"effort"}' "$case_id" >"$dir/meta.json"
    printf '%s\n' "$dir"
}
eff_exhibits() {
    local label="$1" dir="$2" out
    if out="$(python3 -B "$EFF_VERIFIER" "$dir" effort 2>&1)"; then
        echo "PASS: $label"
    else
        fail "$label -- the verifier refused it: $out"
    fi
}
eff_denies() {
    local label="$1" dir="$2" needle="$3" out rc=0
    out="$(python3 -B "$EFF_VERIFIER" "$dir" effort 2>&1)" || rc=$?
    if [ "$rc" = 0 ]; then
        fail "$label -- the verifier ACCEPTED it"
    elif ! grep -qF -- "$needle" <<<"$out"; then
        fail "$label -- refused, but the reason did not mention '$needle': $out"
    else
        echo "PASS: $label"
    fi
}

# One accepted body per carrier routectl's ingress reads, each under the
# dialect id the traced ingress records.
while IFS='|' read -r eff_label eff_dialect eff_body; do
    eff_exhibits "effort accepts the case level on $eff_label" \
        "$(stage_effort "effort-ok-$(eff_slug "$eff_label")" effort-low "$eff_dialect" "$eff_body")"
done <<'ROWS'
anthropic output_config.effort|anthropic|{"model":"m","output_config":{"effort":"low"},"thinking":{"type":"adaptive"},"messages":[{"role":"user","content":"hi"}]}
Responses reasoning.effort|openai-responses|{"model":"m","reasoning":{"effort":"low","summary":"auto"},"input":[{"type":"message","role":"user","content":"hi"}]}
chat top-level reasoning_effort|openai|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}
chat nested reasoning.effort|openai|{"model":"m","reasoning":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}
chat nested reasoning.effort over a different top-level one|openai|{"model":"m","reasoning_effort":"high","reasoning":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}
chat top-level reasoning_effort beside a reasoning object with no effort key|openai|{"model":"m","reasoning_effort":"low","reasoning":{"summary":"auto"},"messages":[{"role":"user","content":"hi"}]}
ROWS

# The refusal half: each row flips one clause of an accepted row above.
# The cross-dialect rows put a valid level on a carrier the traced
# dialect's parser ignores; the dialect's own carrier is absent, so only
# reading the wrong carrier could accept them.
while IFS='|' read -r eff_label eff_case eff_dialect eff_body eff_needle; do
    eff_denies "effort refuses $eff_label" \
        "$(stage_effort "effort-no-$(eff_slug "$eff_label")" "$eff_case" "$eff_dialect" "$eff_body")" \
        "$eff_needle"
done <<'ROWS'
another level on output_config.effort|effort-low|anthropic|{"model":"m","output_config":{"effort":"high"},"messages":[{"role":"user","content":"hi"}]}|gives effort 'high'
another level on Responses reasoning.effort|effort-low|openai-responses|{"model":"m","reasoning":{"effort":"medium"},"input":[{"type":"message","role":"user","content":"hi"}]}|gives effort 'medium'
another level on chat reasoning_effort|effort-low|openai|{"model":"m","reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}|gives effort 'high'
a top-level level the nested one overrides|effort-low|openai|{"model":"m","reasoning_effort":"low","reasoning":{"effort":"high"},"messages":[{"role":"user","content":"hi"}]}|gives effort 'high'
a nested null beside a matching top-level level|effort-low|openai|{"model":"m","reasoning_effort":"low","reasoning":{"effort":null},"messages":[{"role":"user","content":"hi"}]}|carries no effort
a nested non-string beside a matching top-level level|effort-low|openai|{"model":"m","reasoning_effort":"low","reasoning":{"effort":1},"messages":[{"role":"user","content":"hi"}]}|carries no effort
a chat body carrying output_config.effort|effort-low|openai|{"model":"m","output_config":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}|carries no effort
a chat body carrying an enabled thinking budget|effort-low|openai|{"model":"m","thinking":{"type":"enabled","budget_tokens":1024},"messages":[{"role":"user","content":"hi"}]}|carries no effort
an anthropic body carrying reasoning.effort|effort-low|anthropic|{"model":"m","reasoning":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}|carries no effort
an anthropic body carrying reasoning_effort|effort-low|anthropic|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|carries no effort
a Responses body carrying top-level reasoning_effort|effort-low|openai-responses|{"model":"m","reasoning_effort":"low","input":[{"type":"message","role":"user","content":"hi"}]}|carries no effort
a Responses body carrying output_config.effort|effort-low|openai-responses|{"model":"m","output_config":{"effort":"low"},"input":[{"type":"message","role":"user","content":"hi"}]}|carries no effort
an empty-string level|effort-low|openai|{"model":"m","reasoning_effort":"","messages":[{"role":"user","content":"hi"}]}|gives effort ''
a level in another case|effort-low|anthropic|{"model":"m","output_config":{"effort":"LOW"},"messages":[{"role":"user","content":"hi"}]}|gives effort 'LOW'
a non-string output_config.effort|effort-low|anthropic|{"model":"m","output_config":{"effort":["low"]},"messages":[{"role":"user","content":"hi"}]}|carries no effort
an absent effort field|effort-low|openai|{"model":"m","messages":[{"role":"user","content":"hi"}]}|carries no effort
a fixture with no structural.txt|effort-low||{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|unreadable structural.txt
an ingress line with no id|effort-low|-|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|carries no id
an unknown ingress id|effort-low|gemini|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|has no known effort carrier
a fixture with no meta.json||openai|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|no meta.json
a case whose effort knob is null|effort-null|openai|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|sets no effort level
a case id naming no case|effort-absent|openai|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}|unreadable
ROWS

no_case_id="$(stage_effort effort-no-case-id "" openai '{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}')"
printf '{"case_id":"","wire_pattern":"effort"}' >"$no_case_id/meta.json"
eff_denies "effort refuses a meta.json with no case_id" "$no_case_id" "carries no case_id"
printf '{"case_id":"../cases/effort-low","wire_pattern":"effort"}' >"$no_case_id/meta.json"
eff_denies "effort refuses a case_id that is not a case id" "$no_case_id" "is not a case id"

# The Anthropic budget form: with no output_config.effort, an enabled
# thinking block's budget reaches a translating egress as the level whose
# band holds it. Both edges of the `low` band accept; one token outside
# either edge is another level.
budget_body() {
    printf '{"model":"m","thinking":{"type":"enabled","budget_tokens":%s},"messages":[{"role":"user","content":"hi"}]}' "$1"
}
for eff_budget in 513 1024; do
    eff_exhibits "effort accepts a thinking budget of $eff_budget inside the low band" \
        "$(stage_effort "effort-budget-$eff_budget" effort-low anthropic "$(budget_body "$eff_budget")")"
done
eff_denies "effort refuses a thinking budget of 512, in the minimal band" \
    "$(stage_effort effort-budget-512 effort-low anthropic "$(budget_body 512)")" "gives effort 'minimal'"
eff_denies "effort refuses a thinking budget of 1025, in the medium band" \
    "$(stage_effort effort-budget-1025 effort-low anthropic "$(budget_body 1025)")" "gives effort 'medium'"
eff_denies "effort refuses a budget on a thinking block that is not enabled" \
    "$(stage_effort effort-budget-disabled effort-low anthropic \
        '{"model":"m","thinking":{"type":"disabled","budget_tokens":1024},"messages":[{"role":"user","content":"hi"}]}')" \
    "carries no effort"
eff_exhibits "an explicit output_config.effort wins over a budget in another band" \
    "$(stage_effort effort-explicit-over-budget effort-low anthropic \
        '{"model":"m","output_config":{"effort":"low"},"thinking":{"type":"enabled","budget_tokens":24576},"messages":[{"role":"user","content":"hi"}]}')"

# The committed tree resolves its own case set: a fixture naming a
# committed case with a null effort is refused for that reason, which
# proves the verifier found the case rather than failing to read it.
denies "the committed verifier reads the committed case set" \
    "$(stage_effort effort-committed-null plain-turn-01 openai '{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}')" \
    effort "sets no effort level"

# The committed effort case is accepted off each dialect's own carrier, so
# a level the case asks for that no dialect can carry turns this red.
while IFS='|' read -r eff_dialect eff_body; do
    exhibits "the committed effort-01 is accepted on the $eff_dialect carrier" \
        "$(stage_effort "effort-committed-$eff_dialect" effort-01 "$eff_dialect" "$eff_body")" effort
done <<'ROWS'
anthropic|{"model":"m","output_config":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}
openai|{"model":"m","reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}
openai-responses|{"model":"m","reasoning":{"effort":"low"},"input":[{"type":"message","role":"user","content":"hi"}]}
ROWS

# --- thinking on every dialect -----------------------------------------
# The OpenAI dialects carry no thinking block; a request for reasoning
# there is the effort the dialect's parser reads. Bodies are the fields pi
# 1.9.1 sent, recorded offline against a loopback daemon: pi-responses with
# a thinking level on, pi-chat the same, and pi-responses with it off.
dialect_line() {
    s_line ingress 0 "" 0 | sed "s/id=\"anthropic\"/id=\"$1\"/"
}
while IFS='|' read -r th_label th_dialect th_body; do
    exhibits "thinking accepts $th_label" \
        "$(stage "thinking-ok-$(eff_slug "$th_label")" "$(dialect_line "$th_dialect")" "$th_body")" thinking
done <<'ROWS'
a Responses reasoning.effort|openai-responses|{"model":"m","reasoning":{"effort":"high","summary":"auto"},"include":["reasoning.encrypted_content"],"input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}],"stream":true}
a chat reasoning_effort|openai|{"model":"m","reasoning_effort":"high","messages":[{"role":"user","content":"hi"}],"stream":true}
ROWS
while IFS='|' read -r th_label th_dialect th_body th_needle; do
    denies "thinking refuses $th_label" \
        "$(stage "thinking-no-$(eff_slug "$th_label")" "$(dialect_line "$th_dialect")" "$th_body")" thinking "$th_needle"
done <<'ROWS'
a plain Responses request|openai-responses|{"model":"m","input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}],"prompt_cache_key":"k","stream":true}|requests no reasoning
a plain chat request|openai|{"model":"m","messages":[{"role":"user","content":"hi"}],"stream":true}|requests no reasoning
a Responses effort of none|openai-responses|{"model":"m","reasoning":{"effort":"none"},"input":[{"role":"user","content":"hi"}]}|requests no reasoning
a Responses body carrying an Anthropic thinking block|openai-responses|{"model":"m","thinking":{"type":"enabled","budget_tokens":1024},"input":[{"role":"user","content":"hi"}]}|requests no reasoning
an unknown ingress id|gemini|{"model":"m","reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}|has no known reasoning carrier
ROWS
denies "thinking on the Anthropic dialect still reads the thinking block, not an effort" \
    "$(stage thinking-anthropic-effort-only "$(s_line ingress 0 "" 0)" \
        '{"model":"m","output_config":{"effort":"high"},"messages":[{"role":"user","content":"hi"}]}')" \
    thinking "is not an active thinking block"

# --- where a pattern cannot appear ---------------------------------------
# Every row of pattern_applicability.tsv has a sample here: the shape that
# driver sent on that dialect (recorded offline from codex 0.177.1 and pi
# 1.9.1 against a loopback daemon, cut to the fields the predicate reads).
# The codex large-context sample carries the tool set codex 0.177.1 offered
# on every POST /v1/responses request it sent offline (plain, thinking,
# cache and MCP cases alike): every tool by namespace and name, none of
# which reads a file. Its user turn is the large-context case's own prompt.
# `deny` rows: the predicate refuses the sample, so the pattern cannot be
# shown there. `accept` rows: the sample is a request that did NOT ask for
# the pattern and the predicate accepts it anyway, so the pattern cannot be
# told apart there. The key set must equal the table's, so a row added to
# the table without a sample here is red.
APPLICABILITY_TABLE="$DRIVERS/lib/pattern_applicability.tsv"
PI_TOOLS='[{"name":"read"},{"name":"bash"},{"name":"edit"},{"name":"write"}]'
app_line() {
    # dialect, thinking_shape, cache_control_count, tools_len
    s_line ingress "$4" "$2" "$3" | sed "s/id=\"anthropic\"/id=\"$1\"/"
}
app_rows="$(cat <<ROWS
baseline|openai|*|deny|$(app_line openai "" 0 0)|{"model":"m","messages":[{"role":"user","content":"hi"}]}|is not 'anthropic'
baseline|openai-responses|*|deny|$(app_line openai-responses "" 0 0)|{"model":"m","input":[{"role":"user","content":"hi"}]}|is not 'anthropic'
baseline|anthropic|pi-anthropic|deny|$(app_line anthropic adaptive:low 2 0)|{"model":"m","thinking":{"type":"adaptive"},"output_config":{"effort":"low"},"messages":[{"role":"user","content":"hi"}]}|is active
cache-breakpoints|openai|*|deny|$(app_line openai "" 0 4)|{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":$PI_TOOLS}|want at least 1
cache-breakpoints|openai-responses|*|deny|$(app_line openai-responses "" 0 0)|{"model":"m","prompt_cache_key":"k","input":[{"role":"user","content":"hi"}]}|want at least 1
thinking|openai-responses|codex|accept|$(app_line openai-responses "" 0 0)|{"model":"m","reasoning":{"context":"all_turns","effort":"low"},"include":["reasoning.encrypted_content"],"input":[{"role":"user","content":"Reply with the single word acknowledged and nothing else."}]}|
large-context|openai-responses|codex|deny|$(app_line openai-responses "" 0 0)|{"model":"m","tool_choice":"auto","input":[{"type":"additional_tools","role":"developer","tools":[{"type":"namespace","name":"functions","tools":[{"type":"custom","name":"exec"},{"type":"function","name":"wait"},{"type":"function","name":"request_user_input_async"},{"type":"function","name":"send_message_to_user_async"},{"type":"function","name":"list_agent_models"}]},{"type":"namespace","name":"clock","tools":[{"type":"function","name":"sleep"}]},{"type":"namespace","name":"collaboration","tools":[{"type":"function","name":"followup_task"},{"type":"function","name":"interrupt_agent"},{"type":"function","name":"list_agents"},{"type":"function","name":"send_message"},{"type":"function","name":"spawn_agent"},{"type":"function","name":"wait_agent"}]}]},{"role":"user","content":[{"type":"input_text","text":"Using only the file-reading tool and never a shell command, read every generated filler file in the current directory in full, then quote the first and last row of each one verbatim."}]}]}|non-tool floor
mcp-tools|*|external-agent-cli|deny|$(app_line anthropic "" 0 1)|{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"read_file"}]}|is the fixture MCP server's
ROWS
)"
table_keys="$(grep -v '^#' "$APPLICABILITY_TABLE" | grep -v '^$' | cut -f1-3 | tr '\t' '|' | sort)"
sample_keys="$(printf '%s\n' "$app_rows" | cut -d'|' -f1-3 | sort)"
check "every applicability row has a sample and every sample a row" "$table_keys" "$sample_keys"
check "the applicability table parses" "0" \
    "$(python3 -B -c 'import sys; sys.path.insert(0, sys.argv[1]); import verify_pattern; verify_pattern.applicability_rows(); print(0)' "$DRIVERS/lib" 2>&1)"
app_i=0
while IFS='|' read -r app_pattern app_dialect app_driver app_verdict app_line_text app_body app_needle; do
    app_i=$((app_i + 1))
    app_dir="$(stage "applicability-$app_i" "$app_line_text" "$app_body")"
    app_label="$app_pattern on $app_dialect from $app_driver"
    if [ "$app_verdict" = deny ]; then
        denies "applicability: the predicate refuses what $app_label sends" "$app_dir" "$app_pattern" "$app_needle"
    else
        exhibits "applicability: the predicate cannot tell $app_label apart from a plain request" \
            "$app_dir" "$app_pattern"
    fi
    query_dialect="$app_dialect"
    [ "$query_dialect" != "*" ] || query_dialect=anthropic
    query_driver="$app_driver"
    [ "$query_driver" != "*" ] || query_driver=any-driver
    app_rc=0
    python3 "$VERIFIER" --applies "$app_pattern" "$query_dialect" "$query_driver" >/dev/null 2>&1 || app_rc=$?
    check "applicability: --applies reports $app_label not applicable" "4" "$app_rc"
done <<<"$app_rows"

# The accepted half: a pair the table does not list is checked. The pi
# thinking pairs are the ones the dialect-aware predicate reads; Anthropic
# thinking from any driver; mcp-tools from every driver that connects the
# server; baseline from Claude Code.
while IFS='|' read -r ok_pattern ok_dialect ok_driver; do
    ok_rc=0
    python3 "$VERIFIER" --applies "$ok_pattern" "$ok_dialect" "$ok_driver" >/dev/null 2>&1 || ok_rc=$?
    check "applicability: $ok_pattern on $ok_dialect from $ok_driver is checked" "0" "$ok_rc"
done <<'ROWS'
thinking|openai-responses|pi-responses
thinking|openai|pi-chat
thinking|anthropic|codex
mcp-tools|anthropic|claude-code-print
mcp-tools|anthropic|claude-code
mcp-tools|openai-responses|codex
mcp-tools|anthropic|pi-anthropic
mcp-tools|openai|pi-chat
mcp-tools|openai-responses|pi-responses
mcp-tools|anthropic|hermes-anthropic
mcp-tools|openai|hermes-chat
mcp-tools|openai-responses|hermes-responses
baseline|anthropic|claude-code
baseline|anthropic|claude-code-print
cache-breakpoints|anthropic|pi-anthropic
ROWS

# A malformed table fails closed with a usage exit, never as "applies".
bad_tree="$pat/bad-applicability"
mkdir -p "$bad_tree"
cp "$VERIFIER" "$DRIVERS/lib/validate_case.py" "$bad_tree/"
printf 'baseline\topenai\t*\n' >"$bad_tree/pattern_applicability.tsv"
bad_rc=0
python3 -B "$bad_tree/verify_pattern.py" --applies baseline openai codex >/dev/null 2>&1 || bad_rc=$?
check "applicability: a row missing its reason is a table error" "2" "$bad_rc"
printf 'basline\topenai\t*\twhy\n' >"$bad_tree/pattern_applicability.tsv"
bad_rc=0
python3 -B "$bad_tree/verify_pattern.py" --applies baseline openai codex >/dev/null 2>&1 || bad_rc=$?
check "applicability: a row naming no known pattern is a table error" "2" "$bad_rc"
rm -f "$bad_tree/pattern_applicability.tsv"
bad_rc=0
python3 -B "$bad_tree/verify_pattern.py" --applies baseline openai codex >/dev/null 2>&1 || bad_rc=$?
check "applicability: an absent table is an error, not applicable everywhere" "2" "$bad_rc"

# --- the budget bands are welded to the product's -----------------------
# BUDGET_BANDS is a copy of level_from_budget's match arms in effort.rs.
# The weld reads those arms as TEXT and fails loudly when the function or
# its arms cannot be found, so a parse that found nothing cannot match.
budget_weld() {
    python3 -B - "$1" "$DRIVERS/lib" <<'PY'
import re, sys

sys.path.insert(0, sys.argv[2])
import verify_pattern

text = open(sys.argv[1], encoding="utf-8").read()
fn = re.search(r"fn level_from_budget\(budget: u32\) -> &'static str \{(.*?)\n\}", text, re.S)
if not fn:
    print("no level_from_budget function in the crate file")
    sys.exit(2)
arms = re.findall(r'^\s*(\d+)(?:\.\.=(\d+))?\s*=>\s*"([a-z]+)",\s*$', fn.group(1), re.M)
tail = re.findall(r'^\s*_\s*=>\s*"([a-z]+)",\s*$', fn.group(1), re.M)
if not arms or len(tail) != 1:
    print(f"parsed {len(arms)} bounded arms and {len(tail)} catch-all arms")
    sys.exit(2)
bands = [(int(lo), int(hi or lo), level) for lo, hi, level in arms]
bands.append((bands[-1][1] + 1, None, tail[0]))
if tuple(bands) != verify_pattern.BUDGET_BANDS:
    print(f"crate {bands} != verifier {list(verify_pattern.BUDGET_BANDS)}")
    sys.exit(1)
print("match")
PY
}
check "the verifier's budget bands equal the crate's level_from_budget" "match" \
    "$(budget_weld "$EFFORT_RS" 2>&1)"
band_mut="$(mktemp -d)"
sed 's/513\.\.=1024 => "low"/513..=2048 => "low"/' "$EFFORT_RS" >"$band_mut/drifted.rs"
sed 's/fn level_from_budget/fn band_of_budget/' "$EFFORT_RS" >"$band_mut/renamed.rs"
check_ne "the band drift copy actually changed an arm" \
    "$(grep -c '513..=1024' "$EFFORT_RS")" "$(grep -c '513..=1024' "$band_mut/drifted.rs")"
band_rc=0
band_out="$(budget_weld "$band_mut/drifted.rs" 2>&1)" || band_rc=$?
check "the band weld reports a drifted crate band" "1" "$band_rc"
band_rc=0
band_out="$(budget_weld "$band_mut/renamed.rs" 2>&1)" || band_rc=$?
check "the band weld fails loudly when the function is absent" \
    "2: no level_from_budget function in the crate file" "$band_rc: $band_out"
rm -rf "$band_mut"
unset eff_label eff_case eff_dialect eff_body eff_needle eff_budget band_rc band_out no_case_id

# --- model-switch: the target model AND an earlier reply ---------------
# Either half alone is reachable with no switch at all: any multi-turn case
# replays history, and nothing stops a first turn naming the target.
switch_chat='{"model":"switch-target","messages":[
 {"role":"user","content":"one"},
 {"role":"assistant","content":"first reply"},
 {"role":"user","content":"two"}]}'
exhibits "model-switch accepts switch-target with an assistant message" \
    "$(stage switch-chat "" "$switch_chat")" model-switch
switch_responses='{"model":"switch-target","input":[
 {"type":"message","role":"user","content":[{"type":"input_text","text":"one"}]},
 {"type":"message","role":"assistant","content":[{"type":"output_text","text":"first reply"}]},
 {"type":"message","role":"user","content":[{"type":"input_text","text":"two"}]}]}'
exhibits "model-switch accepts switch-target with a Responses assistant input item" \
    "$(stage switch-responses "" "$switch_responses")" model-switch
denies "model-switch refuses switch-target with no earlier reply" \
    "$(stage switch-no-history "" '{"model":"switch-target","messages":[{"role":"user","content":"one"}]}')" \
    model-switch "no messages turn has role assistant"
denies "model-switch refuses a Responses body with no earlier reply" \
    "$(stage switch-responses-no-history "" \
        '{"model":"switch-target","input":[{"type":"message","role":"user","content":"one"}]}')" \
    model-switch "no input turn has role assistant"
denies "model-switch refuses history on the first model" \
    "$(stage switch-from "" "${switch_chat/switch-target/switch-from}")" \
    model-switch "not 'switch-target'"
denies "model-switch refuses history with no model" \
    "$(stage switch-no-model "" '{"messages":[{"role":"user","content":"one"},{"role":"assistant","content":"r"}]}')" \
    model-switch "not 'switch-target'"

# --- the shared classification set ------------------------------------
# The structural lines the three structural predicates are asserted
# against, so an implementation of them cannot drift unnoticed from what a
# shape means. Both sides read the set: the Python predicates here, and the
# Rust reference logic in the routectl-cli test suite.

# The header is the comment block ahead of the first record, read as such
# rather than as a fixed line count: a needle pinned to `head -N` passes or
# fails on where the sentence sits rather than on whether it is there.
class_header="$(sed -n '/^[^#]/q;p' "$CLASSIFICATION")"
if grep -qF "baseline, thinking," <<<"$class_header"; then
    echo "PASS: the classification set states its three-predicate scope"
else
    fail "the classification set header does not state which predicates it covers"
fi
# The header must NAME both consumers. A reader who cannot tell which side
# reads the file cannot tell a checked divergence from an undetected one,
# and the Rust half is the only thing that makes this set a cross-check
# rather than a Python self-test.
if grep -qF "wire_pattern_weld.rs" <<<"$class_header"; then
    echo "PASS: the classification set header names its Rust consumer"
else
    fail "the classification set header does not name the Rust consumer"
fi
if grep -qF "drivers.test.sh" <<<"$class_header"; then
    echo "PASS: the classification set header names its Python consumer"
else
    fail "the classification set header does not name the Python consumer"
fi

class_records=0
class_wrong=0
while IFS=$'\t' read -r yes no line; do
    case "$yes" in ''|'#'*) continue ;; esac
    class_records=$((class_records + 1))
    if [ "$yes" = "-" ] && [ "$no" = "-" ]; then
        class_wrong=$((class_wrong + 1))
        echo "  record asserts nothing: $line"
        continue
    fi
    for pattern in ${yes//,/ }; do
        [ "$pattern" = "-" ] && continue
        if ! printf '%s' "$line" | python3 "$VERIFIER" --structural-line "$pattern" 2>/dev/null; then
            class_wrong=$((class_wrong + 1))
            echo "  record claims $pattern but the predicate refuses it: $line"
        fi
    done
    for pattern in ${no//,/ }; do
        [ "$pattern" = "-" ] && continue
        if printf '%s' "$line" | python3 "$VERIFIER" --structural-line "$pattern" 2>/dev/null; then
            class_wrong=$((class_wrong + 1))
            echo "  record denies $pattern but the predicate accepts it: $line"
        fi
    done
done <"$CLASSIFICATION"
check "every classification record matches the predicate that reads it" "0" "$class_wrong"
if [ "$class_records" -ge 8 ]; then
    echo "PASS: the classification set holds $class_records records"
else
    fail "the classification set holds only $class_records records"
fi

# The set is scoped to the structural predicates, and the mode that reads
# it refuses a body-census pattern rather than answering "no" -- a census
# question a line cannot decide is the wrong question, not a rejection.
for pattern in tool-use-multiturn large-context mcp-tools effort model-switch; do
    out="$(printf '%s' "$(s_line ingress 0 disabled 0)" |
        python3 "$VERIFIER" --structural-line "$pattern" 2>&1)" && rc=0 || rc=$?
    if [ "$rc" = 0 ]; then
        fail "a structural line satisfied the body-census pattern $pattern"
    elif ! grep -qF "is not decided by a structural line" <<<"$out"; then
        fail "the $pattern census was refused for the wrong reason: $out"
    else
        echo "PASS: a structural line cannot classify the $pattern census"
    fi
done
unset out rc

rm -rf "$pat"

# ---------------------------------------------------------------------
# Part 1c: the ingress-dialect vocabulary
# ---------------------------------------------------------------------
# The closed set the expected-ingress pin is validated against, at all
# three enforcement points. It is a REPLICA of what `IngressAdapter::id()`
# returns, because the rig runs in throwaway trees that carry scripts/ and
# no crates/ -- so a weld to the real source is the only thing keeping the
# copy honest. A drifted replica refuses a dialect this build parses, or
# accepts one it does not.

mapfile -t DECLARED_INGRESS_KINDS < <(
    sed -n '/^# --- BEGIN INGRESS_KINDS ---$/,/^# --- END INGRESS_KINDS ---$/p' \
        "$INGRESS_KINDS" | sed -n 's/^ *"\([^"]*\)" *$/\1/p'
)
check "the vocabulary parses to a non-empty set" "1" \
    "$([ "${#DECLARED_INGRESS_KINDS[@]}" -gt 0 ] && echo 1 || echo 0)"

# The weld. Guarded on the crates tree's presence -- this suite also runs
# from a scripts-only checkout, where there is nothing to weld to.
ingress_src_dir="$ROOT/crates/routectl-cli/src/ingress"
if [ -d "$ingress_src_dir" ]; then
    real_ingress_kinds="$(grep -rhA1 -- "fn id(&self) -> &'static str {" "$ingress_src_dir" |
        sed -n 's/^ *"\([a-z0-9-]\+\)" *$/\1/p' | sort -u | tr '\n' ' ')"
    check "the source-derived ingress set is non-empty" "1" \
        "$([ -n "$real_ingress_kinds" ] && echo 1 || echo 0)"
    check "the declared vocabulary equals the adapters' own id() set" \
        "$real_ingress_kinds" \
        "$(printf '%s\n' "${DECLARED_INGRESS_KINDS[@]}" | sort -u | tr '\n' ' ')"
    unset real_ingress_kinds
else
    echo "PASS: no crates tree in this checkout; the ingress vocabulary weld is not asserted"
fi
unset ingress_src_dir

# The membership predicate, exercised through the library itself so the
# assertions are about the code the three scripts call and not about a
# re-implementation. The EMPTY string is deliberately not a member: empty
# means "the capture did not observe the dialect" everywhere else in the
# schema, and a pin is a statement about what a run expects -- so treating
# it as a wildcard would make the whole gate satisfiable by an unobserved
# capture.
(
    # shellcheck source=scripts/drivers/lib/ingress_kinds.sh
    . "$INGRESS_KINDS"
    fails=0
    for kind in "${DECLARED_INGRESS_KINDS[@]}"; do
        if ingress_kind_is_known "$kind"; then
            echo "PASS: '$kind' is recognized as a vocabulary member"
        else
            echo "FAIL: declared member '$kind' is not recognized by the predicate"
            fails=$((fails + 1))
        fi
        if grep -qF -- "$kind" <<<"$(ingress_kinds_list)"; then
            echo "PASS: the refusal list names '$kind'"
        else
            echo "FAIL: the refusal list omits declared member '$kind'"
            fails=$((fails + 1))
        fi
    done
    # `anthropic-api` is the trap spelling: a real token in the LANE
    # vocabulary and in no ingress one, so a predicate keyed on a substring
    # or on the lane set would accept it.
    for reject in "" "anthropic-api" "openai-compat" "bedrock" "ANTHROPIC"; do
        if ingress_kind_is_known "$reject"; then
            echo "FAIL: '$reject' was accepted as an ingress dialect"
            fails=$((fails + 1))
        else
            echo "PASS: '${reject:-<empty>}' is refused as an ingress dialect"
        fi
    done
    exit "$fails"
) || fails=$((fails + $?))
# ---------------------------------------------------------------------
# Part 1d: the client-version comparator
# ---------------------------------------------------------------------
# A fixture carries TWO statements of one client's version: the wire value
# parsed from the client-controlled `user-agent`, and the binary-side value
# the driver read off the running client. This is the code that decides
# whether they agree, and the promotion gates refuse a DISAGREEMENT.
#
# Every leg drives the comparator directly on a pair of strings, so a
# verdict can only be attributed to the pair -- a fixture-level assertion
# alone could not distinguish a real comparison from one that always agrees.

# Exit codes, as the comparator's own docstring defines them. Named here
# because three distinct non-zero verdicts is exactly the distinction a
# blanket non-zero assertion would erase.
CV_AGREE=0
CV_DISAGREE=1
CV_NOT_COMPARABLE=3

cv_verdict() {
    local rc=0
    python3 "$CLIENT_VERSION" --compare "$1" "$2" >/dev/null 2>&1 || rc=$?
    printf '%s\n' "$rc"
}

cv_check() {
    local label="$1" expected="$2" binary="$3" wire="$4"
    check "$label" "$expected" "$(cv_verdict "$binary" "$wire")"
}

# The REAL spellings, which differ by construction: a binary prints a human
# line, the rig extracts a bare token out of `claude-cli/<v> (external,
# cli)`. A string comparison would call this pair a disagreement and refuse
# every genuine capture, so this leg is what pins the comparison to tokens.
cv_check "the real binary line and the real wire token agree" \
    "$CV_AGREE" "2.1.246 (Claude Code)" "2.1.246"
cv_check "a differently-decorated binary line still agrees" \
    "$CV_AGREE" "codex-cli 0.151.0" "0.151.0"
cv_check "identical bare tokens agree" "$CV_AGREE" "2.1.246" "2.1.246"

# The defect the gate exists for: a client that auto-updated mid-run reports
# one version off the binary and another on the wire.
cv_check "a mid-run update is a DISAGREEMENT" \
    "$CV_DISAGREE" "2.1.247 (Claude Code)" "2.1.246"
cv_check "a major-version difference is a DISAGREEMENT" \
    "$CV_DISAGREE" "3.0.0" "2.1.246"

# A version-shaped token must not be satisfied by a coincidental substring
# on either side, in both directions.
cv_check "a longer token is not matched by a shorter prefix of it" \
    "$CV_DISAGREE" "2.1.24" "2.1.246"
cv_check "a shorter token is not matched by a longer one containing it" \
    "$CV_DISAGREE" "2.1.246" "2.1.24"

# Absence is NOT COMPARABLE, and the two sides are checked separately: a
# comparator that only handled one empty side would read the other as a
# disagreement and refuse a live-box capture.
cv_check "an absent binary version is not comparable" \
    "$CV_NOT_COMPARABLE" "" "2.1.246"
cv_check "an absent wire version is not comparable" \
    "$CV_NOT_COMPARABLE" "2.1.246 (Claude Code)" ""
cv_check "both absent is not comparable" "$CV_NOT_COMPARABLE" "" ""

# A version line that carries no dotted-numeric token has said nothing to
# contradict, so it is not comparable rather than a disagreement. Refusing
# it would refuse the client instead of the contradiction.
cv_check "a word-only version line is not comparable" \
    "$CV_NOT_COMPARABLE" "development build" "2.1.246"
cv_check "a lone major is not read as a version token" \
    "$CV_NOT_COMPARABLE" "7" "2.1.246"

# A prerelease suffix reduces the same way on both sides, because the
# reduction is one function applied twice.
cv_check "a prerelease suffix does not manufacture a disagreement" \
    "$CV_AGREE" "2.1.246-beta.1 (Claude Code)" "2.1.246-beta.1"

# A DISAGREEMENT must name both readings: a refusal that printed neither
# sends whoever hit it back to the fixture to find out what disagreed.
cv_reason="$(python3 "$CLIENT_VERSION" --compare "2.1.247" "2.1.246" 2>&1 || true)"
for needle in 2.1.247 2.1.246; do
    if grep -qF -- "$needle" <<<"$cv_reason"; then
        echo "PASS: the disagreement names the reading '$needle'"
    else
        fail "the disagreement did not name the reading '$needle': $cv_reason"
    fi
done

# A usage error is its OWN code, distinct from every verdict above: a caller
# that invoked the comparator wrong must not read the answer as agreement.
cv_usage_rc=0
python3 "$CLIENT_VERSION" 2.1.246 2.1.246 >/dev/null 2>&1 || cv_usage_rc=$?
check "a missing --compare is a usage error, not a verdict" "2" "$cv_usage_rc"

# ---------------------------------------------------------------------
# Part 1e: the stub MCP server
# ---------------------------------------------------------------------
# stub_mcp.py is what makes the mcp-tools wire pattern an image-change-free
# addition: it must stay stdlib-only, offline, and byte-for-byte
# deterministic, or a capture built on it would carry the same evidence
# problems this suite exists to keep out of the corpus.

STUB_MCP="$DRIVERS/stub_mcp.py"

stray_imports="$(grep -E '^(import|from) ' "$STUB_MCP" | grep -vE '^import (json|sys)$' || true)"
if [ -z "$stray_imports" ]; then
    echo "PASS: stub_mcp.py imports only the standard library"
else
    fail "stub_mcp.py imports something beyond json/sys: $stray_imports"
fi

if grep -qE 'socket|urllib|http\.client|requests' "$STUB_MCP"; then
    fail "stub_mcp.py references a networking module by name"
else
    echo "PASS: stub_mcp.py names no networking module"
fi

# One JSON-RPC line per request, fed and drained over a real pipe -- the
# actual transport a client uses, not a function call into the module.
mcp_probe() {
    python3 - "$STUB_MCP" <<'PY'
import json
import subprocess
import sys

proc = subprocess.Popen(
    [sys.executable, sys.argv[1]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    text=True,
)


def send(msg):
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()


def recv():
    return json.loads(proc.stdout.readline())


send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
init = recv()
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
listed = recv()
send(
    {
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "add", "arguments": {"a": 17, "b": 25}},
    }
)
called = recv()
proc.stdin.close()
rc = proc.wait(timeout=5)

print(json.dumps({"init": init, "listed": listed, "called": called, "rc": rc}))
PY
}

mcp_run_a="$(mcp_probe)"
mcp_run_b="$(mcp_probe)"
check "two independent stub MCP runs answer byte-for-byte identically" \
    "$mcp_run_a" "$mcp_run_b"

if [ -z "$mcp_run_a" ]; then
    fail "the stub MCP server produced no output to check"
else
    if grep -qF '"protocolVersion"' <<<"$mcp_run_a"; then
        echo "PASS: initialize answers with a protocol version"
    else
        fail "initialize did not answer with a protocol version"
    fi
    offered="$(printf '%s' "$mcp_run_a" | python3 -c '
import json, sys
doc = json.load(sys.stdin)
names = sorted(t["name"] for t in doc["listed"]["result"]["tools"])
print(",".join(names))
')"
    check "tools/list offers exactly the two static tools" "add,echo" "$offered"
    sum_text="$(printf '%s' "$mcp_run_a" | python3 -c '
import json, sys
doc = json.load(sys.stdin)
print(doc["called"]["result"]["content"][0]["text"])
')"
    check "tools/call add(17, 25) answers deterministically" "42" "$sum_text"
    exit_code="$(printf '%s' "$mcp_run_a" | python3 -c '
import json, sys
print(json.load(sys.stdin)["rc"])
')"
    check "the stub exits on its own once the client closes stdin" "0" "$exit_code"
fi

# The predicate names the server's tools, and the drivers name the server:
# both are copies of stub_mcp.py and lib/mcp.sh.
check "the predicate's MCP tool names are the ones the drivers' server offers" \
    "$(bash -c 'DRIVERS_DIR="$1"; . "$1/lib/mcp.sh"; printf "mcp__%s" "$DRIVER_MCP_SERVER"' _ "$DRIVERS") add,echo" \
    "$(python3 -B -c '
import sys
sys.path[:0] = [sys.argv[1], sys.argv[1] + "/lib"]
import stub_mcp, verify_pattern
served = sorted(t["name"] for t in stub_mcp.TOOLS)
known = sorted(verify_pattern.MCP_TOOLS)
print(verify_pattern.MCP_NAMESPACE, ",".join(known) if known == served else f"{known} != {served}")
' "$DRIVERS")"

# ---------------------------------------------------------------------
# Part 2: driver hygiene, asserted on the committed files
# ---------------------------------------------------------------------

for driver in "${DRIVER_FILES[@]}" "${DRIVER_LIBS[@]}"; do
    if bash -n "$driver" 2>/dev/null; then
        echo "PASS: $(basename "$driver") parses"
    else
        fail "$(basename "$driver") is not syntactically valid bash"
        bash -n "$driver"
    fi
done

# The script's CODE, comments stripped: the drivers' own headers explain at
# length why they must NOT dispatch on a harness, so a whole-file grep
# would fire on the explanation.
code_lines() {
    sed 's/#.*$//' "$1"
}

# ONE FILE PER HARNESS. A dispatch statement is the drift surface the
# layout exists to avoid, and it cannot degrade an undrivable harness to
# "no file" -- a dead branch still reads as coverage.
dispatch_re='case[[:space:]]+"?\$\{?(harness|HARNESS|client|CLIENT)'
for driver in "${DRIVER_FILES[@]}" "${DRIVER_LIBS[@]}"; do
    if grep -qE "$dispatch_re" <(code_lines "$driver"); then
        fail "$(basename "$driver") dispatches on a harness variable"
    else
        echo "PASS: $(basename "$driver") carries no harness dispatch"
    fi
done

# No real home path in tracked driver or case content. A driven client
# reads its cwd back into request bodies, and the scrub gate refuses a
# fixture carrying one -- but a path baked into a committed script would
# be refused at the landing gate on every future run instead of here.
home_re='/home/[a-z]'
home_hits=0
while IFS= read -r hit; do
    case "$hit" in
        *"/home/user"*) ;;
        *) home_hits=$((home_hits + 1)); echo "  offending line: $hit" ;;
    esac
done < <(grep -rnE "$home_re" "$DRIVERS" 2>/dev/null)
check "no driver or case references a real home path" "0" "$home_hits"

# No curl-based synthetic stand-in for a client. A hand-rolled request
# proves nothing about a CLIENT's wire shape, which is the whole point of
# a driver corpus -- and the drivers legitimately curl /health, so the
# assertion is about a POSTED body, not about curl.
if grep -qE 'curl[^|]*(-X[[:space:]]*POST|--data|-d[[:space:]])' \
    <(for f in "${DRIVER_FILES[@]}" "${DRIVER_LIBS[@]}"; do
          code_lines "$f"
      done); then
    fail "a driver posts a hand-built request instead of driving a client"
else
    echo "PASS: no driver posts a synthetic stand-in request"
fi

# Positive control for the three greps above. Without it a broken pattern
# or a mistyped path would read as three clean passes.
control="$(mktemp)"
printf 'case "$harness" in claude) ;; esac\ncd /home/someone/work\ncurl -X POST http://x -d @body.json\n{"command": "run-me"}\n' >"$control"
control_hits=0
for pattern in "$dispatch_re" "$home_re" 'curl[^|]*(-X[[:space:]]*POST|--data|-d[[:space:]])' "$invocation_re"; do
    if grep -qE "$pattern" "$control"; then
        control_hits=$((control_hits + 1))
    fi
done
check "the hygiene greps fire on a file that does contain them" "4" "$control_hits"
rm -f "$control"

# The runner's own live-daemon guards apply to a driver too: a driver runs
# on a box where a real routectl serves the operator's own traffic.
for driver in "${DRIVER_FILES[@]}" "${DRIVER_LIBS[@]}"; do
    if grep -qE 'pkill|killall|9100|usage\.db' <(code_lines "$driver"); then
        fail "$(basename "$driver") names the live daemon or kills by name"
    else
        echo "PASS: $(basename "$driver") names nothing the live daemon owns"
    fi
done

# NO DRIVER READS THE EXPECTED-INGRESS PIN, and that is the layering, not
# an omission. The pin belongs to the (driver, lane) pairing the CALLER
# chose; the rig is the enforcer, and it reads the value from the same
# environment. A driver that consulted it could only decide whether to
# refuse a run it has no other reason to doubt -- further from the traced
# evidence than the rig already is -- and a driver that BRANCHED on it
# would be the harness dispatch this layout exists to forbid, wearing a
# different variable name.
for driver in "${DRIVER_FILES[@]}" "${DRIVER_LIBS[@]}"; do
    if grep -qF 'ROUTECTL_FIXTURE_EXPECTED_INGRESS' <(code_lines "$driver"); then
        fail "$(basename "$driver") reads the expected-ingress pin; the rig owns that check"
    else
        echo "PASS: $(basename "$driver") leaves the expected-ingress check to the rig"
    fi
done

# Positive control for that grep: it must fire on a file that DOES read the
# pin, or four clean passes prove nothing. The rig is the real such file.
if grep -qF 'ROUTECTL_FIXTURE_EXPECTED_INGRESS' <(code_lines "$RIG"); then
    echo "PASS: the expected-ingress grep fires on the rig, which does read the pin"
else
    fail "the expected-ingress grep matches nothing in the rig, so its absence proves nothing"
fi
# EVERY driver brakes the client's auto-updater. A client that updates
# itself mid-run moves the one value the corpus reads as its decay clock,
# and it lands a capture whose binary-side and wire versions disagree --
# which the promotion gate refuses, so an unbraked driver produces
# unpromotable fixtures rather than merely noisy ones. Asserted over the
# whole driver set rather than per file: a per-file check is a special case
# of this, and it would keep passing while a fourth driver shipped with no
# brake, which is exactly how the gap this closes was introduced.
for driver in "${DRIVER_FILES[@]}"; do
    if grep -qE '^[[:space:]]*export[[:space:]]+DISABLE_AUTOUPDATER=' \
        <(code_lines "$driver"); then
        echo "PASS: $(basename "$driver") exports the updater brake"
    else
        fail "$(basename "$driver") exports no DISABLE_AUTOUPDATER; its client can update mid-run"
    fi
done

# The run record's basename is spelled in TWO files: the driver library
# writes it, the runner reads `version=` back out of it after the driver
# exits. Neither sources the other, so a drift in the spelling would leave
# the runner reading a file nobody writes -- silently forwarding an empty
# binary-side version and restoring the unchecked-user-agent state.
lib_record="$(sed -n 's/^DRIVER_CLIENT_RECORD="\(.*\)"$/\1/p' "$DRIVERS/lib/common.sh")"
runner_record="$(sed -n 's|^CLIENT_RECORD="\$RUN/\(.*\)"$|\1|p' "$ROOT/scripts/capture_driver.sh")"
check "the run record's basename is non-empty in the driver library" \
    "1" "$([ -n "$lib_record" ] && echo 1 || echo 0)"
check "the runner reads the same run-record basename the library writes" \
    "$lib_record" "$runner_record"

# The daemon's trace is likewise named by the runner and read by lib/mcp.sh.
check "the drivers read the trace the runner writes" \
    "$(sed -n 's|^TRACE="\$RUN/\(.*\)"$|\1|p' "$ROOT/scripts/capture_driver.sh")" \
    "$(sed -n 's/^DRIVER_TRACE_RECORD="\(.*\)"$/\1/p' "$DRIVERS/lib/mcp.sh")"

# EVERY DRIVER RECORDS ITS OWN BASENAME as the client name. The runner
# forwards that name as the driver token of the landing key
# `<lane>/<case>__<driver>__<lane config stem>` and hashes
# `scripts/drivers/<name>.sh` into `client_config_sha`, so two scripts
# recording one name would land on one key under one script's hash. A
# driver that delegates to external-agent-cli.sh names itself through the
# export it hands over; the delegate's own name is its default.
recorded_client_name() {
    local code name
    code="$(code_lines "$1")"
    name="$(printf '%s\n' "$code" |
        sed -n 's/^[[:space:]]*export[[:space:]]\{1,\}ROUTECTL_DRIVER_AGENT_NAME="\{0,1\}\([^"[:space:]]*\)"\{0,1\}[[:space:]]*$/\1/p')"
    if [ -z "$name" ]; then
        name="$(printf '%s\n' "$code" |
            sed -n 's/^[[:space:]]*driver_record_client[[:space:]]\{1,\}\([^[:space:]]*\).*/\1/p')"
    fi
    if [ "$name" = '"$AGENT_NAME"' ]; then
        name="$(printf '%s\n' "$code" |
            sed -n 's/.*\${ROUTECTL_DRIVER_AGENT_NAME:-\([^}]*\)}.*/\1/p')"
    fi
    printf '%s\n' "$name" | tr '\n' ' ' | sed 's/ $//'
}
for driver in "${DRIVER_FILES[@]}"; do
    check "$(basename "$driver"): the recorded client name is the script's basename" \
        "$(basename "$driver" .sh)" "$(recorded_client_name "$driver")"
done

# ---------------------------------------------------------------------
# Fixtures for the end-to-end cases
# ---------------------------------------------------------------------

# The canned trace the stub daemon emits on stderr: a complete non-stream
# request carrying BOTH request-side structural summaries, which driver
# mode requires before it will land a fixture. The user-agent is what the
# rig parses `meta.client.version` out of, so the version this trace
# carries is the one a landed fixture must report. Every value is
# synthetic.
#
# `kind` and `id` differ per direction, as the emitter writes them: the
# ingress call site passes the ingress dialect token, the outgoing one the
# provider kind and configured provider id. The `baseline` predicate scopes
# itself to the Anthropic dialect off the ingress line's `id`, so reusing
# the outgoing spelling on both lines would be refused.
canned_trace() {
    local id="019eab77-0000-4000-8000-0000000000e2"
    local span="request{method=POST path=/v1/messages request_id=$id}"
    local target=$'\x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m'
    local fields='model=claude-sonnet-4-5 max_tokens=64 thinking_shape=disabled output_config_effort= tool_choice_shape= cache_control_count=0 messages_len=2 tools_len=0 anthropic_beta= provider_extras_keys= stream=false'
    local structural="kind=\"ingress\" id=\"anthropic\" $fields"
    local structural_out="kind=\"anthropic\" id=\"anthropic-api:anthropic\" $fields"
    cat <<TRACE
2026-08-26T10:00:00.000000Z TRACE $span:messages{ingress="anthropic"}: $target ingress request body ingress="anthropic" body={"model":"claude-sonnet-4-5"}
2026-08-26T10:00:00.100000Z TRACE $span:complete_with_options{alias=my-alias}:complete{provider=anthropic:p model=claude-sonnet-4-5}: $target outgoing request body provider_kind="anthropic" provider=p body={"model":"claude-sonnet-4-5"}
2026-08-26T10:00:00.200000Z TRACE $span: $target upstream success body provider_kind="anthropic" provider=p body={"id":"msg_1"}
2026-08-26T10:00:00.300000Z TRACE $span: $target egress response body ingress="anthropic" body={"id":"msg_1"}
2026-08-26T10:00:00.010000Z TRACE $span: $target ingress request headers direction="ingress" headers=[["user-agent","claude-cli/9.9.9 (external, cli)"],["content-type","application/json"]]
2026-08-26T10:00:00.110000Z TRACE $span: $target outgoing request headers direction="outgoing" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.210000Z TRACE $span: $target upstream response headers direction="upstream" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.310000Z TRACE $span: $target egress response headers direction="egress" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.400000Z TRACE $span: $target structural summary direction="ingress" $structural
2026-08-26T10:00:00.500000Z TRACE $span: $target structural summary direction="outgoing" $structural_out
TRACE
}

# A canned trace whose ingress body carries a tool-call turn AND a later
# turn carrying its result, with a tools array on the structural line: the
# shape a `tool-use-multiturn` case claims, which the rig's promotion gate
# now verifies against the recorded claim.
canned_trace_tools() {
    local body='{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"list the files"},{"role":"assistant","content":[{"type":"tool_use","id":"toolu_01","name":"Bash","input":{"command":"ls"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01","content":"notes.txt"}]}]}'
    canned_trace |
        sed "s|ingress request body ingress=\"anthropic\" body={\"model\":\"claude-sonnet-4-5\"}|ingress request body ingress=\"anthropic\" body=$body|" |
        sed 's/tools_len=0/tools_len=16/'
}

# A canned trace shaped like the Responses ingress dialect codex.sh drives:
# a `/v1/responses` ingress body carrying an `input` array with a
# `function_call` item and a LATER `function_call_output` item -- the
# Responses spelling of the same `tool-use-multiturn` census as
# canned_trace_tools() above, per verify_pattern.py's `_turn_list()`/
# `_tool_use_multiturn()`. The user-agent's bare version token (9.9.9)
# matches write_stub_client()'s default `--version` output so the landed
# fixture's wire-parsed and binary-recorded client versions agree.
canned_trace_openai_responses_tools() {
    local id="019eab77-0000-4000-8000-0000000000f3"
    local span="request{method=POST path=/v1/responses request_id=$id}"
    local target=$'\x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m'
    local body='{"model":"gpt-5","input":[{"role":"user","content":"list the files"},{"type":"function_call","call_id":"call_01","name":"Bash","arguments":"{\"command\":\"ls\"}"},{"type":"function_call_output","call_id":"call_01","output":"notes.txt"}]}'
    local fields='model=gpt-5 max_tokens=64 thinking_shape= output_config_effort= tool_choice_shape= cache_control_count=0 messages_len=3 tools_len=16 anthropic_beta= provider_extras_keys= stream=false'
    local structural="kind=\"ingress\" id=\"openai-responses\" $fields"
    local structural_out="kind=\"openai-responses\" id=\"openai-responses:codex\" $fields"
    cat <<TRACE
2026-08-26T10:00:00.000000Z TRACE $span:messages{ingress="openai-responses"}: $target ingress request body ingress="openai-responses" body=$body
2026-08-26T10:00:00.100000Z TRACE $span:complete_with_options{alias=my-alias}:complete{provider=codex:p model=gpt-5}: $target outgoing request body provider_kind="openai-responses" provider=p body={"model":"gpt-5"}
2026-08-26T10:00:00.200000Z TRACE $span: $target upstream success body provider_kind="openai-responses" provider=p body={"id":"resp_1"}
2026-08-26T10:00:00.300000Z TRACE $span: $target egress response body ingress="openai-responses" body={"id":"resp_1"}
2026-08-26T10:00:00.010000Z TRACE $span: $target ingress request headers direction="ingress" headers=[["user-agent","codex_cli_rs/9.9.9"],["content-type","application/json"]]
2026-08-26T10:00:00.110000Z TRACE $span: $target outgoing request headers direction="outgoing" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.210000Z TRACE $span: $target upstream response headers direction="upstream" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.310000Z TRACE $span: $target egress response headers direction="egress" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.400000Z TRACE $span: $target structural summary direction="ingress" $structural
2026-08-26T10:00:00.500000Z TRACE $span: $target structural summary direction="outgoing" $structural_out
TRACE
}

# The chat-completions twin of the trace above, the dialect hermes-chat.sh
# drives: a `/v1/chat/completions` ingress body whose `messages` carry an
# assistant `tool_calls` turn and a LATER `role: "tool"` turn -- the
# chat spelling of the same `tool-use-multiturn` census -- egressing on
# the openai-compat lane.
canned_trace_openai_chat_tools() {
    local id="019eab77-0000-4000-8000-0000000000f4"
    local span="request{method=POST path=/v1/chat/completions request_id=$id}"
    local target=$'\x1b[2mroutectl_core::log_safe\x1b[0m\x1b[2m:\x1b[0m'
    local body='{"model":"gpt-4o","messages":[{"role":"user","content":"list the files"},{"role":"assistant","tool_calls":[{"id":"call_01","type":"function","function":{"name":"Bash","arguments":"{\"command\":\"ls\"}"}}]},{"role":"tool","tool_call_id":"call_01","content":"notes.txt"}]}'
    local fields='model=gpt-4o max_tokens=64 thinking_shape= output_config_effort= tool_choice_shape= cache_control_count=0 messages_len=3 tools_len=16 anthropic_beta= provider_extras_keys= stream=false'
    local structural="kind=\"ingress\" id=\"openai\" $fields"
    local structural_out="kind=\"openai-compat\" id=\"openai-compat:openai\" $fields"
    cat <<TRACE
2026-08-26T10:00:00.000000Z TRACE $span:chat_completions{ingress="openai"}: $target ingress request body ingress="openai" body=$body
2026-08-26T10:00:00.100000Z TRACE $span:complete_with_options{alias=my-alias}:complete{provider=openai:p model=gpt-4o}: $target outgoing request body provider_kind="openai-compat" provider=p body={"model":"gpt-4o"}
2026-08-26T10:00:00.200000Z TRACE $span: $target upstream success body provider_kind="openai-compat" provider=p body={"id":"chatcmpl_1"}
2026-08-26T10:00:00.300000Z TRACE $span: $target egress response body ingress="openai" body={"id":"chatcmpl_1"}
2026-08-26T10:00:00.010000Z TRACE $span: $target ingress request headers direction="ingress" headers=[["user-agent","OpenAI/9.9.9"],["content-type","application/json"]]
2026-08-26T10:00:00.110000Z TRACE $span: $target outgoing request headers direction="outgoing" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.210000Z TRACE $span: $target upstream response headers direction="upstream" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.310000Z TRACE $span: $target egress response headers direction="egress" headers=[["content-type","application/json"]]
2026-08-26T10:00:00.400000Z TRACE $span: $target structural summary direction="ingress" $structural
2026-08-26T10:00:00.500000Z TRACE $span: $target structural summary direction="outgoing" $structural_out
TRACE
}

# A canned trace whose ingress structural line carries an ACTIVE thinking
# block: the shape a `thinking` case claims.
canned_trace_thinking() {
    canned_trace | sed 's/thinking_shape=disabled/thinking_shape=enabled:8192/'
}

# The trace on stdin with its ingress request body replaced by `$1`.
with_ingress_body() {
    python3 -c '
import re, sys
body = sys.argv[1]
for line in sys.stdin:
    if "ingress request body ingress=" in line:
        line = re.sub(r" body=.*", lambda _: f" body={body}", line)
    sys.stdout.write(line)
' "$1"
}

# Canned traces of a session with the fixture MCP server connected, one per
# shape the drivers' clients send, as far as the stage in `$1` (mcp_body's;
# a finished round trip by default). The stub clients connect to no server,
# so the trace is what stands for what the session did.
canned_trace_mcp_search() {
    canned_trace | with_ingress_body "$(mcp_body search "${1:-finished}")"
}
canned_trace_mcp_messages() {
    canned_trace | with_ingress_body "$(mcp_body messages "${1:-finished}")"
}
canned_trace_mcp_chat() {
    canned_trace_openai_chat_tools | with_ingress_body "$(mcp_body chat "${1:-finished}")"
}
canned_trace_mcp_responses() {
    canned_trace_openai_responses_tools | with_ingress_body "$(mcp_body responses "${1:-finished}")"
}
canned_trace_mcp_codex() {
    canned_trace_openai_responses_tools | with_ingress_body "$(mcp_body additional "${1:-finished}")"
}

# A canned trace whose ingress structural line carries cache breakpoints:
# the shape a `cache-breakpoints` case claims.
canned_trace_cache_breakpoints() {
    canned_trace | sed 's/cache_control_count=0/cache_control_count=2/'
}

# Every canned trace above is a hand-written replica of the emitter's
# structural lines, so each is checked against the emitter's field shape
# and, where it stands for a structural-line pattern, against that
# pattern's predicate. The body-census traces claim nothing a structural
# line decides, so their lines are checked for shape alone.
replica_fails=0
assert_trace_replicas "canned_trace replica" baseline "$VERIFIER" "$EMITTER_SRC" \
    < <(canned_trace) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_thinking replica" thinking "$VERIFIER" "$EMITTER_SRC" \
    < <(canned_trace_thinking) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_cache_breakpoints replica" cache-breakpoints \
    "$VERIFIER" "$EMITTER_SRC" \
    < <(canned_trace_cache_breakpoints) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_tools replica" - "$VERIFIER" "$EMITTER_SRC" \
    < <(canned_trace_tools) || replica_fails=$((replica_fails + $?))
for mcp_trace in canned_trace_mcp_search canned_trace_mcp_messages canned_trace_mcp_chat canned_trace_mcp_responses \
    canned_trace_mcp_codex; do
    assert_trace_replicas "$mcp_trace replica" - "$VERIFIER" "$EMITTER_SRC" \
        < <("$mcp_trace") || replica_fails=$((replica_fails + $?))
done
assert_trace_replicas "canned_trace_openai_responses_tools replica" - "$VERIFIER" \
    "$EMITTER_SRC" \
    < <(canned_trace_openai_responses_tools) || replica_fails=$((replica_fails + $?))
assert_trace_replicas "canned_trace_openai_chat_tools replica" - "$VERIFIER" \
    "$EMITTER_SRC" \
    < <(canned_trace_openai_chat_tools) || replica_fails=$((replica_fails + $?))
fails=$((fails + replica_fails))
unset replica_fails

# The MITM seam header name, read out of the rig rather than restated so
# the two spellings cannot drift. The rig refuses to promote a front-proxy
# fixture whose captured ingress headers do not carry it -- an environment
# carrier states intent, this header is the evidence of transit.
SEAM_HEADER="$(sed -n 's/^MITM_SEAM_HEADER="\(.*\)"$/\1/p' "$RIG")"

# Add the seam header to a canned trace's captured ingress headers, so a
# front-proxy run in this suite lands the fixture it drove.
with_seam_header() {
    sed 's/\(ingress request headers direction="ingress" headers=\[\)/\1["'"$SEAM_HEADER"'","d41d8cd98f00b204e9800998ecf8427e"],/'
}

write_listener() {
    cat >"$1" <<'PY'
import http.server
import os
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

    # A POST is answered and its path appended to STUB_REQUEST_LOG, so a
    # test can see WHICH listener a client reached and on which route.
    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        if length:
            self.rfile.read(length)
        log = os.environ.get("STUB_REQUEST_LOG")
        if log:
            with open(log, "a", encoding="utf-8") as fh:
                fh.write(self.path + "\n")
        body = b"{}"
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


socketserver.TCPServer.allow_reuse_address = True
with socketserver.TCPServer(("127.0.0.1", int(sys.argv[1])), Handler) as srv:
    srv.serve_forever()
PY
}

# The stub `routectl`, same shape as the runner's own self-test uses:
# records its pid, emits the canned trace on stderr, then EXECs the
# listener so the pid the runner captured stays the pid holding the port.
# When the runner passes `--mitm-port` (front-proxy mode), the stub emits
# the structured MITM listening line the runner's readiness gate anchors
# on (with the ANSI escapes the real trace carries) and mints the CA
# under the run's XDG root exactly where the real daemon does at listener
# start, so the CA path the runner exports names a readable file.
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
if [ -r "${STUB_TRACE_FILE:-}" ]; then
    cat "$STUB_TRACE_FILE" >&2
fi
if [ -n "$mitm_port" ]; then
    printf '\033[2m2026-08-25T10:00:00.050000Z\033[0m \033[32m INFO\033[0m \033[2mroutectl_cli::server::serve\033[0m\033[2m:\033[0m MITM front-proxy listening \033[3maddr\033[0m\033[2m=\033[0m127.0.0.1:%s \033[3mmitm_host\033[0m\033[2m=\033[0mapi.anthropic.com\n' \
        "$mitm_port" >&2
    mkdir -p "$XDG_CONFIG_HOME/routectl/mitm-certs/current"
    printf -- '-----BEGIN CERTIFICATE-----\nc3R1Yg==\n-----END CERTIFICATE-----\n' \
        >"$XDG_CONFIG_HOME/routectl/mitm-certs/current/mitm-ca-cert.pem"
fi
exec python3 "$STUB_LISTENER" "$port"
SH
    chmod +x "$1"
}

# The stub CLIENT. Dumps its argv and the environment that decides which
# wire shape a real client would emit, APPENDING to a file outside the run
# workspace (the runner removes that workspace on exit, and a multi-turn
# driver invokes the client more than once).
#
# IT DRAINS STDIN, and that is load-bearing rather than incidental. The
# real clients read stdin; a driver whose turn loop lets the client inherit
# the loop's own stdin has the client swallow the remaining prompts, and a
# 2-turn case then runs ONE turn with every prompt concatenated. A stub
# that never read stdin could not exhibit that, so the "once per turn"
# assertion below passed against a stub incapable of failing it -- a
# vacuous negative. The drained byte count is recorded per invocation so
# the assertion can also see WHETHER anything was there to drain.
#
# `STUB_CLIENT_RC` makes it fail on demand, which is how the driver's own
# failure propagation is asserted. `STUB_CLIENT_VERSION` empty is how a
# client that cannot state its version is asserted. `STUB_CLIENT_LEAK_MCP`,
# when set to a needle, spawns a background process whose cmdline carries
# that needle, in a session of its own, and does NOT wait for it -- modeling
# a client that leaks its MCP stdio child instead of letting it die on exit,
# which is the one misbehavior the driver's post-run leak check exists to
# catch. The hermes and pi stubs honor it too.
# `STUB_CLIENT_HANG`, when set to a needle, makes the client drain stdin and
# then never exit, running under that needle as its own command line: the
# shape of an interactive session that outlives its `/exit`. It first
# prints `STUB_CLIENT_PLANT` (printf %b escapes) to its terminal, and writes
# every pid it leaves running to `STUB_CLIENT_PID_FILE`.
# `STUB_CLIENT_HANG_MODE` makes the hang hostile: `ignore-term` ignores
# TERM, HUP and INT; `grandchild` also leaves a child that moved into its
# own process group and ignores the same signals.
# `STUB_CLIENT_FORGE_SID`, when set to a pid, makes the client try to steer
# the driver's sweep onto that pid's session: it writes the pid into every
# file in the run directory that held one before, and into fd 9, the
# descriptor the session leader reported on.
write_stub_client() {
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
for arg in "$@"; do
    if [ "$arg" = "--version" ] || [ "$arg" = "-V" ]; then
        printf '%s\n' "${STUB_CLIENT_VERSION-9.9.9 (Stub Client)}"
        exit 0
    fi
done
if [ -n "${STUB_CLIENT_LEAK_MCP:-}" ]; then
    setsid bash -c 'exec -a "$1" sleep 30' _ "$STUB_CLIENT_LEAK_MCP" </dev/null >/dev/null 2>&1 &
    disown
fi
stdin_bytes="$(cat | wc -c | tr -d ' ')"
{
    printf 'invocation argv=%s\n' "$*"
    printf 'invocation stdin_bytes=%s\n' "$stdin_bytes"
    printf 'invocation base_url=%s\n' "${ANTHROPIC_BASE_URL:-}"
    printf 'invocation api_key_set=%s\n' "$([ -n "${ANTHROPIC_API_KEY:-}" ] && echo yes || echo no)"
    printf 'invocation bearer=%s\n' "${ANTHROPIC_AUTH_TOKEN:-}"
    printf 'invocation https_proxy=%s\n' "${HTTPS_PROXY:-}"
    printf 'invocation node_ca=%s\n' "${NODE_EXTRA_CA_CERTS:-}"
    printf 'invocation thinking_tokens=%s\n' "${MAX_THINKING_TOKENS-unset}"
    printf 'invocation thinking_disabled=%s\n' "${CLAUDE_CODE_DISABLE_THINKING-unset}"
    printf 'invocation caching_disabled=%s\n' "${DISABLE_PROMPT_CACHING-unset}"
    printf 'invocation cwd=%s\n' "$PWD"
    printf 'invocation home=%s\n' "$HOME"
    printf 'invocation shell=%s\n' "${SHELL-unset}"
    printf 'invocation codex_home=%s\n' "${CODEX_HOME-unset}"
    printf 'invocation notes_alpha=%s\n' "$([ -f notes-alpha.txt ] && echo yes || echo no)"
    printf 'invocation filler=%s\n' "$(ls filler-*.txt 2>/dev/null | wc -l)"
    printf 'invocation filler_max_bytes=%s\n' \
        "$(wc -c filler-*.txt 2>/dev/null | awk '$2!="total"{if($1>m)m=$1}END{print m+0}')"
    printf 'invocation filler_max_lines=%s\n' \
        "$(wc -l filler-*.txt 2>/dev/null | awk '$2!="total"{if($1>m)m=$1}END{print m+0}')"
    printf 'invocation table=%s\n' "$([ -f reference-table.txt ] && echo yes || echo no)"
} >>"$CLIENT_OUT"
if [ -n "${STUB_CLIENT_FORGE_SID:-}" ]; then
    printf '%s' "$STUB_CLIENT_FORGE_SID" >"$ROUTECTL_DRIVER_RUN/client-session.id" 2>/dev/null
    for forged in "$ROUTECTL_DRIVER_RUN"/pty.*/*; do
        [ -p "$forged" ] || [ -f "$forged" ] || continue
        timeout 1 sh -c 'printf "%s\n" "$1" >"$2"' _ "$STUB_CLIENT_FORGE_SID" "$forged" 2>/dev/null
    done
    { printf '%s\n' "$STUB_CLIENT_FORGE_SID" >&9; } 2>/dev/null
fi
if [ -n "${STUB_CLIENT_HANG:-}" ]; then
    [ -z "${STUB_CLIENT_PLANT:-}" ] || printf '%b' "$STUB_CLIENT_PLANT"
    case "${STUB_CLIENT_HANG_MODE:-}" in
        ignore-term)
            trap '' TERM HUP INT
            ;;
        grandchild)
            ( exec -a "$STUB_CLIENT_HANG" python3 -c '
import os, signal, time
os.setpgid(0, 0)
for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(sig, signal.SIG_IGN)
time.sleep(300)
' ) &
            printf '%s\n' "$!" >>"${STUB_CLIENT_PID_FILE:-/dev/null}"
            ;;
    esac
    printf '%s\n' "$$" >>"${STUB_CLIENT_PID_FILE:-/dev/null}"
    exec -a "$STUB_CLIENT_HANG" sleep 300
fi
exit "${STUB_CLIENT_RC:-0}"
SH
    chmod +x "$1"
}

# The stub HERMES, installed as `hermes` in a directory the tests put first
# on PATH -- the hermes drivers name no binary override, so PATH is their
# injection seam, and it also keeps any real hermes on the box from ever
# being reached by this suite.
#
# It models the parts of hermes the drivers depend on, verified against
# its argument parser and provider resolution:
#   * `-z PROMPT` runs one turn; `-c` resumes the most recent session and
#     FAILS when there is none; `--usage-file PATH` writes a JSON report
#     carrying the turn's `session_id`.
#   * `--provider anthropic` reaches `$ANTHROPIC_BASE_URL/v1/messages`.
#   * `--provider <name>` reaches the custom provider of that name in
#     `$HERMES_HOME/config.yaml`, on the route its `api_mode` selects,
#     authenticating with the variable its `key_env` names.
#   * The first-run setup gate: with no provider key or OPENAI_BASE_URL in
#     the environment and no `model.provider` / `model.base_url` /
#     `model.api_key` in the config, a turn prints the non-interactive
#     setup notice and exits 1 without sending anything. A `providers:`
#     entry alone does not pass it.
#   * `gateway stop` stops the gateway daemon of the current HERMES_HOME;
#     the stub records that HERMES_HOME as a `gateway_stop` line.
# It is deliberately HOSTILE in two places: an `OPENAI_BASE_URL` in its
# environment wins over the config, and a `HERMES_TUI_GATEWAY_URL` wins
# over everything (the real client hands the turn to that remote gateway).
# Those are inherited carriers the drivers must clear, so a driver that
# forgot one would send this stub's request to whatever the variable
# names -- which the decoy listener in the tests is there to see.
#
# Each turn REALLY posts to the endpoint it resolved, and the listener on
# the other end logs the path: which daemon a client reached is asserted
# from the daemon's side, not from what the client claims.
#
# Like the generic stub it DRAINS stdin, so the once-per-turn assertion
# can fail. `STUB_HERMES_NO_SESSION` makes it record no session id, the
# shape of a turn that left nothing for `-c` to resume.
# `STUB_HERMES_GATEWAY_MCP`, when set to a needle, makes the first turn leave
# a process running under it that only `gateway stop` ends: the real client's
# gateway daemon, not the turn, owns the MCP server.
# `STUB_HERMES_FIRST_STOP_FAILS` makes the first `gateway stop` of a run fail
# and stop nothing.
write_stub_hermes() {
    mkdir -p "$(dirname "$1")"
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
for arg in "$@"; do
    case "$arg" in
        --version|-V)
            printf '%s\n' "${STUB_CLIENT_VERSION-Hermes Agent v9.9.9 (stub)}"
            exit 0
            ;;
    esac
done
if [ "${1:-}" = gateway ] && [ "${2:-}" = stop ]; then
    printf 'gateway_stop hermes_home=%s argv=%s\n' "${HERMES_HOME:-}" "$*" >>"$CLIENT_OUT"
    if [ -n "${STUB_HERMES_FIRST_STOP_FAILS:-}" ] && [ ! -e "$HERMES_HOME/stub-stop-failed" ]; then
        : >"$HERMES_HOME/stub-stop-failed"
        exit 1
    fi
    if [ -s "$HERMES_HOME/stub-gateway-mcp.pid" ]; then
        kill "$(cat "$HERMES_HOME/stub-gateway-mcp.pid")"
        rm -f "$HERMES_HOME/stub-gateway-mcp.pid"
    fi
    exit "${STUB_HERMES_GATEWAY_STOP_RC:-0}"
fi
stdin_bytes="$(cat | wc -c | tr -d ' ')"
provider="" usage="" resume=no prev=""
for arg in "$@"; do
    case "$prev" in
        --provider) provider="$arg" ;;
        --usage-file) usage="$arg" ;;
    esac
    [ "$arg" = "-c" ] && resume=yes
    prev="$arg"
done
if [ -n "${STUB_CLIENT_LEAK_MCP:-}" ]; then
    setsid bash -c 'exec -a "$1" sleep 30' _ "$STUB_CLIENT_LEAK_MCP" </dev/null >/dev/null 2>&1 &
    disown
fi
if [ -n "${STUB_HERMES_GATEWAY_MCP:-}" ] && [ ! -s "$HERMES_HOME/stub-gateway-mcp.pid" ]; then
    setsid bash -c 'printf "%s" "$$" >"$2"; exec -a "$1" sleep 30' _ \
        "$STUB_HERMES_GATEWAY_MCP" "$HERMES_HOME/stub-gateway-mcp.pid" </dev/null >/dev/null 2>&1 &
    disown
fi
session_file="${HERMES_HOME:-$HOME/.hermes}/stub-last-session"
{
    printf 'invocation argv=%s\n' "$*"
    printf 'invocation stdin_bytes=%s\n' "$stdin_bytes"
    printf 'invocation home=%s\n' "$HOME"
    printf 'invocation hermes_home=%s\n' "${HERMES_HOME:-}"
    printf 'invocation cwd=%s\n' "$PWD"
    printf 'invocation notes_alpha=%s\n' "$([ -f notes-alpha.txt ] && echo yes || echo no)"
} >>"$CLIENT_OUT"
configured="$(python3 - "${HERMES_HOME:-}/config.yaml" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        model = json.load(fh).get("model")
except (OSError, ValueError, AttributeError):
    model = None
keys = ("provider", "base_url", "api_key")
print("yes" if isinstance(model, dict) and any(str(model.get(k) or "").strip() for k in keys) else "no")
PY
)"
if [ "$configured" != yes ] && [ -z "${OPENROUTER_API_KEY:-}${OPENAI_API_KEY:-}${ANTHROPIC_API_KEY:-}${ANTHROPIC_TOKEN:-}${OPENAI_BASE_URL:-}" ] &&
    [ -z "${HERMES_TUI_GATEWAY_URL:-}" ]; then
    echo "No interactive TTY detected for the first-run setup prompt." >&2
    exit 1
fi
if [ "$resume" = yes ] && [ ! -s "$session_file" ]; then
    echo "No previous CLI session to continue." >&2
    exit 1
fi
if [ -n "${HERMES_TUI_GATEWAY_URL:-}" ]; then
    target="$HERMES_TUI_GATEWAY_URL"
    key=""
elif [ "$provider" = anthropic ]; then
    target="${ANTHROPIC_BASE_URL:+$ANTHROPIC_BASE_URL/v1/messages}"
    key="${ANTHROPIC_API_KEY:-}"
elif [ -n "${OPENAI_BASE_URL:-}" ]; then
    target="$OPENAI_BASE_URL/chat/completions"
    key="${OPENAI_API_KEY:-}"
else
    resolved="$(python3 - "${HERMES_HOME:-}/config.yaml" "$provider" <<'PY'
import json
import os
import sys

routes = {"codex_responses": "/responses", "chat_completions": "/chat/completions"}
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        entry = json.load(fh)["providers"][sys.argv[2]]
    route = routes[entry["api_mode"]]
except (OSError, ValueError, KeyError, TypeError):
    sys.exit(0)
print(entry["base_url"] + route)
print(os.environ.get(entry.get("key_env", ""), ""))
PY
)"
    target="$(printf '%s\n' "$resolved" | sed -n 1p)"
    key="$(printf '%s\n' "$resolved" | sed -n 2p)"
fi
printf 'invocation target=%s\n' "$target" >>"$CLIENT_OUT"
printf 'invocation key=%s\n' "$key" >>"$CLIENT_OUT"
if [ -z "$target" ] || ! curl -fsS -m 5 -X POST -H 'content-type: application/json' \
    -d '{}' "$target" >/dev/null 2>&1; then
    echo "stub hermes: no reachable endpoint for provider '$provider'" >&2
    exit 7
fi
if [ -z "${STUB_HERMES_NO_SESSION:-}" ]; then
    count=$(( $(cat "$session_file" 2>/dev/null | wc -l) + 1 ))
    mkdir -p "$(dirname "$session_file")"
    printf 'stub-session-%s\n' "$count" >>"$session_file"
    session="\"stub-session-$count\""
else
    session=null
fi
if [ -n "$usage" ]; then
    printf '{"session_id": %s, "completed": true}\n' "$session" >"$usage"
fi
exit "${STUB_CLIENT_RC:-0}"
SH
    chmod +x "$1"
}

# The stub PI, installed as `pi` in a directory the tests put first on
# PATH -- the pi drivers name no binary override, so PATH is their
# injection seam, and it also keeps any real pi on the box from ever being
# reached by this suite.
#
# It models the parts of pi 1.1.0 the drivers depend on, verified against
# its argument parser, its models.json schema, and its provider and
# session resolution:
#   * `-p PROMPT` runs one turn; `-c` continues the most recent session
#     under `$PI_CODING_AGENT_DIR/sessions/<encoded cwd>/` and, with none,
#     SILENTLY starts a fresh one -- the behavior the drivers must guard.
#   * state lives under `$PI_CODING_AGENT_DIR`, default `$HOME/.pi/agent`.
#   * `--provider anthropic` reaches `<baseUrl>/v1/messages`, where baseUrl
#     is `providers.anthropic.baseUrl` from models.json or else pi's
#     HARDCODED upstream; ANTHROPIC_BASE_URL is never read.
#   * `--provider <name>` reaches the models.json custom provider of that
#     name, on the route its `api` selects.
#   * the key is models.json `apiKey` (a `$NAME` resolved from the env),
#     else the provider's own env var.
# A target that is not loopback is RECORDED and never contacted, so a
# driver that left pi on its hardcoded upstream fails here, offline.
#
# Each turn REALLY posts to the endpoint it resolved, and the listener on
# the other end logs the path. Like the generic stub it DRAINS stdin.
# `STUB_PI_NO_SESSION` makes a turn record no session file.
write_stub_pi() {
    mkdir -p "$(dirname "$1")"
    cat >"$1" <<'SH'
#!/usr/bin/env bash
set -u
for arg in "$@"; do
    case "$arg" in
        --version|-v)
            printf '%s\n' "${STUB_CLIENT_VERSION-9.9.9}"
            exit 0
            ;;
    esac
done
stdin_bytes="$(cat | wc -c | tr -d ' ')"
provider="" resume=no prev=""
for arg in "$@"; do
    [ "$prev" = --provider ] && provider="$arg"
    [ "$arg" = "-c" ] && resume=yes
    prev="$arg"
done
if [ -n "${STUB_CLIENT_LEAK_MCP:-}" ]; then
    setsid bash -c 'exec -a "$1" sleep 30' _ "$STUB_CLIENT_LEAK_MCP" </dev/null >/dev/null 2>&1 &
    disown
fi
agent_dir="${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}"
cwd_key="$(printf '%s' "$PWD" | sed 's|^/||; s|[/:]|-|g')"
session_dir="$agent_dir/sessions/--$cwd_key--"
resumed=no
if [ "$resume" = yes ] && ls "$session_dir"/*.jsonl >/dev/null 2>&1; then
    resumed=yes
fi
resolved="$(python3 - "$agent_dir/models.json" "$provider" <<'PY'
import json
import os
import re
import sys

routes = {"openai-responses": "/responses", "openai-completions": "/chat/completions"}
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        entry = json.load(fh)["providers"][sys.argv[2]]
except (OSError, ValueError, KeyError, TypeError):
    entry = {}
if sys.argv[2] == "anthropic":
    target = entry.get("baseUrl", "https://api.anthropic.com") + "/v1/messages"
    fallback = os.environ.get("ANTHROPIC_API_KEY", "")
elif entry.get("api") in routes and entry.get("baseUrl"):
    target = entry["baseUrl"] + routes[entry["api"]]
    fallback = ""
else:
    target = ""
    fallback = ""
key = entry.get("apiKey")
if isinstance(key, str):
    key = re.sub(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?", lambda m: os.environ.get(m.group(1), ""), key)
else:
    key = fallback
print(target)
print(entry.get("baseUrl", ""))
print(key)
PY
)"
target="$(printf '%s\n' "$resolved" | sed -n 1p)"
{
    printf 'invocation argv=%s\n' "$*"
    printf 'invocation stdin_bytes=%s\n' "$stdin_bytes"
    printf 'invocation home=%s\n' "$HOME"
    printf 'invocation agent_dir=%s\n' "$agent_dir"
    printf 'invocation cwd=%s\n' "$PWD"
    printf 'invocation resumed=%s\n' "$resumed"
    printf 'invocation anthropic_base_url=%s\n' "${ANTHROPIC_BASE_URL-unset}"
    printf 'invocation models_base_url=%s\n' "$(printf '%s\n' "$resolved" | sed -n 2p)"
    printf 'invocation target=%s\n' "$target"
    printf 'invocation key=%s\n' "$(printf '%s\n' "$resolved" | sed -n 3p)"
} >>"$CLIENT_OUT"
case "$target" in
    http://127.0.0.1:*) ;;
    *)
        echo "stub pi: refusing to contact non-loopback target '$target'" >&2
        exit 7
        ;;
esac
if ! curl -fsS -m 5 -X POST -H 'content-type: application/json' \
    -d '{}' "$target" >/dev/null 2>&1; then
    echo "stub pi: no reachable endpoint at '$target'" >&2
    exit 7
fi
if [ -z "${STUB_PI_NO_SESSION:-}" ]; then
    mkdir -p "$session_dir"
    printf '{"type":"message"}\n' >>"$session_dir/stub-session.jsonl"
fi
exit "${STUB_CLIENT_RC:-0}"
SH
    chmod +x "$1"
}

# A throwaway repo carrying the real runner, rig, scrub script, lane
# configs, and the whole real drivers tree, plus the two stubs.
make_work() {
    local work
    work="$(mktemp -d)"
    mkdir -p "$work/repo/scripts" "$work/repo/crates/routectl-cli/tests/fixtures" "$work/bin"
    cp "$RUNNER" "$work/repo/scripts/capture_driver.sh"
    cp "$RIG" "$work/repo/scripts/capture_fixtures.sh"
    cp "$SCRUB" "$work/repo/scripts/scrub-fixture.sh"
    cp -r "$DRIVERS" "$work/repo/scripts/drivers"
    printf '[workspace.package]\nversion = "9.9.9"\n' >"$work/repo/Cargo.toml"
    write_listener "$work/bin/listener.py"
    write_stub_routectl "$work/bin/routectl-stub"
    write_stub_client "$work/bin/client-stub"
    write_stub_hermes "$work/hermes-bin/hermes"
    write_stub_pi "$work/pi-bin/pi"
    canned_trace >"$work/canned-trace.log"
    printf '%s\n' "$work"
}

free_port() {
    local candidate i=0
    while [ "$i" -lt 200 ]; do
        candidate=$((25000 + RANDOM % 4000))
        if ! ss -ltn 2>/dev/null | awk -v p=":$candidate" \
            'NR > 1 && index($4, p) == length($4) - length(p) + 1 { found = 1 } END { exit !found }'; then
            printf '%s\n' "$candidate"
            return 0
        fi
        i=$((i + 1))
    done
    return 1
}

# Two CONSECUTIVE free ports, printed as the lower one. The runner's
# front-proxy mode draws TWO distinct ports from its window, so a
# single-port window would exhaust; every driver_run gets the pair so the
# same invocation shape covers both modes.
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

# Run the real runner in the throwaway repo, driving one real driver
# against both stubs. `--keep` is the DEFAULT here: the driver records the
# client version into the run workspace, and a removed workspace could not
# be asserted on. The kept path is read back out of the runner's own log.
#
# `DRIVER_KEEP=0` drops the flag, which is the production shape -- the
# workspace is removed on exit. A case that asserts the binary-side version
# reached the FIXTURE must run that way: with `--keep` the record survives,
# so the assertion could pass against a runner that never crossed the value
# back at all.
#
# The driver path is ABSOLUTE. The runner runs its driver command with cwd
# set to the run's throwaway git repo, so a repo-relative path would
# resolve against that workspace instead of against the checkout.
#
# Usage: driver_run <work> <driver-relative-path> <case-id> [extra runner flags...]
driver_run() {
    local work="$1" driver="$2" case_id="$3"
    shift 3
    local port rc=0 keep_argv=()
    [ "${DRIVER_KEEP:-1}" = 0 ] || keep_argv=(--keep)
    port="$(free_port_pair)"
    (
        cd "$work/repo" || exit 2
        ROUTECTL_BIN="$work/bin/routectl-stub" \
        STUB_PID_FILE="$work/stub.pid" \
        STUB_TRACE_FILE="$work/canned-trace.log" \
        STUB_LISTENER="$work/bin/listener.py" \
        CLIENT_OUT="$work/client.txt" \
        STUB_REQUEST_LOG="$work/daemon-requests.log" \
        PATH="$work/hermes-bin:$work/pi-bin:$PATH" \
        STUB_CLIENT_RC="${STUB_CLIENT_RC:-0}" \
        ROUTECTL_DRIVER_CLAUDE_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_AGENT_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_CODEX_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_AGENT_CONTINUE_FLAG="--continue" \
        ROUTECTL_DRIVER_AGENT_MODEL_FLAG="${STUB_AGENT_MODEL_FLAG--m}" \
        ROUTECTL_DRIVER_AGENT_REASONING_FLAG="--reasoning" \
        ROUTECTL_DRIVER_SETTLE_SECONDS=0 \
        ROUTECTL_DRIVER_TURN_SECONDS=0 \
        ROUTECTL_DRIVER_EXIT_SECONDS=0 \
        ROUTECTL_DRIVER_PORT_MIN="$port" \
        ROUTECTL_DRIVER_PORT_MAX="$((port + 1))" \
            bash scripts/capture_driver.sh --work "$work/runs" \
            "${keep_argv[@]+"${keep_argv[@]}"}" \
            --case "$case_id" --lane "${DRIVER_LANE:-anthropic-api}" \
            --expected-ingress "${DRIVER_EXPECTED_INGRESS:-anthropic}" "$@" \
            -- "$work/repo/scripts/drivers/$driver"
    ) >"$work/runner.log" 2>&1 || rc=$?
    return "$rc"
}

# The run workspace the runner kept, read from its own message.
kept_run() {
    sed -n 's/.*run workspace kept at //p' "$1/runner.log" | head -1
}

client_get() {
    sed -n "s/^invocation $2=//p" "$1/client.txt"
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

# Where the runner lands a fixture with no `--out`: the gitignored scratch
# root at the repo root, not the committed corpus. This suite drives the
# real runner in a throwaway repo, so the default is what it exercises.
#
# The leaf is `<case>__<driver>__<lane config stem>`: the driver token is
# the name the driver script records (its basename) and the stem is the
# runner's `--lane`. args: <work> <case> <driver script> [lane config stem,
# default anthropic-api] [landing lane, default anthropic-api]
landed_meta() {
    local work="$1" case_id="$2" driver="$3"
    local stem="${4:-anthropic-api}" lane="${5:-anthropic-api}"
    printf '%s\n' \
        "$work/repo/.routectl-driver-scratch/$lane/${case_id}__${driver%.sh}__$stem/meta.json"
}

# ---------------------------------------------------------------------
# Part 3: every driver runs end to end against the stubs
# ---------------------------------------------------------------------

for driver in claude-code.sh claude-code-print.sh external-agent-cli.sh; do
    work="$(make_work)"
    # The case claims `tool-use-multiturn`, and the rig refuses to promote a
    # fixture that does not exhibit the pattern its case claims.
    canned_trace_tools >"$work/canned-trace.log"
    rc=0
    driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    check "$driver: a run against the stub daemon exits 0" "0" "$rc"

    if [ -f "$work/client.txt" ]; then
        echo "PASS: $driver: the client was actually invoked"
        check "$driver: the client saw the runner's base url" \
            "yes" "$([ -n "$(client_get "$work" api_key_set)" ] && echo yes || echo no)"
        check "$driver: the throwaway cwd was seeded for the case" \
            "yes" "$(client_get "$work" notes_alpha | head -1)"
        check_ne "$driver: the client ran outside the invoking HOME" \
            "$HOME" "$(client_get "$work" home | head -1)"
    else
        fail "$driver: the client never ran (runner log: $work/runner.log)"
        sed -n '1,25p' "$work/runner.log"
        fails=$((fails + 3))
    fi

    # The version read from the BINARY at run time is what gives a fixture
    # its decay clock. Asserted from the run's own record, not from the
    # trace: the trace's user-agent is synthetic here, while this value
    # came out of the driver invoking the binary.
    kept="$(kept_run "$work")"
    if [ -n "$kept" ] && [ -f "$kept/client.txt" ]; then
        check "$driver: the driver recorded the client version from the binary" \
            "9.9.9 (Stub Client)" "$(sed -n 's/^version=//p' "$kept/client.txt")"
        check "$driver: the run record names the case" \
            "tools-multiturn-01" "$(sed -n 's/^case_id=//p' "$kept/client.txt")"
        check "$driver: the run record names the driver's own basename" \
            "${driver%.sh}" "$(sed -n 's/^name=//p' "$kept/client.txt")"
    else
        fail "$driver: no client record in the kept run workspace"
        fails=$((fails + 2))
    fi

    meta="$(landed_meta "$work" tools-multiturn-01 "$driver")"
    if [ -f "$meta" ]; then
        echo "PASS: $driver: the rig landed a fixture at <lane>/<case>__<driver>__<lane config stem>"
        check "$driver: meta.client.driver is the script's own name" \
            "${driver%.sh}" "$(meta_get "$meta" client.driver)"
        check "$driver: meta.client_config_sha is the script's sha256" \
            "$(sha256sum "$DRIVERS/$driver" | cut -d' ' -f1)" \
            "$(meta_get "$meta" client_config_sha)"
        check "$driver: meta.case_id carries the case" "tools-multiturn-01" \
            "$(meta_get "$meta" case_id)"
        check "$driver: meta.client.version is populated" "9.9.9" \
            "$(meta_get "$meta" client.version)"
        # The driver-side read reaching the fixture. The stub binary prints
        # a DECORATED line and the canned trace's user-agent carries the
        # bare token, so this pair also exercises the real spelling
        # asymmetry: the two agree on the token and the promotion gate
        # passed, which is why the fixture above landed at all.
        check "$driver: meta.client.binary_version carries the driver's read" \
            "9.9.9 (Stub Client)" "$(meta_get "$meta" client.binary_version)"
        check "$driver: meta.client.connection_mode is populated" "base-url" \
            "$(meta_get "$meta" client.connection_mode)"
        # The traced dialect the expected-ingress gate compared the pin
        # against. Recorded rather than the pin itself, which is why the
        # gate is a comparison at all -- and asserted here so a run that
        # landed the fixture is known to have landed it having AGREED, not
        # having skipped the check.
        check "$driver: meta.ingress_kind carries the traced dialect the pin was checked against" \
            "anthropic" "$(meta_get "$meta" ingress_kind)"
        # The pin is NOT recorded: the value it pins is already on disk as
        # the traced token above, so a second copy could only ever disagree
        # with the fact it was checked against. This repo has already
        # deleted two speculative meta fields for the same reason.
        if grep -q 'expected_ingress' "$meta"; then
            fail "$driver: meta.json records the expected-ingress pin beside the traced dialect"
        else
            echo "PASS: $driver: meta.json records no second copy of the traced dialect"
        fi
    else
        fail "$driver: no fixture landed at $meta"
        sed -n '1,30p' "$work/runner.log"
        fails=$((fails + 5))
    fi

    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done

# codex gets its own block rather than joining the loop above: it drives
# the Responses dialect, so its canned trace, expected-ingress pin, and
# landed ingress_kind all differ from the Anthropic-shaped assumptions the
# other three drivers share.
work="$(make_work)"
canned_trace_openai_responses_tools >"$work/canned-trace.log"
rc=0
DRIVER_EXPECTED_INGRESS=openai-responses driver_run "$work" codex.sh tools-multiturn-01 || rc=$?
check "codex: a run against the stub daemon exits 0" "0" "$rc"

if [ -f "$work/client.txt" ]; then
    echo "PASS: codex: the client was actually invoked"
    # codex has no base-url ENV carrier: it is pointed at the daemon through
    # its own `-c model_providers.*` config override, passed as argv, so
    # the assertion reads the recorded argv rather than an env field.
    check "codex: the client's argv carries the routectl base url via config override" \
        "yes" "$(grep -qF 'model_providers.routectl.base_url="http://127.0.0.1:' "$work/client.txt" && echo yes || echo no)"
    check "codex: the client's argv pins wire_api to responses" \
        "yes" "$(grep -qF 'model_providers.routectl.wire_api="responses"' "$work/client.txt" && echo yes || echo no)"
    check "codex: the client's argv names its own credential-carrier env var" \
        "yes" "$(grep -qF 'model_providers.routectl.env_key="CODEX_ROUTECTL_LOCAL_API_KEY"' "$work/client.txt" && echo yes || echo no)"
    # A ChatGPT-account seat serves only the models its Codex plan lists, so
    # the default request model and the lane's fixture upstream are both a
    # current Codex tier; a retired id fails every openai-responses cell.
    check "codex: the client asks for the current Codex tier by default" \
        "yes" "$(grep -qE 'argv=.*--model gpt-6\.2-sol( |$)' "$work/client.txt" && echo yes || echo no)"
    check "codex: the lane config routes the fixture alias to the same tier" \
        "gpt-6.2-sol" \
        "$(python3 -c 'import sys; sys.path.insert(0, sys.argv[1]); import lane_configs as lc; print(lc.string_value(lc.read_config(sys.argv[2])["models.fixture-codex"]["upstream"]))' \
            "$DRIVERS/config" "$DRIVERS/config/openai-responses.toml" 2>&1)"
    check "codex: the throwaway cwd was seeded for the case" \
        "yes" "$(client_get "$work" notes_alpha | head -1)"
    check_ne "codex: the client ran outside the invoking HOME" \
        "$HOME" "$(client_get "$work" home | head -1)"
else
    fail "codex: the client never ran (runner log: $work/runner.log)"
    sed -n '1,25p' "$work/runner.log"
    fails=$((fails + 3))
fi

kept="$(kept_run "$work")"
if [ -n "$kept" ] && [ -f "$kept/client.txt" ]; then
    check "codex: the driver recorded the client version from the binary" \
        "9.9.9 (Stub Client)" "$(sed -n 's/^version=//p' "$kept/client.txt")"
    check "codex: the run record names the case" \
        "tools-multiturn-01" "$(sed -n 's/^case_id=//p' "$kept/client.txt")"
else
    fail "codex: no client record in the kept run workspace"
    fails=$((fails + 1))
fi

meta="$(landed_meta "$work" tools-multiturn-01 codex.sh anthropic-api openai-responses)"
if [ -f "$meta" ]; then
    echo "PASS: codex: the rig landed a fixture at <lane>/<case>__<driver>__<lane config stem>"
    check "codex: meta.case_id carries the case" "tools-multiturn-01" \
        "$(meta_get "$meta" case_id)"
    check "codex: meta.client.version is populated" "9.9.9" \
        "$(meta_get "$meta" client.version)"
    check "codex: meta.client.binary_version carries the driver's read" \
        "9.9.9 (Stub Client)" "$(meta_get "$meta" client.binary_version)"
    check "codex: meta.client.connection_mode is populated" "base-url" \
        "$(meta_get "$meta" client.connection_mode)"
    check "codex: meta.ingress_kind carries the traced Responses dialect the pin was checked against" \
        "openai-responses" "$(meta_get "$meta" ingress_kind)"
    if grep -q 'expected_ingress' "$meta"; then
        fail "codex: meta.json records the expected-ingress pin beside the traced dialect"
    else
        echo "PASS: codex: meta.json records no second copy of the traced dialect"
    fi
else
    fail "codex: no fixture landed at $meta"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 5))
fi

[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# ---------------------------------------------------------------------
# Part 3c: the hermes drivers, one per ingress dialect
# ---------------------------------------------------------------------
# Every leg runs the real runner, the real driver, the stub daemon and the
# stub hermes (on PATH), with the operator-shell carriers the drivers must
# NOT honor set to a DECOY listener and an operator HERMES_HOME that must
# stay untouched. Which listener a turn reached is read off the listeners'
# own request logs, so "the client reached the daemon only through the
# configured base URL" is asserted from the receiving side.

# A decoy endpoint standing in for whatever an inherited carrier names.
decoy_port="$(free_port)"
decoy_log="$(mktemp)"
decoy_work="$(make_work)"
STUB_REQUEST_LOG="$decoy_log" python3 "$decoy_work/bin/listener.py" "$decoy_port" \
    >/dev/null 2>&1 &
decoy_pid=$!
i=0
while [ "$i" -lt 40 ] && ! curl -fsS -m 1 "http://127.0.0.1:$decoy_port/health" >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done
DECOY_URL="http://127.0.0.1:$decoy_port"

# Paired positive control for every "the decoy saw nothing" assertion
# below: the stub hermes DOES follow an inherited carrier when nothing
# clears it, and the decoy DOES log what reaches it. Without this, an
# empty decoy log would hold equally for a stub that ignored the variable
# or a listener that logged nothing.
control_work="$(make_work)"
: >"$decoy_log"
(
    cd "$control_work" || exit 2
    mkdir -p h
    CLIENT_OUT="$control_work/client.txt" HERMES_HOME="$control_work/h" \
    OPENAI_BASE_URL="$DECOY_URL/v1" \
        "$control_work/hermes-bin/hermes" --provider routectl -m m -z hi </dev/null
) >/dev/null 2>&1
check "control: an uncleared OPENAI_BASE_URL takes the stub hermes to the decoy" \
    "/v1/chat/completions" "$(cat "$decoy_log")"
: >"$decoy_log"
(
    cd "$control_work" || exit 2
    CLIENT_OUT="$control_work/client.txt" \
    ANTHROPIC_BASE_URL="$DECOY_URL" ANTHROPIC_API_KEY="control-key" \
        "$control_work/hermes-bin/hermes" --provider anthropic -m m -z hi </dev/null
) >/dev/null 2>&1
check "control: an uncleared ANTHROPIC_BASE_URL takes the stub hermes to the decoy" \
    "/v1/messages" "$(cat "$decoy_log")"
: >"$decoy_log"
(
    cd "$control_work" || exit 2
    CLIENT_OUT="$control_work/client.txt" HERMES_HOME="$control_work/h" \
    HERMES_TUI_GATEWAY_URL="$DECOY_URL/gateway" \
        "$control_work/hermes-bin/hermes" --provider routectl -m m -z hi </dev/null
) >/dev/null 2>&1
check "control: an uncleared HERMES_TUI_GATEWAY_URL takes the stub hermes to the decoy" \
    "/gateway" "$(cat "$decoy_log")"
rm -rf "$control_work"

# The stub's first-run gate, pinned on its own: a config that declares the
# custom provider but names no `model.provider` is refused before any
# request, and naming it is what lets the same turn through. Without this
# pair the driver rows below could pass on a stub that never gated.
control_work="$(make_work)"
gate_log="$(mktemp)"
gate_port="$(free_port)"
STUB_REQUEST_LOG="$gate_log" python3 "$control_work/bin/listener.py" "$gate_port" \
    >/dev/null 2>&1 &
gate_pid=$!
i=0
while [ "$i" -lt 40 ] && ! curl -fsS -m 1 "http://127.0.0.1:$gate_port/health" >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done
for model_block in none provider; do
    mkdir -p "$control_work/gate-$model_block"
    python3 - "$control_work/gate-$model_block/config.yaml" "http://127.0.0.1:$gate_port/v1" \
        "$model_block" <<'PY'
import json
import sys

config = {"providers": {"routectl": {"name": "routectl", "base_url": sys.argv[2],
                                     "api_mode": "chat_completions", "key_env": "GATE_KEY"}}}
if sys.argv[3] == "provider":
    config["model"] = {"provider": "routectl"}
with open(sys.argv[1], "w", encoding="utf-8") as fh:
    json.dump(config, fh)
PY
    : >"$gate_log"
    rc=0
    out="$(cd "$control_work" && CLIENT_OUT="$control_work/client.txt" \
        HERMES_HOME="$control_work/gate-$model_block" GATE_KEY=k \
        "$control_work/hermes-bin/hermes" --provider routectl -m m -z hi </dev/null 2>&1)" || rc=$?
    if [ "$model_block" = none ]; then
        check "control: a config with no model.provider stops at the stub's setup gate" \
            "1:yes:" "$rc:$(grep -qF 'first-run setup' <<<"$out" && echo yes || echo no):$(cat "$gate_log")"
    else
        check "control: naming model.provider lets the stub's turn through" \
            "0:/v1/chat/completions" "$rc:$(cat "$gate_log")"
    fi
done
kill "$gate_pid" 2>/dev/null || true
wait "$gate_pid" 2>/dev/null || true
rm -f "$gate_log"
rm -rf "$control_work"

# The written hermes config, read back out of a kept run.
hermes_config_get() {
    python3 - "$1/client-home/.hermes/config.yaml" "$2" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        node = json.load(fh)
    for part in sys.argv[2].split("."):
        node = node[part]
except (OSError, ValueError, KeyError, TypeError):
    node = ""
print(node)
PY
}

# One row per pairing: driver | canned trace | lane | expected ingress |
# the route the daemon must see | the api_mode the written config must
# carry (`-` for the dialect that rides ANTHROPIC_BASE_URL instead).
HERMES_ROWS='hermes-anthropic.sh|canned_trace_tools|anthropic-api|anthropic|/v1/messages|-
hermes-responses.sh|canned_trace_openai_responses_tools|openai-responses|openai-responses|/v1/responses|codex_responses
hermes-chat.sh|canned_trace_openai_chat_tools|openai-compat|openai|/v1/chat/completions|chat_completions'

# A distinctive local key, so "the config holds no credential VALUE" is
# checked against a value the client provably received.
HERMES_LOCAL_KEY="hermes-row-local-placeholder"

while IFS='|' read -r driver trace lane ingress route api_mode; do
    work="$(make_work)"
    "$trace" >"$work/canned-trace.log"
    mkdir -p "$work/operator-hermes"
    : >"$decoy_log"
    rc=0
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
    ROUTECTL_DRIVER_CLIENT_API_KEY="$HERMES_LOCAL_KEY" \
    HERMES_HOME="$work/operator-hermes" \
    OPENAI_BASE_URL="$DECOY_URL/v1" \
    OPENAI_API_KEY="inherited-decoy-key" \
    ANTHROPIC_BASE_URL="$DECOY_URL" \
    HERMES_INFERENCE_PROVIDER="openrouter" \
    HERMES_TUI_GATEWAY_URL="$DECOY_URL/gateway" \
        driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    check "$driver: a run against the stub daemon exits 0" "0" "$rc"

    check "$driver: the client is invoked once per turn" "2" \
        "$(client_get "$work" argv | wc -l)"
    check "$driver: the client sees no stdin on any turn" "0,0," \
        "$(client_get "$work" stdin_bytes | tr '\n' ',')"
    check "$driver: turn 1 opens a session rather than continuing one" "no" \
        "$(client_get "$work" argv | sed -n 1p | grep -E '(^| )-c( |$)' >/dev/null && echo yes || echo no)"
    check "$driver: turn 2 continues the session with -c" "yes" \
        "$(client_get "$work" argv | sed -n 2p | grep -E '(^| )-c( |$)' >/dev/null && echo yes || echo no)"
    check "$driver: each turn carries only its own prompt" "no" \
        "$(client_get "$work" argv | sed -n 1p | grep -F 'notes-beta.txt' >/dev/null && echo yes || echo no)"

    # The receiving side: both turns reached the run's daemon on the
    # dialect's route, and nothing reached the decoy an inherited carrier
    # named. The control above proves the decoy would have logged it.
    check "$driver: both turns reached the run's daemon on $route" \
        "$route,$route," "$(tr '\n' ',' <"$work/daemon-requests.log" 2>/dev/null)"
    check "$driver: no turn reached the inherited-carrier decoy" "" "$(cat "$decoy_log")"
    check "$driver: the client authenticated with the local placeholder" \
        "$HERMES_LOCAL_KEY" "$(client_get "$work" key | head -1)"

    kept="$(kept_run "$work")"
    check "$driver: the run record names the driver's own basename" \
        "${driver%.sh}" "$(sed -n 's/^name=//p' "$kept/client.txt" 2>/dev/null)"
    case "$(client_get "$work" hermes_home | head -1)" in
        "$kept"/*) echo "PASS: $driver: hermes state lives inside the run workspace" ;;
        *) fail "$driver: HERMES_HOME was '$(client_get "$work" hermes_home | head -1)', not under the run" ;;
    esac
    check "$driver: the inherited operator HERMES_HOME was left untouched" "" \
        "$(ls -A "$work/operator-hermes")"
    # The gateway daemon the turns started is stopped once, after the last
    # turn, and the stop addresses the run's own hermes home.
    check "$driver: the run's gateway is stopped once" "1" \
        "$(grep -c '^gateway_stop ' "$work/client.txt")"
    check "$driver: the gateway stop comes after the last turn" "gateway_stop" \
        "$(grep -E '^(invocation argv|gateway_stop) ' "$work/client.txt" | tail -1 | cut -d' ' -f1)"
    check "$driver: the gateway stop addresses the run's hermes home" \
        "$kept/client-home/.hermes" \
        "$(sed -n 's/^gateway_stop hermes_home=\([^ ]*\) .*/\1/p' "$work/client.txt" | head -1)"

    if [ "$api_mode" != - ]; then
        check "$driver: the written config pins api_mode to $api_mode" \
            "$api_mode" "$(hermes_config_get "$kept" "providers.routectl.api_mode")"
        check "$driver: the written config points at the run's daemon" \
            "$(client_get "$work" target | head -1 | sed "s|${route#/v1}\$||")" \
            "$(hermes_config_get "$kept" "providers.routectl.base_url")"
        check "$driver: the written config names the custom provider as configured" \
            "routectl" "$(hermes_config_get "$kept" "model.provider")"
    else
        check "$driver: the written config names no model provider" "" \
            "$(hermes_config_get "$kept" "model")"
    fi
    config="$kept/client-home/.hermes/config.yaml"
    if [ -f "$config" ]; then
        check "$driver: the written config names no credential value" "no" \
            "$(grep -qF "$HERMES_LOCAL_KEY" "$config" && echo yes || echo no)"
        rc=0
        bash "$SCRUB" --check "$config" >/dev/null 2>&1 || rc=$?
        check "$driver: the written config passes the scrub gate" "0" "$rc"
        planted="$(mktemp -d)"
        python3 - "$config" "$planted/config.yaml" \
            "$(printf '%s%s' 'sk-ant-api03-' 'QQQQQQQQQQQQQQQQQQQQQQQQ')" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as fh:
    config = json.load(fh)
config.setdefault("providers", {}).setdefault("routectl", {})["api_key"] = sys.argv[3]
with open(sys.argv[2], "w", encoding="utf-8") as fh:
    json.dump(config, fh)
PY
        rc=0
        out="$(bash "$SCRUB" --check "$planted/config.yaml" 2>&1)" || rc=$?
        check "$driver: a key planted in the written config is caught" "1:yes" \
            "$rc:$(grep -qF 'provider-key' <<<"$out" && echo yes || echo no)"
        rm -rf "$planted"
        check "$driver: a no-cache case writes caching off" "off" \
            "$(hermes_config_get "$kept" "prompt_caching.cache_ttl")"
        check "$driver: a no-thinking case writes reasoning off" "none" \
            "$(hermes_config_get "$kept" "agent.reasoning_effort")"
    else
        fail "$driver: no hermes config in the kept run at $config"
        fails=$((fails + 6))
    fi

    meta="$(landed_meta "$work" tools-multiturn-01 "$driver" "$lane" "$lane")"
    if [ -f "$meta" ]; then
        check "$driver: meta.ingress_kind carries the traced $ingress dialect" \
            "$ingress" "$(meta_get "$meta" ingress_kind)"
        check "$driver: meta.client.binary_version carries the driver's read" \
            "Hermes Agent v9.9.9 (stub)" "$(meta_get "$meta" client.binary_version)"
    else
        fail "$driver: no fixture landed at $meta"
        sed -n '1,30p' "$work/runner.log"
        fails=$((fails + 1))
    fi

    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$HERMES_ROWS"

# A tools case leaves hermes its default toolset: the paired control for
# the empty-list the rows above assert by their absence of a tools key.
work="$(make_work)"
canned_trace_openai_responses_tools >"$work/canned-trace.log"
DRIVER_LANE=openai-responses DRIVER_EXPECTED_INGRESS=openai-responses \
    driver_run "$work" hermes-responses.sh tools-multiturn-01 || true
kept="$(kept_run "$work")"
check "a hermes tools case writes no toolset restriction" "" \
    "$(hermes_config_get "$kept" "platform_toolsets.cli")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"
work="$(make_work)"
DRIVER_LANE=openai-responses DRIVER_EXPECTED_INGRESS=openai-responses \
    driver_run "$work" hermes-responses.sh plain-turn-01 || true
kept="$(kept_run "$work")"
check "a hermes no-tools case saves an empty cli toolset list" "[]" \
    "$(hermes_config_get "$kept" "platform_toolsets.cli")"
check "a hermes no-tools case passes no reasoning level" "no" \
    "$(client_get "$work" argv | grep -F -- '--reasoning' >/dev/null && echo yes || echo no)"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"
work="$(make_work)"
canned_trace_thinking >"$work/canned-trace.log"
driver_run "$work" hermes-anthropic.sh thinking-01 || true
kept="$(kept_run "$work")"
check "a hermes thinking case asks for a reasoning level" "yes" \
    "$(client_get "$work" argv | grep -F -- '--reasoning high' >/dev/null && echo yes || echo no)"
check "a hermes thinking case writes no reasoning-off override" "" \
    "$(hermes_config_get "$kept" "agent.reasoning_effort")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# NO RESUME PATH, NO MULTI-TURN CAPTURE. The stub records no session for
# turn 1, so turn 2 has nothing for `-c` to continue. The responses/chat
# drivers refuse before invoking turn 2; the anthropic one hands `-c` to a
# client that then fails on it. Either way the run fails and no fixture
# lands, rather than turn 2 running as a fresh one-shot.
while IFS='|' read -r driver trace lane ingress route api_mode; do
    work="$(make_work)"
    "$trace" >"$work/canned-trace.log"
    rc=0
    STUB_HERMES_NO_SESSION=1 DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    check_ne "$driver: a multi-turn case with no session to resume fails" "0" "$rc"
    check "$driver: turn 2 never ran as a fresh one-shot" "0" \
        "$(client_get "$work" argv | sed -n 2p | grep -vcE '(^| )-c( |$)')"
    check_ne "$driver: the unresumable run landed no fixture" "yes" \
        "$([ -f "$(landed_meta "$work" tools-multiturn-01 "$driver" "$lane" "$lane")" ] && echo yes || echo no)"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$HERMES_ROWS"
work="$(make_work)"
STUB_HERMES_NO_SESSION=1 DRIVER_LANE=openai-compat DRIVER_EXPECTED_INGRESS=openai \
    driver_run "$work" hermes-chat.sh tools-multiturn-01 || true
if grep -qF 'nothing to resume' "$work/runner.log"; then
    echo "PASS: the refusal names the missing session"
else
    fail "the no-resume refusal did not name the missing session"
    sed -n '1,30p' "$work/runner.log"
fi
check "the chat driver refused before invoking turn 2" "1" \
    "$(client_get "$work" argv | wc -l)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# A FAILED TURN STILL STOPS THE GATEWAY. The stub posts and then exits 9
# on turn 1, so the driver exits on its failure path; the run's gateway
# is stopped all the same, in the run's own home, and the driver's exit
# status is the turn's, not the stop's.
while IFS='|' read -r driver trace lane ingress route api_mode; do
    work="$(make_work)"
    "$trace" >"$work/canned-trace.log"
    rc=0
    STUB_CLIENT_RC=9 DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    kept="$(kept_run "$work")"
    check "$driver: a failed turn fails the run with the driver's own exit" "4:9" \
        "$rc:$(sed -n 's/.*driver command exited //p' "$work/runner.log" | head -1)"
    check "$driver: a failed turn still stops the run's gateway" \
        "$kept/client-home/.hermes" \
        "$(sed -n 's/^gateway_stop hermes_home=\([^ ]*\) .*/\1/p' "$work/client.txt" | head -1)"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$HERMES_ROWS"

# A gateway stop that fails changes nothing about the run.
work="$(make_work)"
canned_trace_openai_chat_tools >"$work/canned-trace.log"
rc=0
STUB_HERMES_GATEWAY_STOP_RC=5 DRIVER_LANE=openai-compat DRIVER_EXPECTED_INGRESS=openai \
    driver_run "$work" hermes-chat.sh tools-multiturn-01 || rc=$?
check "a failing hermes gateway stop leaves a clean run exiting 0" "0:1" \
    "$rc:$(grep -c '^gateway_stop ' "$work/client.txt")"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# ---------------------------------------------------------------------
# Part 3d: the pi drivers, one per ingress dialect
# ---------------------------------------------------------------------
# Same shape as Part 3c, against the stub pi. pi has no base-url env
# carrier, so the hostile inherited state here is an operator
# PI_CODING_AGENT_DIR whose models.json points every provider at the
# decoy: a driver that trusted it would send the turn there.

operator_pi_models() {
    mkdir -p "$1"
    printf '{"providers":{"anthropic":{"baseUrl":"%s"},"routectl":{"baseUrl":"%s/v1","api":"openai-completions","apiKey":"x","models":[{"id":"m"}]}}}\n' \
        "$DECOY_URL" "$DECOY_URL" >"$1/models.json"
}

# Paired positive controls. The stub pi DOES follow an inherited agent
# dir, and with no models.json it DOES resolve pi's hardcoded upstream --
# the host the missing-models.json mutation must surface. And `-c` with no
# session DOES run silently as a fresh turn, which is what makes the
# resume-guard assertions below non-vacuous.
control_work="$(make_work)"
operator_pi_models "$control_work/operator-pi"
: >"$decoy_log"
(
    cd "$control_work" || exit 2
    CLIENT_OUT="$control_work/client.txt" PI_CODING_AGENT_DIR="$control_work/operator-pi" \
        "$control_work/pi-bin/pi" --provider anthropic --model m -p hi </dev/null
) >/dev/null 2>&1
check "control: an inherited PI_CODING_AGENT_DIR takes the stub pi to the decoy" \
    "/v1/messages" "$(cat "$decoy_log")"
: >"$control_work/client.txt"
(
    cd "$control_work" || exit 2
    mkdir -p empty-agent
    CLIENT_OUT="$control_work/client.txt" PI_CODING_AGENT_DIR="$control_work/empty-agent" \
    ANTHROPIC_BASE_URL="$DECOY_URL" \
        "$control_work/pi-bin/pi" --provider anthropic --model m -p hi </dev/null
) >/dev/null 2>&1
check "control: with no models.json the stub pi resolves the hardcoded upstream" \
    "https://api.anthropic.com/v1/messages" "$(client_get "$control_work" target)"
: >"$control_work/client.txt"
rc=0
(
    cd "$control_work" || exit 2
    operator_pi_models "$control_work/fresh-agent"
    CLIENT_OUT="$control_work/client.txt" PI_CODING_AGENT_DIR="$control_work/fresh-agent" \
        "$control_work/pi-bin/pi" --provider anthropic --model m -c -p hi </dev/null
) >/dev/null 2>&1 || rc=$?
check "control: the stub pi runs -c with no session as a fresh turn" \
    "0:no" "$rc:$(client_get "$control_work" resumed)"
rm -rf "$control_work"

pi_json_get() {
    python3 - "$1" "$2" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        node = json.load(fh)
    for part in sys.argv[2].split("."):
        node = node[int(part)] if isinstance(node, list) else node[part]
except (OSError, ValueError, KeyError, TypeError, IndexError):
    node = ""
print(json.dumps(node) if isinstance(node, (list, dict)) else node)
PY
}

# One row per pairing: driver | canned trace | lane | expected ingress |
# the route the daemon must see | the models.json provider id | the path
# under the daemon URL its baseUrl must carry | the custom provider's api
# (`-` for the dialect that overrides the built-in anthropic provider).
PI_ROWS='pi-anthropic.sh|canned_trace_tools|anthropic-api|anthropic|/v1/messages|anthropic||-
pi-responses.sh|canned_trace_openai_responses_tools|openai-responses|openai-responses|/v1/responses|routectl|/v1|openai-responses
pi-chat.sh|canned_trace_openai_chat_tools|openai-compat|openai|/v1/chat/completions|routectl|/v1|openai-completions'

PI_LOCAL_KEY="pi-row-local-placeholder"

while IFS='|' read -r driver trace lane ingress route provider suffix api; do
    work="$(make_work)"
    "$trace" >"$work/canned-trace.log"
    operator_pi_models "$work/operator-pi"
    operator_before="$(cat "$work/operator-pi/models.json")"
    : >"$decoy_log"
    rc=0
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
    ROUTECTL_DRIVER_CLIENT_API_KEY="$PI_LOCAL_KEY" \
    PI_CODING_AGENT_DIR="$work/operator-pi" \
    PI_CODING_AGENT_SESSION_DIR="$work/operator-pi/sessions" \
    ANTHROPIC_BASE_URL="$DECOY_URL" \
    OPENAI_API_KEY="inherited-decoy-key" \
        driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    check "$driver: a run against the stub daemon exits 0" "0" "$rc"

    check "$driver: the client is invoked once per turn" "2" \
        "$(client_get "$work" argv | wc -l)"
    check "$driver: the client sees no stdin on any turn" "0,0," \
        "$(client_get "$work" stdin_bytes | tr '\n' ',')"
    check "$driver: turn 1 opens a session rather than continuing one" "no" \
        "$(client_get "$work" argv | sed -n 1p | grep -E '(^| )-c( |$)' >/dev/null && echo yes || echo no)"
    check "$driver: turn 2 continues the session with -c" "yes" \
        "$(client_get "$work" argv | sed -n 2p | grep -E '(^| )-c( |$)' >/dev/null && echo yes || echo no)"
    check "$driver: turn 2 found turn 1's session to continue" "yes" \
        "$(client_get "$work" resumed | sed -n 2p)"
    check "$driver: each turn carries only its own prompt" "no" \
        "$(client_get "$work" argv | sed -n 1p | grep -F 'notes-beta.txt' >/dev/null && echo yes || echo no)"

    daemon_url="http://127.0.0.1:$(sed -n 's/.* port=\([0-9]*\) .*/\1/p' "$work/runner.log" | tail -1)"
    check "$driver: the client saw models.json baseUrl == the run's daemon" \
        "$daemon_url$suffix,$daemon_url$suffix," \
        "$(client_get "$work" models_base_url | tr '\n' ',')"
    check "$driver: no turn resolved pi's hardcoded upstream" "no" \
        "$(client_get "$work" target | grep -v '^http://127\.0\.0\.1:' >/dev/null && echo yes || echo no)"
    check "$driver: both turns reached the run's daemon on $route" \
        "$route,$route," "$(tr '\n' ',' <"$work/daemon-requests.log" 2>/dev/null)"
    check "$driver: no turn reached the inherited-agent-dir decoy" "" "$(cat "$decoy_log")"
    check "$driver: the client reached the daemon with ANTHROPIC_BASE_URL unset" \
        "unset,unset," "$(client_get "$work" anthropic_base_url | tr '\n' ',')"
    check "$driver: the client authenticated with the local placeholder" \
        "$PI_LOCAL_KEY" "$(client_get "$work" key | head -1)"

    kept="$(kept_run "$work")"
    check "$driver: the run record names the driver's own basename" \
        "${driver%.sh}" "$(sed -n 's/^name=//p' "$kept/client.txt" 2>/dev/null)"
    case "$(client_get "$work" agent_dir | head -1)" in
        "$kept"/*) echo "PASS: $driver: pi state lives inside the run workspace" ;;
        *) fail "$driver: PI_CODING_AGENT_DIR was '$(client_get "$work" agent_dir | head -1)', not under the run" ;;
    esac
    check "$driver: the inherited operator agent dir was left untouched" \
        "$operator_before|models.json" \
        "$(cat "$work/operator-pi/models.json")|$(ls -A "$work/operator-pi")"

    models="$kept/client-home/.pi/agent/models.json"
    settings="$kept/client-home/.pi/agent/settings.json"
    if [ -f "$models" ]; then
        check "$driver: models.json names the key's env var, not a value" '$PI_ROUTECTL_LOCAL_API_KEY' \
            "$(pi_json_get "$models" "providers.$provider.apiKey")"
        if [ "$api" != - ]; then
            check "$driver: models.json pins api to $api" "$api" \
                "$(pi_json_get "$models" "providers.$provider.api")"
            check "$driver: models.json declares the requested model" "claude-opus-5-5" \
                "$(pi_json_get "$models" "providers.$provider.models.0.id")"
        fi
        check "$driver: models.json holds no credential value" "no" \
            "$(grep -qF "$PI_LOCAL_KEY" "$models" && echo yes || echo no)"
        rc=0
        bash "$SCRUB" --check "$models" >/dev/null 2>&1 || rc=$?
        check "$driver: models.json passes the scrub gate" "0" "$rc"
        planted="$(mktemp -d)"
        python3 - "$models" "$planted/models.json" "$provider" \
            "$(printf '%s%s' 'sk-ant-api03-' 'QQQQQQQQQQQQQQQQQQQQQQQQ')" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as fh:
    config = json.load(fh)
config["providers"][sys.argv[3]]["apiKey"] = sys.argv[4]
with open(sys.argv[2], "w", encoding="utf-8") as fh:
    json.dump(config, fh)
PY
        rc=0
        out="$(bash "$SCRUB" --check "$planted/models.json" 2>&1)" || rc=$?
        check "$driver: a key planted in models.json is caught" "1:yes" \
            "$rc:$(grep -qF 'provider-key' <<<"$out" && echo yes || echo no)"
        rm -rf "$planted"
        check "$driver: a no-thinking case writes thinking off" "off" \
            "$(pi_json_get "$settings" defaultThinkingLevel)"
        check "$driver: cache warming is off" "off" "$(pi_json_get "$settings" cacheWarming)"
        check "$driver: a tools case writes no tool restriction" "" \
            "$(pi_json_get "$settings" defaultTools)"
    else
        fail "$driver: no models.json in the kept run at $models"
        fails=$((fails + 9))
    fi

    meta="$(landed_meta "$work" tools-multiturn-01 "$driver" "$lane" "$lane")"
    if [ -f "$meta" ]; then
        check "$driver: meta.ingress_kind carries the traced $ingress dialect" \
            "$ingress" "$(meta_get "$meta" ingress_kind)"
        check "$driver: meta.client.binary_version carries the driver's read" \
            "9.9.9" "$(meta_get "$meta" client.binary_version)"
    else
        fail "$driver: no fixture landed at $meta"
        sed -n '1,30p' "$work/runner.log"
        fails=$((fails + 1))
    fi

    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$PI_ROWS"

# The knob controls the rows above cannot show: a no-tools case saves an
# empty tool list, and a thinking case asks for a level and leaves the
# default thinking level alone.
work="$(make_work)"
DRIVER_LANE=openai-responses DRIVER_EXPECTED_INGRESS=openai-responses \
    driver_run "$work" pi-responses.sh plain-turn-01 || true
kept="$(kept_run "$work")"
check "a pi no-tools case saves an empty default tool list" "[]" \
    "$(pi_json_get "$kept/client-home/.pi/agent/settings.json" defaultTools)"
check "a pi no-thinking case passes no thinking level" "no" \
    "$(client_get "$work" argv | grep -F -- '--thinking' >/dev/null && echo yes || echo no)"
check "a pi no-thinking case declares a non-reasoning model" "False" \
    "$(pi_json_get "$kept/client-home/.pi/agent/models.json" providers.routectl.models.0.reasoning)"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"
work="$(make_work)"
canned_trace_thinking >"$work/canned-trace.log"
driver_run "$work" pi-anthropic.sh thinking-01 || true
kept="$(kept_run "$work")"
check "a pi thinking case asks for a thinking level" "yes" \
    "$(client_get "$work" argv | grep -F -- '--thinking high' >/dev/null && echo yes || echo no)"
check "a pi thinking case writes no thinking-off override" "" \
    "$(pi_json_get "$kept/client-home/.pi/agent/settings.json" defaultThinkingLevel)"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# NO SESSION, NO MULTI-TURN CAPTURE. The stub records no session for turn
# 1, and pi's own `-c` would then silently start fresh (the control above).
# Every pi driver refuses before pi ever sees turn 2: the responses/chat
# loop by its own check, the anthropic one in pi-continue-guard.sh.
while IFS='|' read -r driver trace lane ingress route provider suffix api; do
    work="$(make_work)"
    "$trace" >"$work/canned-trace.log"
    rc=0
    STUB_PI_NO_SESSION=1 DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" tools-multiturn-01 || rc=$?
    check_ne "$driver: a multi-turn case with no session to resume fails" "0" "$rc"
    check "$driver: pi never ran turn 2" "1" "$(client_get "$work" argv | wc -l)"
    if grep -rqF 'nothing to resume' "$work/runner.log" "$(kept_run "$work")" 2>/dev/null; then
        echo "PASS: $driver: the refusal names the missing session"
    else
        fail "$driver: the no-resume refusal did not name the missing session"
        sed -n '1,30p' "$work/runner.log"
    fi
    check_ne "$driver: the unresumable run landed no fixture" "yes" \
        "$([ -f "$(landed_meta "$work" tools-multiturn-01 "$driver" "$lane" "$lane")" ] && echo yes || echo no)"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$PI_ROWS"

kill "$decoy_pid" 2>/dev/null
wait "$decoy_pid" 2>/dev/null
rm -rf "$decoy_log" "$decoy_work"

# ---------------------------------------------------------------------
# Part 3b: the client version crosses the workspace's removal
# ---------------------------------------------------------------------
# The defect this closes: the driver-side version read used to die with the
# run workspace, leaving `meta.client.version` -- parsed from the
# CLIENT-CONTROLLED user-agent -- as the only statement about the client,
# with nothing to check it against.
#
# So this part runs WITHOUT `--keep`, the production shape. Part 3's legs
# all keep the workspace, so they cannot tell a value that crossed back
# from one that merely survived in a directory nobody deleted.

work="$(make_work)"
rc=0
DRIVER_KEEP=0 driver_run "$work" claude-code-print.sh plain-turn-01 || rc=$?
check "a run with no --keep exits 0" "0" "$rc"
# The precondition: the workspace really is gone. Without it, the fixture
# assertion below could be satisfied by a run that kept it after all.
kept="$(kept_run "$work")"
check "the run workspace was removed" "" "$kept"
if [ -z "$kept" ] && [ ! -d "$work/runs" ] || [ -z "$(ls -A "$work/runs" 2>/dev/null)" ]; then
    echo "PASS: the run workspace left nothing behind"
else
    fail "the run workspace survived at $work/runs, so the crossing is unproven"
fi
meta="$(landed_meta "$work" plain-turn-01 claude-code-print.sh)"
if [ -f "$meta" ]; then
    check "the binary-side version reached the fixture with no workspace to read" \
        "9.9.9 (Stub Client)" "$(meta_get "$meta" client.binary_version)"
else
    fail "no fixture landed at $meta"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 1))
fi
rm -rf "$work"

# DISAGREEMENT REFUSES PROMOTION. The stub client's version is forced to a
# value the canned trace's user-agent contradicts, which is the shape a
# client that auto-updated mid-run produces. Nothing else about the run
# changes, so the refusal is attributable to the disagreement alone -- and
# Part 3's agreeing legs are the paired positive control that this gate does
# not refuse every run.
work="$(make_work)"
rc=0
STUB_CLIENT_VERSION="1.1.1 (Stub Client)" \
    DRIVER_KEEP=0 driver_run "$work" claude-code-print.sh plain-turn-01 || rc=$?
check_ne "a binary-vs-wire disagreement fails the run" "0" "$rc"
if [ -f "$(landed_meta "$work" plain-turn-01 claude-code-print.sh)" ]; then
    fail "a fixture whose two client versions disagree still landed"
else
    echo "PASS: a fixture whose two client versions disagree does not land"
fi
if grep -qF 'off the binary' "$work/runner.log"; then
    echo "PASS: the refusal names the binary-side reading"
else
    fail "the refusal did not name the binary-side reading"
    sed -n '1,30p' "$work/runner.log"
fi
rm -rf "$work"

# AN ABSENT WIRE VERSION IS RECORDED AS ABSENT, NEVER INVENTED. The trace's
# user-agent is stripped of its version, so the rig parses none -- and the
# binary-side read still succeeded. The pair is unprovable rather than
# contradicted, so the fixture LANDS with the wire field empty and the
# binary field populated: nothing backfills one from the other, which is
# what keeps the two able to disagree at all.
work="$(make_work)"
canned_trace | sed 's|claude-cli/9\.9\.9 (external, cli)|claude-cli|' \
    >"$work/canned-trace.log"
rc=0
DRIVER_KEEP=0 driver_run "$work" claude-code-print.sh plain-turn-01 || rc=$?
check "an absent wire version still lands a fixture" "0" "$rc"
meta="$(landed_meta "$work" plain-turn-01 claude-code-print.sh)"
if [ -f "$meta" ]; then
    check "an absent wire version is recorded as empty" "" \
        "$(meta_get "$meta" client.version)"
    check "the binary-side version is NOT copied into the wire field" \
        "9.9.9 (Stub Client)" "$(meta_get "$meta" client.binary_version)"
    # The name still parses out of the same header, which is the control
    # proving the trace edit removed the VERSION and not the user-agent.
    check "the client name still parses from the stripped user-agent" \
        "claude-cli" "$(meta_get "$meta" client.name)"
else
    fail "no fixture landed for the absent-wire-version case"
    sed -n '1,30p' "$work/runner.log"
    fails=$((fails + 3))
fi
rm -rf "$work"

# ---------------------------------------------------------------------
# Part 4: a driver fails closed
# ---------------------------------------------------------------------

# An unreachable daemon. The driver is invoked DIRECTLY here, with the
# runner's contract hand-set: the runner's own health poll passes before a
# driver starts, so a daemon that died in between is only reachable as a
# driver-level case. Without the driver's own check the client would fail
# in its own vocabulary -- a credential error, an empty session -- and the
# rig would land a fixture off a trace holding no dialogue.
work="$(make_work)"
dead_port="$(free_port)"
live_port="$(free_port)"
while [ "$live_port" = "$dead_port" ]; do live_port="$(free_port)"; done

# Invoke a driver outside the runner, with a caller-chosen base URL.
direct_run() {
    local work="$1" driver="$2" base="$3" rc=0
    local run="$work/direct-run" cwd="$work/direct-work"
    rm -rf "$run" "$cwd"
    # HOME sits under the run workspace, as the runner places it: the
    # interactive driver refuses to seed client state into any other HOME.
    mkdir -p "$run/client-home" "$cwd"
    (
        cd "$work/repo" || exit 2
        HOME="$run/client-home" \
        CLIENT_OUT="$work/client.txt" \
        PATH="$work/hermes-bin:$work/pi-bin:$PATH" \
        ROUTECTL_DRIVER_CLAUDE_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_AGENT_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_CODEX_BIN="$work/bin/client-stub" \
        ROUTECTL_DRIVER_AGENT_CONTINUE_FLAG="--continue" \
        ROUTECTL_DRIVER_SETTLE_SECONDS=0 \
        ROUTECTL_DRIVER_TURN_SECONDS=0 \
        ROUTECTL_DRIVER_EXIT_SECONDS=0 \
        ROUTECTL_BASE_URL="$base" \
        ROUTECTL_DRIVER_RUN="$run" \
        ROUTECTL_DRIVER_WORK="$cwd" \
        ROUTECTL_FIXTURE_CASE_ID="${DIRECT_CASE:-tools-multiturn-01}" \
        ROUTECTL_FIXTURE_CONFIG_SHA="deadbeef" \
        ROUTECTL_FIXTURE_CONNECTION_MODE="${DIRECT_MODE:-base-url}" \
        ROUTECTL_FIXTURE_EXPECTED_INGRESS="anthropic" \
            bash "scripts/drivers/$driver"
    ) >"$work/direct.log" 2>&1 || rc=$?
    return "$rc"
}

listener_pid=""
python3 "$work/bin/listener.py" "$live_port" >/dev/null 2>&1 &
listener_pid=$!
i=0
while [ "$i" -lt 40 ] && ! curl -fsS -m 1 "http://127.0.0.1:$live_port/health" >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done

if curl -fsS -m 1 "http://127.0.0.1:$live_port/health" >/dev/null 2>&1; then
    echo "PASS: the paired reachable-daemon control has a live listener"
    for driver in claude-code.sh claude-code-print.sh external-agent-cli.sh codex.sh \
        hermes-anthropic.sh hermes-responses.sh hermes-chat.sh \
        pi-anthropic.sh pi-responses.sh pi-chat.sh; do
        rc=0
        direct_run "$work" "$driver" "http://127.0.0.1:$live_port" || rc=$?
        check "$driver: exits 0 against a reachable daemon" "0" "$rc"
        rc=0
        direct_run "$work" "$driver" "http://127.0.0.1:$dead_port" || rc=$?
        check_ne "$driver: exits non-zero when the daemon is unreachable" "0" "$rc"
        if grep -qF 'unreachable' "$work/direct.log"; then
            echo "PASS: $driver: the refusal names the unreachable daemon"
        else
            fail "$driver: the refusal did not name the unreachable daemon"
            sed -n '1,10p' "$work/direct.log"
        fi
    done
else
    fail "could not bind a listener; the reachable/unreachable pair proves nothing"
    fails=$((fails + 8))
fi
[ -n "$listener_pid" ] && kill "$listener_pid" 2>/dev/null
wait "$listener_pid" 2>/dev/null
rm -rf "$work"

# A client that cannot state its version, and a client that fails.
work="$(make_work)"
rc=0
STUB_CLIENT_RC=9 driver_run "$work" claude-code-print.sh plain-turn-01 || rc=$?
check_ne "a failing client aborts the run" "0" "$rc"
if [ -f "$(landed_meta "$work" plain-turn-01 claude-code-print.sh)" ]; then
    fail "a failing client still landed a fixture"
else
    echo "PASS: a failing client lands no fixture"
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# An unknown case id: a driver reads its case from the runner's pin, so an
# id with no case file is a run that would capture an interaction nobody
# described.
work="$(make_work)"
rc=0
driver_run "$work" claude-code-print.sh no-such-case || rc=$?
check_ne "an unknown case id aborts the run" "0" "$rc"
check_ne "the unknown-case run landed no fixture" "yes" \
    "$([ -f "$(landed_meta "$work" no-such-case claude-code-print.sh)" ] && echo yes || echo no)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# The third driver names no client of its own: an unset binary is a
# refusal, not a default.
work="$(make_work)"
rc=0
(
    cd "$work/repo" || exit 2
    ROUTECTL_BASE_URL="http://127.0.0.1:1" \
    ROUTECTL_DRIVER_RUN="$work" \
    ROUTECTL_DRIVER_WORK="$work" \
    ROUTECTL_FIXTURE_CASE_ID="plain-turn-01" \
    ROUTECTL_FIXTURE_CONNECTION_MODE="base-url" \
        bash scripts/drivers/external-agent-cli.sh
) >"$work/direct.log" 2>&1 || rc=$?
check_ne "the third driver refuses to run with no client named" "0" "$rc"
if grep -qF 'ROUTECTL_DRIVER_AGENT_BIN' "$work/direct.log"; then
    echo "PASS: the third driver's refusal names the missing client variable"
else
    fail "the third driver's refusal did not name the missing client variable"
fi
rm -rf "$work"

# The recorded client name keys a landed fixture, so a name that is not a
# lowercase hyphenated token is refused before anything runs. The dead port
# attributes the exit to the name check: the daemon probe, which precedes
# every client invocation, would exit 1.
work="$(make_work)"
rc=0
ROUTECTL_DRIVER_AGENT_NAME="Bad__x" DIRECT_CASE=plain-turn-01 \
    direct_run "$work" external-agent-cli.sh "http://127.0.0.1:1" || rc=$?
check "the third driver refuses a malformed client name with exit 2" "2" "$rc"
if grep -qF 'ROUTECTL_DRIVER_AGENT_NAME' "$work/direct.log"; then
    echo "PASS: the malformed-name refusal names the variable"
else
    fail "the malformed-name refusal did not name the variable"
    sed -n '1,10p' "$work/direct.log"
fi
rm -rf "$work"

# The third driver refuses front-proxy mode OUTRIGHT: its client is
# arbitrary, so there is no verified trust path for the MITM CA, and a
# client that ignored NODE_EXTRA_CA_CERTS would silently fall back to a
# direct connection rather than fail. The refusal fires before the daemon
# precondition (a dead port here is what proves that), and the message
# grep is what attributes the failure to the mode rather than to the
# missing daemon. Part 3's base-url pass through this driver is the
# paired control: a driver that refused every run would fail there.
work="$(make_work)"
rc=0
DIRECT_MODE=front-proxy DIRECT_CASE=plain-turn-01 \
    direct_run "$work" external-agent-cli.sh "http://127.0.0.1:1" || rc=$?
check "the third driver refuses front-proxy mode with exit 2" "2" "$rc"
if grep -qF 'no verified trust path' "$work/direct.log"; then
    echo "PASS: the front-proxy refusal names the missing trust path"
else
    fail "the front-proxy refusal did not name the missing trust path"
    sed -n '1,10p' "$work/direct.log"
fi
if grep -qF 'NODE_EXTRA_CA_CERTS' "$work/direct.log"; then
    echo "PASS: the front-proxy refusal names the silent-fallback carrier"
else
    fail "the front-proxy refusal did not name the silent-fallback carrier"
fi
rm -rf "$work"

# codex refuses front-proxy mode too, for the same reason: it names no
# documented MITM trust-path carrier, so a silent direct fallback would
# land a mislabeled fixture. The refusal fires before the daemon
# precondition, same proof shape as the check above.
work="$(make_work)"
rc=0
DIRECT_MODE=front-proxy DIRECT_CASE=tools-multiturn-01 \
    direct_run "$work" codex.sh "http://127.0.0.1:1" || rc=$?
check "codex: refuses front-proxy mode with exit 2" "2" "$rc"
if grep -qF 'no verified trust path' "$work/direct.log"; then
    echo "PASS: codex's front-proxy refusal names the missing trust path"
else
    fail "codex's front-proxy refusal did not name the missing trust path"
    sed -n '1,10p' "$work/direct.log"
fi
rm -rf "$work"

# The hermes drivers refuse front-proxy too, before the daemon precondition
# (the dead port is what proves the order). Part 3c's base-url runs are
# the paired control.
for driver in hermes-anthropic.sh hermes-responses.sh hermes-chat.sh; do
    work="$(make_work)"
    rc=0
    DIRECT_MODE=front-proxy DIRECT_CASE=tools-multiturn-01 \
        direct_run "$work" "$driver" "http://127.0.0.1:1" || rc=$?
    check "$driver: refuses front-proxy mode with exit 2" "2" "$rc"
    if grep -qF 'no verified trust path' "$work/direct.log"; then
        echo "PASS: $driver: the front-proxy refusal names the missing trust path"
    else
        fail "$driver: the front-proxy refusal did not name the missing trust path"
        sed -n '1,10p' "$work/direct.log"
    fi
    check "$driver: a refused run wrote no hermes state" "" \
        "$(ls -A "$work/direct-run/client-home" 2>/dev/null)"
    rm -rf "$work"
done

# The pi drivers refuse front-proxy the same way, before the daemon
# precondition; Part 3d's base-url runs are the paired control.
for driver in pi-anthropic.sh pi-responses.sh pi-chat.sh; do
    work="$(make_work)"
    rc=0
    DIRECT_MODE=front-proxy DIRECT_CASE=tools-multiturn-01 \
        direct_run "$work" "$driver" "http://127.0.0.1:1" || rc=$?
    check "$driver: refuses front-proxy mode with exit 2" "2" "$rc"
    if grep -qF 'no verified trust path' "$work/direct.log"; then
        echo "PASS: $driver: the front-proxy refusal names the missing trust path"
    else
        fail "$driver: the front-proxy refusal did not name the missing trust path"
        sed -n '1,10p' "$work/direct.log"
    fi
    check "$driver: a refused run wrote no pi state" "" \
        "$(ls -A "$work/direct-run/client-home" 2>/dev/null)"
    check "$driver: a refused run never invoked pi" "0" \
        "$(client_get "$work" argv 2>/dev/null | wc -l)"
    rm -rf "$work"
done

# ---------------------------------------------------------------------
# Part 5: the claude-code driver honors BOTH connection modes
# ---------------------------------------------------------------------
# The two modes emit different wire shapes: a MITM front proxy carries
# `role:"system"` turns inside `messages[]` while base-url mode inlines the
# same content as system-reminder text with zero system turns. A mode that
# did not reach the client's environment would land a fixture labelled
# front-proxy whose shape is base-url, and every later cross-mode diff
# would read as client drift.

# The runner forwards the caller's environment, so a thinking case must
# clear an inherited thinking switch, not merely decline to set one.
work="$(make_work)"
canned_trace_thinking >"$work/canned-trace.log"
CLAUDE_CODE_DISABLE_THINKING=1 \
    driver_run "$work" claude-code.sh thinking-01 --connection-mode base-url || true
check "claude-code: a thinking case clears an inherited thinking switch" "unset" \
    "$(client_get "$work" thinking_disabled | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# THE PTY SHELL READS NO STARTUP FILE. `script` starts the client through
# `$SHELL -c`, and a bash there sources `$BASH_ENV` AFTER the driver cleared
# the client's variables. The planted file sets the thinking switch a
# thinking case must clear, so a startup file that ran puts it back.
work="$(make_work)"
canned_trace_thinking >"$work/canned-trace.log"
printf 'export CLAUDE_CODE_DISABLE_THINKING=1\n' >"$work/startup-file.sh"
printf 'export CLAUDE_CODE_DISABLE_THINKING=1\n' >"$work/startup-file-env.sh"
SHELL=/bin/bash BASH_ENV="$work/startup-file.sh" ENV="$work/startup-file-env.sh" \
    driver_run "$work" claude-code.sh thinking-01 --connection-mode base-url || true
check "claude-code: a BASH_ENV startup file cannot re-set a variable the driver cleared" "unset" \
    "$(client_get "$work" thinking_disabled | head -1)"
check "claude-code: the client gets the caller's SHELL back" "/bin/bash" \
    "$(client_get "$work" shell | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

work="$(make_work)"
# The case claims `thinking`, and the rig refuses to promote a fixture whose
# captured structural line shows no active thinking block.
canned_trace_thinking >"$work/canned-trace.log"
rc=0
# The inherited bearer is what makes the two "no bearer" assertions below
# non-vacuous: base-url mode must CLEAR a carrier the caller's environment
# already holds, not merely decline to add one.
ANTHROPIC_AUTH_TOKEN="inherited-carrier-must-not-survive" \
    driver_run "$work" claude-code.sh thinking-01 --connection-mode base-url || rc=$?
check "claude-code: a base-url run exits 0" "0" "$rc"
check "claude-code: a thinking case leaves the client's thinking switch unset" "unset" \
    "$(client_get "$work" thinking_disabled | head -1)"
check "claude-code: base-url reaches the client as ANTHROPIC_BASE_URL" \
    "yes" "$([ -n "$(client_get "$work" base_url | head -1)" ] && echo yes || echo no)"
check "claude-code: base-url sets no proxy in the client's environment" \
    "" "$(client_get "$work" https_proxy | head -1)"
check "claude-code: base-url clears an inherited bearer and sets none" \
    "" "$(client_get "$work" bearer | head -1)"
meta="$(landed_meta "$work" thinking-01 claude-code.sh)"
if [ -f "$meta" ]; then
    check "claude-code: base-url reaches the fixture pin" "base-url" \
        "$(meta_get "$meta" client.connection_mode)"
else
    fail "claude-code: the base-url run landed no fixture"
fi
kept="$(kept_run "$work")"

# THE CLIENT-HOME SEED. A fresh home stops on onboarding, the placeholder
# key approval, and the folder-trust screen; the driver pre-answers exactly
# those three and nothing else. The default placeholder is 21 characters,
# so its approval entry is its trailing 20 -- the form the client stores. Asserted on the file the client would read,
# with the key and workspace read back from what the run actually used, so
# a seed for the wrong key suffix or the wrong directory is a red here.
seed="$kept/client-home/.claude.json"
if [ -n "$kept" ] && [ -f "$seed" ]; then
    seed_verdict="$(python3 - "$seed" "$kept/work" <<'PY'
import json
import os
import sys

state = json.load(open(sys.argv[1], encoding="utf-8"))
workspace = os.path.realpath(sys.argv[2])
problems = []
if sorted(state) != ["customApiKeyResponses", "hasCompletedOnboarding", "projects"]:
    problems.append("keys=" + ",".join(sorted(state)))
if state.get("hasCompletedOnboarding") is not True:
    problems.append("onboarding")
if state.get("customApiKeyResponses") != {"approved": ["outectl-driver-local"], "rejected": []}:
    problems.append("key-approval")
if state.get("projects") != {workspace: {"hasTrustDialogAccepted": True}}:
    problems.append("trust")
print(" ".join(problems) or "ok")
PY
)"
    check "claude-code: the client home is seeded with only onboarding, key approval, and trust" \
        "ok" "$seed_verdict"
    if grep -qE 'oauth|[Aa]ccount|sk-ant-' "$seed"; then
        fail "claude-code: the client-home seed carries account or credential state"
    else
        echo "PASS: claude-code: the client-home seed carries no account or credential state"
    fi
else
    fail "claude-code: the base-url run left no seeded client home at $seed"
fi

# The bypass-permissions screen opens before the prompt on every tools case
# and its default answer exits the client, so its persisted answer is part
# of the seed: one user-settings key, nothing else.
settings_seed="$kept/client-home/.claude/settings.json"
if [ -n "$kept" ] && [ -f "$settings_seed" ]; then
    check "claude-code: the user settings seed carries only the bypass-screen answer" \
        '{"skipDangerousModePermissionPrompt": true}' \
        "$(python3 -c 'import json,sys; print(json.dumps(json.load(open(sys.argv[1]))))' "$settings_seed" 2>&1)"
    if grep -qE 'oauth|[Aa]ccount|sk-ant-' "$settings_seed"; then
        fail "claude-code: the user settings seed carries account or credential state"
    else
        echo "PASS: claude-code: the user settings seed carries no account or credential state"
    fi
else
    fail "claude-code: the base-url run left no user settings seed at $settings_seed"
fi
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# A LONG local key is approved by its trailing 20 characters, the form the
# client stores; the full value would not match and the prompt would return.
work="$(make_work)"
canned_trace >"$work/canned-trace.log"
rc=0
ROUTECTL_DRIVER_CLIENT_API_KEY="placeholder-prefix-0123456789abcdefghij" \
    driver_run "$work" claude-code.sh plain-turn-01 || rc=$?
check "claude-code: a run with a long local key exits 0" "0" "$rc"
kept="$(kept_run "$work")"
check "claude-code: a long local key is approved by its trailing 20 characters" \
    "0123456789abcdefghij" \
    "$(python3 -c 'import json,sys; print(",".join(json.load(open(sys.argv[1]))["customApiKeyResponses"]["approved"]))' \
        "$kept/client-home/.claude.json" 2>/dev/null)"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# THE KEYSTROKE SCRIPT. The client reads a line and its carriage return
# arriving in one write as a paste, where the return is text rather than
# submit: the turn never sends and the session never ends. Every line the
# script types -- each prompt and the `/exit` -- is therefore written alone,
# followed by a pause, and only then by a carriage return of its own.
work="$(make_work)"
canned_trace_tools >"$work/canned-trace.log"
rc=0
driver_run "$work" claude-code.sh tools-multiturn-01 || rc=$?
check "claude-code: a multi-turn run exits 0" "0" "$rc"
check "claude-code: a no-thinking case switches the client's thinking off" "1" \
    "$(client_get "$work" thinking_disabled | head -1)"
kept="$(kept_run "$work")"
keys_verdict="$(python3 - "$kept/keystrokes.sh" "$CASES/tools-multiturn-01.json" <<'PY'
import json
import shlex
import sys

lines = [line.strip() for line in open(sys.argv[1], encoding="utf-8")]
prompts = [turn["prompt"] for turn in json.load(open(sys.argv[2], encoding="utf-8"))["turns"]]
CR = 'printf "\\r"'
typed = []
problems = []
for i, line in enumerate(lines):
    if not line.startswith("printf ") or line == CR:
        continue
    words = shlex.split(line)
    text = words[-1]
    if "\\r" in line:
        problems.append(f"line {i + 1} types a carriage return with its text")
    if not (i + 2 < len(lines) and lines[i + 1].startswith("sleep ") and lines[i + 2] == CR):
        problems.append(f"line {i + 1} is not followed by a pause and its own carriage return")
    typed.append(text)
if typed != prompts + ["/exit"]:
    problems.append(f"typed={typed!r}")
print(" ".join(problems) or "ok")
PY
)"
check "claude-code: every typed line is submitted by its own later carriage return" "ok" "$keys_verdict"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# A SESSION ALWAYS ENDS. A client still open after the keystroke script has
# typed `/exit` and finished is ended by the driver once the grace runs out,
# and the run fails naming the hang and quoting the session tail, instead of
# holding the cell open. The suite's own wait is bounded too, so a driver
# that lost the bound shows up red here rather than hanging the suite.
work="$(make_work)"
canned_trace >"$work/canned-trace.log"
hang_needle="routectl-stub-hung-client-$$-$RANDOM"
rc=0
SECONDS=0
STUB_CLIENT_HANG="$hang_needle" ROUTECTL_DRIVER_EXIT_GRACE_SECONDS=2 \
    timeout 60 bash -c "$(declare -f driver_run free_port free_port_pair); driver_run \"\$@\"" _ \
    "$work" claude-code.sh plain-turn-01 || rc=$?
hang_elapsed="$SECONDS"
check_ne "claude-code: a session that outlives /exit fails the run" "0" "$rc"
check_ne "claude-code: the suite's own bound did not have to end the run" "124" "$rc"
if [ "$hang_elapsed" -lt 30 ]; then
    echo "PASS: claude-code: the hung session was ended within its bound (${hang_elapsed}s)"
else
    fail "claude-code: the hung session took ${hang_elapsed}s to end"
fi
if grep -qF 'session still open 2s after /exit' "$work/runner.log"; then
    echo "PASS: claude-code: the failure names the session left open after /exit"
else
    fail "claude-code: the failure did not name the session left open after /exit"
    sed -n '1,30p' "$work/runner.log"
fi
if grep -qF 'session.log tail' "$work/runner.log"; then
    echo "PASS: claude-code: the failure quotes the session log tail"
else
    fail "claude-code: the failure did not quote the session log tail"
fi
hang_leftover="$(. "$DRIVERS/lib/common.sh"; driver_processes_matching "$hang_needle")"
if [ -z "$hang_leftover" ]; then
    echo "PASS: claude-code: no hung client outlived the driver"
else
    fail "claude-code: a hung client outlived the driver (pid(s): $(printf '%s' "$hang_leftover" | tr '\n' ' '))"
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# THE WHOLE SESSION ENDS. A client that ignores TERM, or that left a child
# in a process group of its own, must not outlive the bound either: the
# driver ends every process in the client's pty session. Survival is read
# per recorded pid, after the run, so the suite's own wait cannot stand in
# for the driver's cleanup; the suite then reaps any survivor itself.
for hang_mode in ignore-term grandchild; do
    work="$(make_work)"
    canned_trace >"$work/canned-trace.log"
    hang_needle="routectl-stub-hostile-client-$$-$RANDOM"
    : >"$work/hang.pids"
    rc=0
    STUB_CLIENT_HANG="$hang_needle" STUB_CLIENT_HANG_MODE="$hang_mode" \
    STUB_CLIENT_PID_FILE="$work/hang.pids" ROUTECTL_DRIVER_EXIT_GRACE_SECONDS=2 \
        timeout 60 bash -c "$(declare -f driver_run free_port free_port_pair); driver_run \"\$@\"" _ \
        "$work" claude-code.sh plain-turn-01 || rc=$?
    check_ne "claude-code ($hang_mode): the hostile session fails the run" "0" "$rc"
    check_ne "claude-code ($hang_mode): the suite's own bound did not have to end the run" "124" "$rc"
    want_pids=1
    [ "$hang_mode" = grandchild ] && want_pids=2
    check "claude-code ($hang_mode): the stub recorded every pid it left running" \
        "$want_pids" "$(grep -c '^[0-9][0-9]*$' "$work/hang.pids")"
    survivors=""
    while IFS= read -r hang_pid; do
        if [ -n "$hang_pid" ] && [ -d "/proc/$hang_pid" ] &&
            tr '\0' ' ' <"/proc/$hang_pid/cmdline" 2>/dev/null | grep -F -- "$hang_needle" >/dev/null; then
            survivors="$survivors $hang_pid"
            kill -KILL "$hang_pid" 2>/dev/null
        fi
    done <"$work/hang.pids"
    check "claude-code ($hang_mode): no process of the client's session outlived the driver" \
        "" "$survivors"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done

# PACING VALUES ARE BOUNDED WHOLE SECONDS. Each one reaches a `sleep` and the
# session bound, so a value that is empty, negative, fractional, not a
# number, or above the 3600s ceiling refuses the run with exit 2 before any
# client starts. One accepted boundary row per knob is the paired control: a
# value of 3600 passes validation and the run goes on to the daemon check,
# which a closed port refuses with exit 1.
pacing_work="$(mktemp -d)"
mkdir -p "$pacing_work/run/client-home" "$pacing_work/cwd"
pacing_port="$(free_port)"
pacing_run() {
    local knob="$1" value="$2"
    env HOME="$pacing_work/run/client-home" \
        ROUTECTL_DRIVER_CLAUDE_BIN="$pacing_work/no-client" \
        ROUTECTL_BASE_URL="http://127.0.0.1:$pacing_port" \
        ROUTECTL_DRIVER_RUN="$pacing_work/run" \
        ROUTECTL_DRIVER_WORK="$pacing_work/cwd" \
        ROUTECTL_FIXTURE_CASE_ID=plain-turn-01 \
        ROUTECTL_FIXTURE_CONFIG_SHA=deadbeef \
        ROUTECTL_FIXTURE_CONNECTION_MODE=base-url \
        "$knob=$value" \
        bash "$DRIVERS/claude-code.sh" >"$pacing_work/out" 2>&1
}
for knob in ROUTECTL_DRIVER_SETTLE_SECONDS ROUTECTL_DRIVER_TURN_SECONDS \
    ROUTECTL_DRIVER_EXIT_SECONDS ROUTECTL_DRIVER_SUBMIT_SECONDS \
    ROUTECTL_DRIVER_EXIT_GRACE_SECONDS; do
    for value in "" "-1" "1.5" "abc" "3601" "99999999999999999999" " 5"; do
        rc=0
        pacing_run "$knob" "$value" || rc=$?
        check "$knob='$value' is refused with exit 2" "2" "$rc"
        if grep -qF "$knob='$value'" "$pacing_work/out"; then
            echo "PASS: $knob='$value': the refusal names the knob and its value"
        else
            fail "$knob='$value': the refusal did not name the knob and its value"
            sed -n '1,5p' "$pacing_work/out"
        fi
    done
    rc=0
    pacing_run "$knob" 3600 || rc=$?
    check "$knob=3600 passes validation and reaches the daemon check" "1" "$rc"
    if grep -qF 'unreachable' "$pacing_work/out"; then
        echo "PASS: $knob=3600: the run stopped at the closed daemon port"
    else
        fail "$knob=3600: the run did not reach the daemon check"
        sed -n '1,5p' "$pacing_work/out"
    fi
done
rm -rf "$pacing_work"

# THE SESSION TAIL IS INERT. A hung client's last output is quoted to the
# operator's terminal, so the driver passes only tab, newline and printable
# ASCII. The plant carries one of each hostile class -- OSC 8 hyperlink and
# OSC title (ST- and BEL-terminated), DCS, CSI, backspace, carriage return,
# raw C1 bytes, and a UTF-8 encoded C1 -- beside a marker that must survive.
# The driver's stderr is captured on its own, outside the runner's log.
work="$(make_work)"
mkdir -p "$work/tail-run/client-home" "$work/tail-cwd"
tail_port="$(free_port)"
python3 "$work/bin/listener.py" "$tail_port" >/dev/null 2>&1 &
tail_listener=$!
i=0
while [ "$i" -lt 40 ] && ! curl -fsS -m 1 "http://127.0.0.1:$tail_port/health" >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done
tail_marker="tail-marker-$$"
tail_plant='\033]8;;http://plant.invalid/\033\\link\033]8;;\033\\ \033]0;planted-title\007 \033P1$r0m\033\\ \033[31mred\033[0m \033[2J back\010\010 cr\rret \233c \235x\234 \302\233c '"$tail_marker"'\n'
rc=0
(
    cd "$work/repo" || exit 2
    HOME="$work/tail-run/client-home" \
    CLIENT_OUT="$work/client.txt" \
    STUB_CLIENT_HANG="routectl-stub-tail-client-$$" \
    STUB_CLIENT_PLANT="$tail_plant" \
    ROUTECTL_DRIVER_CLAUDE_BIN="$work/bin/client-stub" \
    ROUTECTL_DRIVER_SETTLE_SECONDS=0 \
    ROUTECTL_DRIVER_TURN_SECONDS=0 \
    ROUTECTL_DRIVER_EXIT_SECONDS=0 \
    ROUTECTL_DRIVER_EXIT_GRACE_SECONDS=2 \
    ROUTECTL_BASE_URL="http://127.0.0.1:$tail_port" \
    ROUTECTL_DRIVER_RUN="$work/tail-run" \
    ROUTECTL_DRIVER_WORK="$work/tail-cwd" \
    ROUTECTL_FIXTURE_CASE_ID=plain-turn-01 \
    ROUTECTL_FIXTURE_CONFIG_SHA=deadbeef \
    ROUTECTL_FIXTURE_CONNECTION_MODE=base-url \
        timeout 60 bash scripts/drivers/claude-code.sh
) >"$work/tail.stdout" 2>"$work/tail.stderr" || rc=$?
kill "$tail_listener" 2>/dev/null
wait "$tail_listener" 2>/dev/null
check "claude-code: the planted-tail session fails the run" "1" "$rc"
if grep -qF "$tail_marker" "$work/tail-run/session.log" && grep -qF "$tail_marker" "$work/tail.stderr"; then
    echo "PASS: claude-code: the plant reached the session log and the quoted tail"
else
    fail "claude-code: the plant did not reach both the session log and the quoted tail"
    sed -n '1,10p' "$work/tail.stderr"
fi
check "claude-code: the session log holds the raw plant (ESC bytes present)" \
    "yes" "$(LC_ALL=C grep -q $'\033' "$work/tail-run/session.log" && echo yes || echo no)"
check "claude-code: no byte outside tab, newline and printable ASCII reaches stderr" \
    "0" "$(LC_ALL=C tr -d '\t\n\040-\176' <"$work/tail.stderr" | wc -c | tr -d ' ')"
rm -rf "$work"

# THE SWEEP NEVER LEAVES THE CLIENT'S SESSION. A client can write to the run
# directory and anything else it inherited, so it forges every handover the
# driver could read, naming an unrelated session leader started here. That
# bystander must still be alive after the run, and the client's own
# processes must not be.
work="$(make_work)"
canned_trace >"$work/canned-trace.log"
bystander_needle="routectl-stub-bystander-$$-$RANDOM"
setsid bash -c "exec -a '$bystander_needle' sleep 120" </dev/null >/dev/null 2>&1 &
bystander_pid=$!
sleep 0.3
check "the bystander leads a session of its own" "$bystander_pid" \
    "$(. "$DRIVERS/lib/common.sh"; driver_proc_stat "$bystander_pid" | cut -d' ' -f2)"
forge_needle="routectl-stub-forging-client-$$-$RANDOM"
: >"$work/forge.pids"
rc=0
STUB_CLIENT_HANG="$forge_needle" STUB_CLIENT_HANG_MODE=grandchild \
STUB_CLIENT_FORGE_SID="$bystander_pid" STUB_CLIENT_PID_FILE="$work/forge.pids" \
ROUTECTL_DRIVER_EXIT_GRACE_SECONDS=2 \
    timeout 60 bash -c "$(declare -f driver_run free_port free_port_pair); driver_run \"\$@\"" _ \
    "$work" claude-code.sh plain-turn-01 || rc=$?
check_ne "claude-code (forged session id): the hung run fails" "0" "$rc"
check_ne "claude-code (forged session id): the suite's own bound did not have to end the run" "124" "$rc"
if [ -d "/proc/$bystander_pid" ] &&
    tr '\0' ' ' <"/proc/$bystander_pid/cmdline" 2>/dev/null | grep -F -- "$bystander_needle" >/dev/null; then
    echo "PASS: claude-code (forged session id): the named bystander session is untouched"
else
    fail "claude-code (forged session id): the driver signalled the session the client named"
fi
check "claude-code (forged session id): the stub recorded both pids it left running" \
    "2" "$(grep -c '^[0-9][0-9]*$' "$work/forge.pids")"
forge_survivors=""
while IFS= read -r forge_pid; do
    if [ -n "$forge_pid" ] && [ -d "/proc/$forge_pid" ] &&
        tr '\0' ' ' <"/proc/$forge_pid/cmdline" 2>/dev/null | grep -F -- "$forge_needle" >/dev/null; then
        forge_survivors="$forge_survivors $forge_pid"
        kill -KILL "$forge_pid" 2>/dev/null
    fi
done <"$work/forge.pids"
check "claude-code (forged session id): no process of the client's own session survived" \
    "" "$forge_survivors"
kill -KILL "$bystander_pid" 2>/dev/null
wait "$bystander_pid" 2>/dev/null
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# A HANDOVER THAT FAILS IS LOUD. The pty's leader reports its session on fd
# 9; a leader that reports nothing, or a pid that is not the session it
# leads, stops the run with a named driver error before any client starts,
# rather than running a session the driver could not end. Each row swaps
# the report through the `script` binary the driver resolves from PATH.
# `silent` waits out the driver's 30s handshake read: the pipe's write end
# is still held by the `timeout` above the leader, so no EOF arrives early.
# `unrelated` names a real session leader the driver did not start, which
# only the ancestry check can tell apart from the pty's own.
setsid bash -c "exec -a 'routectl-stub-handshake-bystander-$$' sleep 300" </dev/null >/dev/null 2>&1 &
handshake_bystander=$!
for handshake_row in "silent:exec 9>&-" "forged:printf '1\\n' >&9; exec 9>&-" \
    "foreign:printf '%s\\n' \"\$PPID\" >&9; exec 9>&-" \
    "unrelated:printf '%s\\n' $handshake_bystander >&9; exec 9>&-"; do
    row_name="${handshake_row%%:*}"
    row_report="${handshake_row#*:}"
    work="$(make_work)"
    canned_trace >"$work/canned-trace.log"
    mkdir -p "$work/script-bin"
    cat >"$work/script-bin/script" <<SCRIPT
#!/usr/bin/env bash
# Runs the leader's report, then sits on the ack like a real leader would.
$row_report
IFS= read -r go <&8
[ "\$go" = go ] || exit 97
printf 'client-started\n' >>"$work/client-started"
exit 0
SCRIPT
    chmod +x "$work/script-bin/script"
    rc=0
    PATH="$work/script-bin:$PATH" \
        timeout 60 bash -c "$(declare -f driver_run free_port free_port_pair); driver_run \"\$@\"" _ \
        "$work" claude-code.sh plain-turn-01 || rc=$?
    check_ne "claude-code (handshake $row_name): the run fails" "0" "$rc"
    check_ne "claude-code (handshake $row_name): the suite's own bound did not have to end it" "124" "$rc"
    if grep -qF 'client session handshake failed' "$work/runner.log"; then
        echo "PASS: claude-code (handshake $row_name): the failure names the handshake"
    else
        fail "claude-code (handshake $row_name): the failure did not name the handshake"
        sed -n '1,20p' "$work/runner.log"
    fi
    check "claude-code (handshake $row_name): the client was never started" \
        "no" "$([ -f "$work/client-started" ] && echo yes || echo no)"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done
check "the handshake bystander is still running" "yes" \
    "$([ -d "/proc/$handshake_bystander" ] && echo yes || echo no)"
kill -KILL "$handshake_bystander" 2>/dev/null
wait "$handshake_bystander" 2>/dev/null

work="$(make_work)"
# A front-proxy fixture must prove TRANSIT, not just intent: the rig refuses
# one whose captured ingress headers carry no seam header. The case also
# claims `thinking`, so the trace carries both.
canned_trace_thinking | with_seam_header >"$work/canned-trace.log"
rc=0
# The runner owns both proxy carriers now: it probes the MITM port and
# points the CA at the path the daemon mints under the run's XDG root.
# The inherited bearer is what makes the placeholder assertion below
# non-vacuous, and the front-proxy LANE is what the mode/config coherence
# check requires.
DRIVER_LANE=anthropic-api.front-proxy \
ANTHROPIC_AUTH_TOKEN="inherited-carrier-must-not-survive" \
    driver_run "$work" claude-code.sh thinking-01 --connection-mode front-proxy || rc=$?
check "claude-code: a front-proxy run exits 0" "0" "$rc"
proxy_url="$(client_get "$work" https_proxy | head -1)"
case "$proxy_url" in
    http://127.0.0.1:[0-9]*)
        echo "PASS: claude-code: front-proxy reaches the client as HTTPS_PROXY" ;;
    *)
        fail "claude-code: HTTPS_PROXY is '$proxy_url', not the runner's MITM listener"
        ;;
esac
case "$(client_get "$work" node_ca | head -1)" in
    */daemon-xdg/routectl/mitm-certs/current/mitm-ca-cert.pem)
        echo "PASS: claude-code: front-proxy points the client at the run-minted CA" ;;
    *)
        fail "claude-code: NODE_EXTRA_CA_CERTS is '$(client_get "$work" node_ca | head -1)'"
        ;;
esac
check "claude-code: front-proxy does not also set a direct base url" \
    "" "$(client_get "$work" base_url | head -1)"
# The seam's admission gate rejects an x-api-key-only request before body
# parse, so the bearer carrier must reach the client -- and it must be the
# driver's own placeholder rather than whatever the caller's environment
# had inherited, which the unconditional unset clears first.
check "claude-code: front-proxy exports the bearer carrier the seam admits on" \
    "routectl-driver-front-proxy-placeholder-not-a-token" \
    "$(client_get "$work" bearer | head -1)"
check "claude-code: front-proxy still exports the client's api key too" \
    "yes" "$(client_get "$work" api_key_set | head -1)"
# The landing lane is NORMALIZED by the rig from the trace's
# provider_kind, not copied from the runner's --lane, so the front-proxy
# lane's fixture still lands under the provider lane.
meta="$(landed_meta "$work" thinking-01 claude-code.sh anthropic-api.front-proxy)"
if [ -f "$meta" ]; then
    check "claude-code: front-proxy reaches the fixture pin" "front-proxy" \
        "$(meta_get "$meta" client.connection_mode)"
else
    fail "claude-code: the front-proxy run landed no fixture"
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# A caller whose client validates the carrier's shape can pass its own
# value through. Without this leg the placeholder assertion above would
# hold equally against an arm that hardcoded the constant.
work="$(make_work)"
canned_trace_thinking | with_seam_header >"$work/canned-trace.log"
rc=0
DRIVER_LANE=anthropic-api.front-proxy \
ROUTECTL_DRIVER_CLIENT_BEARER="caller-supplied-placeholder" \
    driver_run "$work" claude-code.sh thinking-01 --connection-mode front-proxy || rc=$?
check "claude-code: a front-proxy run with a caller-supplied bearer exits 0" "0" "$rc"
check "claude-code: a caller-supplied bearer replaces the placeholder" \
    "caller-supplied-placeholder" "$(client_get "$work" bearer | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# Paired refusal: a DRIVER given front-proxy mode without the carriers
# must FAIL rather than fall back to base-url. The runner always supplies
# both now, so the only honest way to reach this arm is a direct driver
# invocation with the runner's contract hand-set minus the carriers --
# which is also the shape of the real failure it guards (a driver run
# outside the runner). A live listener is required, because the driver's
# own daemon precondition fires before its mode check. The success case
# above is what keeps this from passing against a driver that refuses
# front-proxy outright.
work="$(make_work)"
fp_port="$(free_port)"
python3 "$work/bin/listener.py" "$fp_port" >/dev/null 2>&1 &
fp_listener=$!
i=0
while [ "$i" -lt 40 ] && ! curl -fsS -m 1 "http://127.0.0.1:$fp_port/health" >/dev/null 2>&1; do
    sleep 0.1
    i=$((i + 1))
done
rc=0
DIRECT_MODE=front-proxy DIRECT_CASE=thinking-01 \
    direct_run "$work" claude-code.sh "http://127.0.0.1:$fp_port" || rc=$?
check_ne "claude-code: front-proxy with no proxy url aborts" "0" "$rc"
if grep -qF 'ROUTECTL_DRIVER_PROXY_URL' "$work/direct.log"; then
    echo "PASS: claude-code: the refusal names the missing proxy url"
else
    fail "claude-code: the refusal did not name the missing proxy url"
    sed -n '1,15p' "$work/direct.log"
fi
kill "$fp_listener" 2>/dev/null
wait "$fp_listener" 2>/dev/null
rm -rf "$work"

# An unsupported mode is a refusal, not a silent base-url run.
work="$(make_work)"
rc=0
driver_run "$work" claude-code.sh thinking-01 --connection-mode sidecar || rc=$?
check_ne "claude-code: an unsupported connection mode aborts" "0" "$rc"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# ---------------------------------------------------------------------
# Part 6: the case's knobs actually reach the client
# ---------------------------------------------------------------------
# A knob the driver read but never applied would make the whole set
# decorative: every case would capture the same shape under a different id.

work="$(make_work)"
driver_run "$work" claude-code-print.sh tools-multiturn-01 || true
check "a multi-turn case invokes the client once per turn" "2" \
    "$(client_get "$work" argv | wc -l)"
# The client's stdin must be EMPTY on every invocation. The stub drains it,
# so a driver that let the client inherit the turn loop's own stdin shows
# up here as a non-zero byte count on turn 1 -- and as one invocation
# instead of two above, since the drained bytes are the remaining prompts.
# This is what makes the once-per-turn assertion non-vacuous: without a
# draining stub it passed against a stub that could not exhibit the bug.
turn_stdin="$(client_get "$work" stdin_bytes | tr '\n' ',')"
check "the client sees no stdin on any turn" "0,0," "$turn_stdin"
unset turn_stdin
if client_get "$work" argv | sed -n '2p' | grep -- '--resume' >/dev/null; then
    echo "PASS: a multi-turn print run resumes rather than reopening"
else
    fail "a multi-turn print run did not resume the first turn's session"
fi
# Each turn carries ITS OWN prompt, not the concatenation. The collapsed
# shape put both prompts in one argv, which the count assertion above
# catches only because the loop then ran once -- a driver that passed both
# prompts to each of two invocations would satisfy the count.
if client_get "$work" argv | sed -n '1p' | grep -F 'notes-beta.txt' >/dev/null; then
    fail "the first turn's argv carries the SECOND turn's prompt"
else
    echo "PASS: the first turn's argv carries only its own prompt"
fi
if client_get "$work" argv | sed -n '2p' | grep -F 'notes-beta.txt' >/dev/null; then
    echo "PASS: the second turn's argv carries the second prompt"
else
    fail "the second turn's argv does not carry the second turn's prompt"
fi
# Paired controls for the forced-off assertions below: a case whose knob is
# TRUE must leave the knob alone, or those assertions would pass against a
# driver that forced everything off unconditionally.
if client_get "$work" argv | grep -- '--disallowed-tools' >/dev/null; then
    fail "a tools case denied the client its tools anyway"
else
    echo "PASS: a tools case leaves the client's tools enabled"
fi
check "a no-thinking case forces the thinking budget to zero" "0" \
    "$(client_get "$work" thinking_tokens | head -1)"
check "a no-thinking case switches the client's thinking off" "1" \
    "$(client_get "$work" thinking_disabled | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# The SECOND driver carrying the same loop shape. Its turn loop feeds the
# client from the same pipe, so it has the same inheritance to get wrong
# and needs its own evidence -- a fix applied to one file leaves the other
# broken, and only this leg says so.
work="$(make_work)"
canned_trace_tools >"$work/canned-trace.log"
driver_run "$work" external-agent-cli.sh tools-multiturn-01 || true
check "the agent CLI driver invokes the client once per turn" "2" \
    "$(client_get "$work" argv | wc -l)"
turn_stdin="$(client_get "$work" stdin_bytes | tr '\n' ',')"
check "the agent CLI's client sees no stdin on any turn" "0,0," "$turn_stdin"
unset turn_stdin
if client_get "$work" argv | sed -n '1p' | grep -F 'notes-beta.txt' >/dev/null; then
    fail "the agent CLI's first turn carries the SECOND turn's prompt"
else
    echo "PASS: the agent CLI's first turn carries only its own prompt"
fi
if client_get "$work" argv | sed -n '2p' | grep -- '--continue' >/dev/null; then
    echo "PASS: the agent CLI's later turn continues the session"
else
    fail "the agent CLI's later turn did not continue the session"
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

work="$(make_work)"
driver_run "$work" claude-code-print.sh thinking-01 || true
if client_get "$work" argv | grep -- '--effort' >/dev/null; then
    echo "PASS: a thinking case asks the client for extended thinking"
else
    fail "a thinking case did not ask the client for extended thinking"
fi
check "a thinking case hands the client a non-zero thinking budget" "8192" \
    "$(client_get "$work" thinking_tokens | head -1)"
check "a thinking case leaves the client's thinking switch unset" "unset" \
    "$(client_get "$work" thinking_disabled | head -1)"
# The wildcard, not a name list: an enumeration cannot deny a tool the
# client grew after this file was written, and the list it replaced leaked
# 16 tools onto the wire under a case asking for none.
if client_get "$work" argv | grep -F -- '--disallowed-tools *' >/dev/null; then
    echo "PASS: a no-tools case denies the client every tool by wildcard"
else
    fail "a no-tools case did not deny the client its tools by wildcard"
fi
check "a no-cache case forces prompt caching off in the client's environment" "1" \
    "$(client_get "$work" caching_disabled | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

work="$(make_work)"
CLAUDE_CODE_DISABLE_THINKING=1 driver_run "$work" claude-code-print.sh thinking-01 || true
check "a thinking case clears an inherited thinking switch" "unset" \
    "$(client_get "$work" thinking_disabled | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

work="$(make_work)"
driver_run "$work" claude-code-print.sh large-context-01 || true
padding_files="$(client_get "$work" filler | head -1)"
if [ -n "$padding_files" ] && [ "$padding_files" -gt 0 ]; then
    echo "PASS: a large-context case materializes its filler in the throwaway cwd"
else
    echo "FAIL: a large-context case left the client nothing large to read"
    fails=$((fails + 1))
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# --- effort: the case's level reaches every matrix driver's client ------
# Planted copies of thinking-01 and plain-turn-01 carry the effort knob, so
# the committed case set is never the input. A row's argv fragment is the
# flag spelling that driver's pinned client documents.

plant_effort_case() {
    python3 - "$1/repo/scripts/drivers/cases/$2.json" "$2" "$3" "$4" <<'PY'
import json, sys
path, case_id, base, effort = sys.argv[1:5]
with open(path.rsplit("/", 1)[0] + "/" + base + ".json") as fh:
    case = json.load(fh)
case["case_id"] = case_id
case["knobs"]["effort"] = json.loads(effort)
with open(path, "w") as fh:
    json.dump(case, fh)
PY
}

# The client argv lines of one run of `$2` on `$5`, with the lane and
# ingress pin the driver needs to reach its client.
# args: <work> <driver> <lane> <ingress> <case-id>
effort_argv() {
    DRIVER_LANE="$3" DRIVER_EXPECTED_INGRESS="$4" \
        driver_run "$1" "$2" "$5" >/dev/null 2>&1 || true
    client_get "$1" argv
}

has_fragment() {
    if grep -qF -- "$2" <<<"$1"; then echo yes; else echo no; fi
}

EFFORT_FLAGS_RE='--effort|--reasoning|--thinking|model_reasoning_effort'

# driver|lane|ingress|argv fragment for "low"|fragment for a thinking case with no effort
EFFORT_ROWS='claude-code.sh|anthropic-api|anthropic|--effort low|--effort high
claude-code-print.sh|anthropic-api|anthropic|--effort low|--effort high
codex.sh|anthropic-api|openai-responses|-c model_reasoning_effort="low"|-
hermes-anthropic.sh|anthropic-api|anthropic|--reasoning low|--reasoning high
hermes-responses.sh|openai-responses|openai-responses|--reasoning low|--reasoning high
hermes-chat.sh|openai-compat|openai|--reasoning low|--reasoning high
pi-anthropic.sh|anthropic-api|anthropic|--thinking low|--thinking high
pi-responses.sh|openai-responses|openai-responses|--thinking low|--thinking high
pi-chat.sh|openai-compat|openai|--thinking low|--thinking high'

while IFS='|' read -r driver lane ingress low_frag null_frag; do
    work="$(make_work)"
    plant_effort_case "$work" effort-low thinking-01 '"low"'
    argv="$(effort_argv "$work" "$driver" "$lane" "$ingress" effort-low)"
    check "$driver: an effort-low case carries the level on the client argv" "yes" \
        "$(has_fragment "$argv" "$low_frag")"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    work="$(make_work)"
    argv="$(effort_argv "$work" "$driver" "$lane" "$ingress" thinking-01)"
    [ -n "$argv" ] || fail "$driver: the null-effort thinking run never reached the client"
    if [ "$null_frag" = - ]; then
        check "$driver: a thinking case with no effort sends no effort override" "no" \
            "$(has_fragment "$argv" model_reasoning_effort)"
    else
        check "$driver: a thinking case with no effort still carries high" "yes" \
            "$(has_fragment "$argv" "$null_frag")"
    fi
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    work="$(make_work)"
    argv="$(effort_argv "$work" "$driver" "$lane" "$ingress" plain-turn-01)"
    [ -n "$argv" ] || fail "$driver: the plain-turn run never reached the client"
    check "$driver: a plain-turn case carries no effort flag" "no" \
        "$(grep -qE -- "$EFFORT_FLAGS_RE" <<<"$argv" && echo yes || echo no)"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$EFFORT_ROWS"

# The operator's level override reaches the client for a thinking case
# with no effort knob (the control), and a set knob wins over it. One row
# per code path that reads the override: lib/hermes.sh, lib/pi.sh, and
# external-agent-cli.sh (through hermes-anthropic.sh).
EFFORT_OVERRIDE_ROWS='hermes-chat.sh|openai-compat|openai|--reasoning
pi-chat.sh|openai-compat|openai|--thinking
hermes-anthropic.sh|anthropic-api|anthropic|--reasoning'

while IFS='|' read -r driver lane ingress flag; do
    work="$(make_work)"
    argv="$(ROUTECTL_DRIVER_AGENT_REASONING_LEVEL=max \
        effort_argv "$work" "$driver" "$lane" "$ingress" thinking-01)"
    check "$driver: the level override reaches a thinking case with no effort" "yes" \
        "$(has_fragment "$argv" "$flag max")"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    work="$(make_work)"
    plant_effort_case "$work" effort-low thinking-01 '"low"'
    argv="$(ROUTECTL_DRIVER_AGENT_REASONING_LEVEL=max \
        effort_argv "$work" "$driver" "$lane" "$ingress" effort-low)"
    check "$driver: a set effort knob wins over the level override" "yes" \
        "$(has_fragment "$argv" "$flag low")"
    check "$driver: a set effort knob leaves no overridden level behind" "no" \
        "$(has_fragment "$argv" "$flag max")"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$EFFORT_OVERRIDE_ROWS"
unset argv

# --- switch_model: turn 1 asks switch-from, later turns switch-target ----
# A planted copy of tools-multiturn-01 with switch_model true, so the
# committed case set is never the input. A row names the model flag and the
# resume fragment that driver's turn 2 must still carry.

plant_switch_case() {
    python3 - "$1/repo/scripts/drivers/cases" <<'PY2'
import json, sys
root = sys.argv[1]
with open(root + "/tools-multiturn-01.json") as fh:
    case = json.load(fh)
case["case_id"] = "switch-two-turn"
case["knobs"]["switch_model"] = True
with open(root + "/switch-two-turn.json", "w") as fh:
    json.dump(case, fh)
PY2
}

# One invocation's argv carries `flag value` as adjacent words.
argv_has() {
    if grep -qF -- " $2 $3 " <<<" $1 "; then echo yes; else echo no; fi
}

# driver|lane|ingress|model flag|resume fragment|request model
SWITCH_ROWS='claude-code-print.sh|anthropic-api|anthropic|--model|--resume|claude-opus-5-5
codex.sh|anthropic-api|openai-responses|--model|exec resume --last|gpt-6.2-sol
pi-anthropic.sh|anthropic-api|anthropic|--model|-c|claude-opus-5-5
pi-responses.sh|openai-responses|openai-responses|--model|-c|claude-opus-5-5
pi-chat.sh|openai-compat|openai|--model|-c|claude-opus-5-5
external-agent-cli.sh|anthropic-api|anthropic|-m|--continue|claude-opus-5-5'

while IFS='|' read -r driver lane ingress flag resume request; do
    work="$(make_work)"
    plant_switch_case "$work"
    argv="$(effort_argv "$work" "$driver" "$lane" "$ingress" switch-two-turn)"
    check "$driver: a 2-turn switch case runs the client twice" "2" "$(grep -c . <<<"$argv")"
    turn1="$(sed -n 1p <<<"$argv")"
    turn2="$(sed -n 2p <<<"$argv")"
    check "$driver: switch turn 1 asks switch-from" "yes" "$(argv_has "$turn1" "$flag" switch-from)"
    check "$driver: switch turn 1 does not ask switch-target" "no" "$(has_fragment "$turn1" switch-target)"
    check "$driver: switch turn 2 asks switch-target" "yes" "$(argv_has "$turn2" "$flag" switch-target)"
    check "$driver: switch turn 2 does not ask switch-from" "no" "$(has_fragment "$turn2" switch-from)"
    check "$driver: switch turn 2 still resumes" "yes" "$(has_fragment " $turn2 " " $resume ")"
    kept="$(kept_run "$work")"
    case "$driver" in
        pi-responses.sh|pi-chat.sh)
            check "$driver: a switch case lists both ids in models.json" '["switch-from", "switch-target"]' \
                "$(python3 -c 'import json,sys; print(json.dumps([m["id"] for m in json.load(open(sys.argv[1]))["providers"]["routectl"]["models"]]))' \
                    "$kept/client-home/.pi/agent/models.json" 2>&1)"
            ;;
    esac
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    work="$(make_work)"
    argv="$(effort_argv "$work" "$driver" "$lane" "$ingress" tools-multiturn-01)"
    check "$driver: a non-switch 2-turn case runs the client twice" "2" "$(grep -c . <<<"$argv")"
    check "$driver: a non-switch case asks the request model on every turn" "2" \
        "$(while IFS= read -r line; do argv_has "$line" "$flag" "$request"; done <<<"$argv" | grep -c yes)"
    check "$driver: a non-switch case never asks a switch id" "no" "$(has_fragment "$argv" switch-)"
    kept="$(kept_run "$work")"
    case "$driver" in
        pi-responses.sh|pi-chat.sh)
            check "$driver: a non-switch case lists only the request model in models.json" '["claude-opus-5-5"]' \
                "$(python3 -c 'import json,sys; print(json.dumps([m["id"] for m in json.load(open(sys.argv[1]))["providers"]["routectl"]["models"]]))' \
                    "$kept/client-home/.pi/agent/models.json" 2>&1)"
            ;;
    esac
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$SWITCH_ROWS"

# Drivers whose client cannot change model between turns refuse a switch
# case by name before the client runs: interactive claude-code keeps one
# session across turns, hermes refuses a resumed session whose -m differs,
# and external-agent-cli with no model flag cannot name a turn's model.
# The non-switch control on the same row proves the client is reachable.
# args: <no model flag: yes|no> <work> <driver> <lane> <ingress> <case-id>
refused_run() {
    (
        [ "$1" = no ] || export STUB_AGENT_MODEL_FLAG=
        DRIVER_LANE="$4" DRIVER_EXPECTED_INGRESS="$5" driver_run "$2" "$3" "$6"
    ) >/dev/null 2>&1
}

# driver|lane|ingress|no model flag
SWITCH_REFUSED_ROWS='claude-code.sh|anthropic-api|anthropic|no
hermes-anthropic.sh|anthropic-api|anthropic|no
hermes-responses.sh|openai-responses|openai-responses|no
hermes-chat.sh|openai-compat|openai|no
external-agent-cli.sh|anthropic-api|anthropic|yes'

while IFS='|' read -r driver lane ingress nomodel; do
    work="$(make_work)"
    plant_switch_case "$work"
    rc=0
    refused_run "$nomodel" "$work" "$driver" "$lane" "$ingress" switch-two-turn || rc=$?
    check_ne "$driver: a switch case exits non-zero" "0" "$rc"
    check "$driver: the refusal names the switch_model knob" "yes" \
        "$(grep -qF 'knobs.switch_model' "$work/runner.log" && echo yes || echo no)"
    check "$driver: a refused switch case never invokes the client" "0" \
        "$(client_get "$work" argv | grep -c .)"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    work="$(make_work)"
    refused_run "$nomodel" "$work" "$driver" "$lane" "$ingress" plain-turn-01 || true
    check_ne "$driver: control: a non-switch case reaches the client" "0" \
        "$(client_get "$work" argv | grep -c .)"
    kept="$(kept_run "$work")"; [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$SWITCH_REFUSED_ROWS"
unset argv turn1 turn2

# --- mcp-tools: every client is handed the server, a session with no
# finished call to it fails, and its death is checked ----------------------

# What the driver told its client to run, started and asked to add 17 and
# 25: the config is read where that client reads it, so a config the client
# could not use answers nothing. Prints `<sum> <exposure>`, the exposure
# being the client's own setting for declaring the tools to the model.
# args: <kind: claude|codex|pi|hermes> <kept run> <client.txt>
mcp_config_probe() {
    python3 - "$@" <<'PY'
import json, re, subprocess, sys

kind, run, client = sys.argv[1:4]
argv = next(l for l in open(client, encoding="utf-8") if l.startswith("invocation argv="))


def load(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


# No tomllib: CI's Python predates it. Takes only what codex.sh writes, a
# dotted bare key set to an escape-free string or an array of them, where
# TOML and JSON agree on the value; anything else, or a key set twice, fails.
STRING = r'"[^"\\]*"'
OVERRIDE = re.compile(rf"([\w-]+(?:\.[\w-]+)*)=({STRING}|\[{STRING}(?:,{STRING})*\])", re.ASCII)


def codex_config(overrides):
    config = {}
    for override in overrides:
        match = OVERRIDE.fullmatch(override)
        if not match:
            sys.exit(f"unsupported codex override: {override}")
        *parents, leaf = match.group(1).split(".")
        table = config
        for name in parents:
            table = table.setdefault(name, {})
        if leaf in table:
            sys.exit(f"codex override set twice: {override}")
        table[leaf] = json.loads(match.group(2))
    return config


if kind == "claude":
    path = re.search(r"--mcp-config (\S+) --strict-mcp-config", argv).group(1)
    servers, exposure = load(path)["mcpServers"], "client-default"
elif kind == "codex":
    config = codex_config(re.findall(r"-c (\S+=\S+)", argv))
    servers = config["mcp_servers"]
    exposure = ",".join(config["features"]["code_mode"]["direct_only_tool_namespaces"])
elif kind == "pi":
    servers = load(f"{run}/client-home/.pi/agent/mcp.json")["mcpServers"]
    exposure = servers["fixture"]["exposure"]
else:
    config = load(f"{run}/client-home/.hermes/config.yaml")
    servers, exposure = config["mcp_servers"], "tool_search=" + config["tools"]["tool_search"]["enabled"]
server = servers["fixture"]
call = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "add", "arguments": {"a": 17, "b": 25}}}
done = subprocess.run([server["command"], *server["args"]], input=json.dumps(call) + "\n",
                      capture_output=True, text=True, timeout=10)
print(json.loads(done.stdout)["result"]["content"][0]["text"], exposure)
PY
}

# End a stub's leaked process by the exact PID this probe finds -- never a
# pattern kill, per the same rule the driver's own check follows.
kill_leaked() {
    local dir
    for dir in /proc/[0-9]*; do
        [ -r "$dir/cmdline" ] || continue
        if tr '\0' ' ' <"$dir/cmdline" 2>/dev/null | grep -F -- "$1" >/dev/null; then
            kill "${dir#/proc/}" 2>/dev/null || true
        fi
    done
}

# driver | lane | expected ingress | trace using the tool | the same
# client's trace without it | config kind | the exposure setting
MCP_ROWS='claude-code.sh|anthropic-api|anthropic|canned_trace_mcp_search|canned_trace_tools|claude|client-default
claude-code-print.sh|anthropic-api|anthropic|canned_trace_mcp_search|canned_trace_tools|claude|client-default
codex.sh|openai-responses|openai-responses|canned_trace_mcp_codex|canned_trace_openai_responses_tools|codex|mcp__fixture
pi-anthropic.sh|anthropic-api|anthropic|canned_trace_mcp_messages|canned_trace_tools|pi|direct
pi-chat.sh|openai-compat|openai|canned_trace_mcp_chat|canned_trace_openai_chat_tools|pi|direct
pi-responses.sh|openai-responses|openai-responses|canned_trace_mcp_responses|canned_trace_openai_responses_tools|pi|direct
hermes-anthropic.sh|anthropic-api|anthropic|canned_trace_mcp_messages|canned_trace_tools|hermes|tool_search=off
hermes-chat.sh|openai-compat|openai|canned_trace_mcp_chat|canned_trace_openai_chat_tools|hermes|tool_search=off
hermes-responses.sh|openai-responses|openai-responses|canned_trace_mcp_responses|canned_trace_openai_responses_tools|hermes|tool_search=off'
check "every driver but the arbitrary-client one has an mcp-tools row" \
    "$(for driver in "${DRIVER_FILES[@]}"; do basename "$driver"; done | grep -vx external-agent-cli.sh | sort)" \
    "$(cut -d'|' -f1 <<<"$MCP_ROWS" | sort)"

while IFS='|' read -r driver lane ingress used bare kind exposure; do
    work="$(make_work)"
    "$used" >"$work/canned-trace.log"
    rc=0
    CODEX_HOME="$work/operator-codex" \
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" mcp-tools-01 || rc=$?
    check "$driver: a session that used the MCP tools exits 0" "0" "$rc"
    kept="$(kept_run "$work")"
    check "$driver: the client's own config starts the server and add answers" "42 $exposure" \
        "$(mcp_config_probe "$kind" "$kept" "$work/client.txt" 2>&1 | tail -1)"
    [ "$driver" != codex.sh ] ||
        check "$driver: an inherited CODEX_HOME never reaches the client" "unset,unset," \
            "$(client_get "$work" codex_home | tr '\n' ',')"
    check "$driver: the session that used them lands a fixture" "yes" \
        "$([ -f "$(landed_meta "$work" mcp-tools-01 "$driver" "$lane" "$lane")" ] && echo yes || echo no)"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    # The same session stopped short of each step. The driver itself fails
    # it and names the step, so the cell's recorded driver exit keeps it from
    # counting as coverage, and a client that was never connected does not
    # read like a model that never called the tool.
    for short in "-|never offered" "offered|was offered but never called" \
        "called|was called but its result was never sent back"; do
        work="$(make_work)"
        if [ "${short%%|*}" = - ]; then "$bare"; else "$used" "${short%%|*}"; fi >"$work/canned-trace.log"
        rc=0
        DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
            driver_run "$work" "$driver" mcp-tools-01 || rc=$?
        check "$driver: a session whose MCP tool ${short#*|} fails in the driver, by name" "4:yes" \
            "$rc:$(grep -F 'no evidence about MCP' "$work/runner.log" | grep -qF "${short#*|}" && echo yes || echo no)"
        kept="$(kept_run "$work")"
        [ -n "$kept" ] && rm -rf "$kept"
        rm -rf "$work"
    done

    # A client that exits 0 and leaves the server running.
    work="$(make_work)"
    "$used" >"$work/canned-trace.log"
    leak_needle="$work/repo/scripts/drivers/stub_mcp.py"
    rc=0
    STUB_CLIENT_LEAK_MCP="$leak_needle" \
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" mcp-tools-01 || rc=$?
    check "$driver: a server that outlives its client fails the run, by name" "4:yes" \
        "$rc:$(grep -qF 'outlived the client that spawned it' "$work/runner.log" && echo yes || echo no)"
    kill_leaked "$leak_needle"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"

    # No other case is given the server.
    work="$(make_work)"
    "$bare" >"$work/canned-trace.log"
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" tools-multiturn-01 || true
    kept="$(kept_run "$work")"
    check "$driver: a case of another pattern is given no MCP server" "ran:no" \
        "$([ -n "$(client_get "$work" argv)" ] && echo ran):$(
            { client_get "$work" argv; cat "$kept"/mcp-config.json "$kept"/client-home/.pi/agent/*.json \
                "$kept"/client-home/.hermes/config.yaml; } 2>/dev/null | grep -qF stub_mcp.py && echo yes || echo no)"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done <<<"$MCP_ROWS"

# hermes's gateway daemon owns the server and outlives each turn, so the
# driver stops the gateway before it looks for the server.
for driver in hermes-anthropic.sh hermes-chat.sh; do
    work="$(make_work)"
    lane=anthropic-api ingress=anthropic used=canned_trace_mcp_messages
    [ "$driver" = hermes-anthropic.sh ] || lane=openai-compat ingress=openai used=canned_trace_mcp_chat
    "$used" >"$work/canned-trace.log"
    leak_needle="$work/repo/scripts/drivers/stub_mcp.py"
    rc=0
    STUB_HERMES_GATEWAY_MCP="$leak_needle" \
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" mcp-tools-01 || rc=$?
    check "$driver: a server the gateway owns is gone once the gateway is stopped" "0:1" \
        "$rc:$(grep -c '^gateway_stop ' "$work/client.txt")"
    kill_leaked "$leak_needle"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done

# A stop that leaves the server running fails the run, and the stop stays
# armed: the one at exit ends the server the first did not.
for driver in hermes-anthropic.sh hermes-chat.sh; do
    work="$(make_work)"
    lane=anthropic-api ingress=anthropic used=canned_trace_mcp_messages
    [ "$driver" = hermes-anthropic.sh ] || lane=openai-compat ingress=openai used=canned_trace_mcp_chat
    "$used" >"$work/canned-trace.log"
    leak_needle="$work/repo/scripts/drivers/stub_mcp.py"
    rc=0
    STUB_HERMES_GATEWAY_MCP="$leak_needle" STUB_HERMES_FIRST_STOP_FAILS=1 \
    DRIVER_LANE="$lane" DRIVER_EXPECTED_INGRESS="$ingress" \
        driver_run "$work" "$driver" mcp-tools-01 || rc=$?
    check "$driver: a failed gateway stop fails the run and is retried at exit" "4:yes:2:gone" \
        "$rc:$(grep -qF 'outlived the client that spawned it' "$work/runner.log" && echo yes || echo no):$(
            grep -c '^gateway_stop ' "$work/client.txt"):$(
            . "$DRIVERS/lib/common.sh"; sleep 0.5
            [ -z "$(driver_processes_matching "$leak_needle")" ] && echo gone || echo running)"
    kill_leaked "$leak_needle"
    kept="$(kept_run "$work")"
    [ -n "$kept" ] && rm -rf "$kept"
    rm -rf "$work"
done

# The trace check reads every ingress body of the run and nothing else.
trace_dir="$(mktemp -d)"
trace_verdict() {
    python3 -B "$VERIFIER" --trace "$1" mcp-tools >/dev/null 2>&1
    echo $?
}
{ canned_trace_tools; canned_trace_mcp_messages; canned_trace_tools; } >"$trace_dir/one-of-three.log"
check "one finished round trip among other requests is enough" "0" "$(trace_verdict "$trace_dir/one-of-three.log")"
canned_trace_mcp_messages | sed 's/ingress request body ingress="anthropic"/outgoing request body provider_kind="anthropic" provider=p/' \
    >"$trace_dir/outgoing.log"
check "a round trip only in routectl's outgoing request does not count" "1" "$(trace_verdict "$trace_dir/outgoing.log")"
# What may stand after a body. The daemon writes the body as the record's
# last field, so nothing may: a cut body, a second record run into the first,
# a field it no longer writes, and its own formatting-failure marker are all
# lines it did not finish as one request.
mcp_finished="$(mcp_body messages finished)"
canned_trace | with_ingress_body "$mcp_finished" >"$trace_dir/whole.log"
check "a body that ends its line counts" "0" "$(trace_verdict "$trace_dir/whole.log")"
while IFS='|' read -r tail_label tail_text; do
    canned_trace | with_ingress_body "$mcp_finished$tail_text" >"$trace_dir/tail.log"
    check "a body followed by $tail_label does not count" "1" "$(trace_verdict "$trace_dir/tail.log")"
done <<'ROWS'
the truncation marker|... [truncated at 64 bytes]
another record|2026-08-26T10:00:00.1Z TRACE request{}: x
a stray brace|}
a field the daemon does not write| redact_prompts_enabled=false
the formatting-failure marker| [field formatting failed]
ROWS
canned_trace | with_ingress_body "${mcp_finished%??????????}... [truncated at 64 bytes]" >"$trace_dir/cut.log"
check "a body the trace cut short does not count" "1" "$(trace_verdict "$trace_dir/cut.log")"
canned_trace | with_ingress_body '{"system":"a\u{200b}b\x7f and \\u{200b}",'"${mcp_finished#?}" >"$trace_dir/hidden.log"
check "a body holding characters the daemon's log escapes still counts" "0" "$(trace_verdict "$trace_dir/hidden.log")"
# The furthest request names the step a run stopped at, whatever its order.
{ canned_trace_tools; canned_trace_mcp_messages called; canned_trace_mcp_messages offered; canned_trace_tools; } \
    >"$trace_dir/furthest.log"
check "the failure names the furthest step any request reached" "1" \
    "$(python3 -B "$VERIFIER" --trace "$trace_dir/furthest.log" mcp-tools 2>&1 | grep -c 'its result was never sent back')"
check "the daemon's writer puts the body last on its line" "body = %truncated, \"ingress request body\" );" \
    "$(sed -n '/^pub fn trace_ingress_body(/,/^}/p' "$EMITTER_SRC" | sed -n '/body = /,/);/p' | tr -s ' \n' ' ' | sed 's/^ //; s/ $//')"
check "an absent trace does not count" "1" "$(trace_verdict "$trace_dir/absent.log")"
rm -rf "$trace_dir"

# --- driver_processes_matching itself: found while alive, gone once dead --

(
    . "$DRIVERS/lib/common.sh"
    unique_needle="drivers-test-probe-$$"
    ( exec -a "$unique_needle" sleep 5 ) &
    probe_pid=$!
    sleep 0.2
    found="$(driver_processes_matching "$unique_needle")"
    if [ "$found" = "$probe_pid" ]; then
        echo "PASS: driver_processes_matching finds a running process by cmdline"
    else
        echo "FAIL: driver_processes_matching found '$found', expected '$probe_pid'"
        exit 1
    fi
    kill "$probe_pid" 2>/dev/null || true
    wait "$probe_pid" 2>/dev/null || true
    found="$(driver_processes_matching "$unique_needle")"
    if [ -z "$found" ]; then
        echo "PASS: driver_processes_matching finds nothing once the process is gone"
    else
        echo "FAIL: driver_processes_matching still reports '$found' after the process exited"
        exit 1
    fi
) || fails=$((fails + 1))

# The filler only reaches the wire as a TOOL RESULT, so every generated file
# must be one the client will return IN FULL. A driven Claude Code refuses a
# file over its own read caps and returns nothing, which is how a padded case
# produced an UNDER-floor body: the observed caps are 262144 bytes, 25000
# content tokens, and a 2000-line default read window. These bounds are
# asserted rather than trusted because a chunk size raised past them
# materializes bytes that cannot leave the disk, and the only symptom is a
# refused capture after real spend.
work="$(make_work)"
driver_run "$work" claude-code-print.sh large-context-01 || true
filler_max_bytes="$(client_get "$work" filler_max_bytes | head -1)"
filler_max_lines="$(client_get "$work" filler_max_lines | head -1)"
if [ -n "$filler_max_bytes" ] && [ "$filler_max_bytes" -gt 0 ] &&
   [ "$filler_max_bytes" -lt 262144 ]; then
    echo "PASS: every generated filler file is under the client's read size cap"
else
    echo "FAIL: a filler file at $filler_max_bytes bytes is not under the 262144 read cap"
    fails=$((fails + 1))
fi
if [ -n "$filler_max_lines" ] && [ "$filler_max_lines" -gt 0 ] &&
   [ "$filler_max_lines" -lt 2000 ]; then
    echo "PASS: every generated filler file is under the client's default read window"
else
    echo "FAIL: a filler file at $filler_max_lines lines is not under the 2000-line window"
    fails=$((fails + 1))
fi
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# Paired control for the filler assertion: a case with zero padding must
# leave NO filler, or the assertion above would pass on a driver that
# always generated it.
work="$(make_work)"
driver_run "$work" claude-code-print.sh plain-turn-01 || true
check "a case with no padding materializes no filler" "0" \
    "$(client_get "$work" filler | head -1)"
check "a case with no cache breakpoints materializes no reference table" "no" \
    "$(client_get "$work" table | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

work="$(make_work)"
driver_run "$work" claude-code-print.sh cache-breakpoints-01 || true
check "a cache-breakpoint case materializes the prefix the turns reuse" "yes" \
    "$(client_get "$work" table | head -1)"
check "a cache-breakpoint case leaves prompt caching enabled" "unset" \
    "$(client_get "$work" caching_disabled | head -1)"
kept="$(kept_run "$work")"
[ -n "$kept" ] && rm -rf "$kept"
rm -rf "$work"

# ---------------------------------------------------------------------
# Part 7: the client-profile seam, and its ordering constraint
# ---------------------------------------------------------------------
# ZERO profiles are committed (the closed set is empty until a cell needs
# one), so every leg here writes a throwaway profile into a throwaway repo.
# What is asserted is the RULE, not any profile: the ordering latch, and
# the forbidden classes the loader refuses.
#
# The ordering is the load-bearing one. `driver_apply_anthropic_connection_mode`
# clears both modes' carriers precisely because the runner forwards the
# caller's environment and an operator who routes their own client through
# routectl already has ANTHROPIC_BASE_URL set. A profile applied AFTER that
# clear could re-set it, and the run would capture the operator's LIVE
# daemon while landing a fixture labelled hermetic.

work="$(make_work)"
PROFILES="$work/repo/scripts/drivers/profiles"
mkdir -p "$PROFILES"

# Exercise the library directly. A profile is a LIBRARY concern -- no
# committed driver loads one yet -- and the two orderings cannot both be
# reached through a driver that hardcodes one of them.
#
# `<order>` is `before` or `after`, naming when the profile is loaded
# relative to the connection-mode apply. Prints the loader's own message on
# failure; returns its exit status.
profile_run() {
    local order="$1" name="$2" rc=0
    (
        set -eu
        cd "$work/repo" || exit 9
        export ROUTECTL_BASE_URL="http://127.0.0.1:1"
        export ROUTECTL_DRIVER_RUN="$work" ROUTECTL_DRIVER_WORK="$work"
        export ROUTECTL_FIXTURE_CASE_ID="plain-turn-01"
        export ROUTECTL_FIXTURE_CONNECTION_MODE="base-url"
        . scripts/drivers/lib/common.sh
        if [ "$order" = before ]; then
            driver_load_client_profile "$name"
            driver_apply_anthropic_connection_mode
        else
            driver_apply_anthropic_connection_mode
            driver_load_client_profile "$name"
        fi
        printf 'base_url=%s\n' "${ANTHROPIC_BASE_URL:-}" >"$work/profile.txt"
        printf 'applied=%s\n' "${PROFILE_PROBE:-unset}" >>"$work/profile.txt"
    ) >"$work/profile.log" 2>&1 || rc=$?
    return "$rc"
}

# The ACCEPTED control comes first: without it, "a late load is refused"
# is satisfiable by a loader that refuses every load.
printf 'PROFILE_PROBE=applied\n' >"$PROFILES/selftest.env"
rm -f "$work/profile.txt"
rc=0
profile_run before selftest || rc=$?
check "a profile loaded BEFORE the connection-mode apply is accepted" "0" "$rc"
check "the accepted profile's key reached the client environment" "applied" \
    "$(sed -n 's/^applied=//p' "$work/profile.txt")"
check "the accepted profile left the mode's own carrier in force" \
    "http://127.0.0.1:1" "$(sed -n 's/^base_url=//p' "$work/profile.txt")"

# The REFUSAL: same profile, same file, only the order changed.
rm -f "$work/profile.txt"
rc=0
profile_run after selftest || rc=$?
check "a profile loaded AFTER the connection-mode apply is refused" "2" "$rc"
if grep -qF 'AFTER the connection-mode apply' "$work/profile.log"; then
    echo "PASS: the late-load refusal names the ordering"
else
    fail "the late-load refusal did not name the ordering"
    sed -n '1,5p' "$work/profile.log"
fi
check "the refused late load exported nothing" "no" \
    "$([ -f "$work/profile.txt" ] && echo yes || echo no)"

# The forbidden classes docs/DEVELOPMENT.md states, each refused by name, each
# against the same accepted-order call the control above proved works --
# so a refusal is attributable to the profile's content and to nothing else.
profile_refuses() {
    local label="$1" body="$2" needle="$3" rc=0
    printf '%s\n' "$body" >"$PROFILES/selftest-bad.env"
    profile_run before selftest-bad || rc=$?
    if [ "$rc" = 0 ]; then
        fail "$label -- the loader ACCEPTED it"
    elif ! grep -qF -- "$needle" "$work/profile.log"; then
        fail "$label -- refused, but the reason did not name '$needle'"
        sed -n '1,5p' "$work/profile.log"
    else
        echo "PASS: $label"
    fi
    rm -f "$PROFILES/selftest-bad.env"
}

# A connection carrier is THE fault this seam exists to prevent: the one
# that would silently repoint the client at the operator's live daemon.
profile_refuses "a profile naming ANTHROPIC_BASE_URL is refused" \
    'ANTHROPIC_BASE_URL=http://127.0.0.1:65535' "connection carrier"
profile_refuses "a profile naming a proxy carrier is refused" \
    'HTTPS_PROXY=http://127.0.0.1:65535' "connection carrier"
profile_refuses "a profile naming the MITM trust path is refused" \
    'NODE_EXTRA_CA_CERTS=/tmp/not-a-ca.pem' "connection carrier"
profile_refuses "a profile naming a provider credential is refused" \
    'ANTHROPIC_API_KEY=sk-not-a-real-key' "credential"
profile_refuses "a profile naming a bearer is refused" \
    'SOME_BEARER=nope' "credential"
# The two substitution legs are single-quoted on purpose: the fixture is
# the LITERAL `$(...)` / backtick a profile would carry, so an expansion
# here would test nothing.
# shellcheck disable=SC2016
profile_refuses "a profile value carrying a shell substitution is refused" \
    'MAX_THINKING_TOKENS=$(id -u)' "shell substitution"
# shellcheck disable=SC2016
profile_refuses "a profile value carrying a backtick is refused" \
    'MAX_THINKING_TOKENS=`id -u`' "shell substitution"
profile_refuses "a profile line that is not key=value is refused" \
    'rm -rf /' "non-key=value line"
profile_refuses "a profile key that is not a variable name is refused" \
    'not a key=1' "invalid key"

# THE ACCEPT SET, drawn from the keys a profile actually exists to carry.
# The credential rule classifies untrusted key NAMES, so moving its
# boundary moves it in both directions: a substring test on `TOKEN` refuses
# `MAX_THINKING_TOKENS`, which is the thinking-tier knob -- a body-shape
# axis and the most likely content of the first real profile. Without these
# legs a tightened rule reads as a stricter gate instead of a broken seam.
profile_accepts() {
    local label="$1" body="$2" rc=0
    printf '%s\n' "$body" >"$PROFILES/selftest-ok.env"
    profile_run before selftest-ok || rc=$?
    if [ "$rc" = 0 ]; then
        echo "PASS: $label"
    else
        fail "$label -- the loader REFUSED it"
        sed -n '1,3p' "$work/profile.log"
    fi
    rm -f "$PROFILES/selftest-ok.env"
}
profile_accepts "the thinking-tier knob is accepted" 'MAX_THINKING_TOKENS=8192'
profile_accepts "a client feature flag is accepted" 'DISABLE_PROMPT_CACHING=1'
profile_accepts "an MCP config path is accepted" 'CLAUDE_MCP_CONFIG=mcp.json'
profile_accepts "a comment and a blank line are accepted" '# a profile
'

# The closed set is closed: a name is a committed profile in this
# directory or it is nothing. No path argument, no traversal.
rc=0
profile_run before no-such-profile || rc=$?
check "an uncommitted profile name is refused" "2" "$rc"
if grep -qF 'no committed client profile' "$work/profile.log"; then
    echo "PASS: the refusal names the missing committed profile"
else
    fail "the refusal did not name the missing committed profile"
fi
rc=0
profile_run before ../config/anthropic-api || rc=$?
check "a profile name with a path component is refused" "2" "$rc"
if grep -qF 'closed set' "$work/profile.log"; then
    echo "PASS: the traversal refusal names the closed set"
else
    fail "the traversal refusal did not name the closed set"
fi
rm -rf "$work"

# ZERO profiles are committed: the closed set stays empty until a cell
# needs one.
committed_profiles="$(find "$DRIVERS/profiles" -maxdepth 1 -name '*.env' 2>/dev/null | wc -l)"
check "the committed profile set is still empty" "0" "$committed_profiles"

if [ "$fails" -gt 0 ]; then
    echo "drivers self-test: $fails failure(s)"
    exit 1
fi
echo "drivers self-test: all assertions passed"
