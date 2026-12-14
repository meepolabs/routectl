#!/usr/bin/env bash
# Self-test for the committed driver lane configs and the per-lane model
# list. Exits 0 when every assertion passes.
#
# Every check runs against the COMMITTED files, and each one is paired
# with a planted copy that must fail it -- a check that cannot fail on a
# broken input proves nothing about the real one.
#
# Needs only python3 (stdlib) and bash; no routectl binary, no network,
# no credential.
#
# Run it from anywhere:
#   bash scripts/drivers/config/lane_configs.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
CHECKER="$HERE/lane_configs.py"
MODELS_TSV="$REPO_ROOT/scripts/wire_watch/models.tsv"
CELLS_TSV="$REPO_ROOT/scripts/wire_watch/cells.tsv"
SOURCES_TSV="$REPO_ROOT/scripts/wire_watch/model_sources.tsv"
PAID_TSV="$REPO_ROOT/scripts/wire_watch/paid_lanes.tsv"

fails=0
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

pass() { echo "PASS: $1"; }
fail() {
    echo "FAIL: $1"
    fails=$((fails + 1))
}

# expect_rc LABEL WANT_RC CMD... -- run CMD, compare its exit code, and
# show its output only on a mismatch.
expect_rc() {
    local label="$1" want="$2" got
    shift 2
    "$@" >"$WORK/out" 2>&1
    got=$?
    if [ "$got" -eq "$want" ]; then
        pass "$label"
    else
        fail "$label -- want exit $want, got $got"
        sed -n '1,30p' "$WORK/out"
    fi
}

# expect_output LABEL NEEDLE -- the last expect_rc output names NEEDLE, so
# a planted failure is caught for the reason it was planted.
expect_output() {
    if grep -qF -- "$2" "$WORK/out"; then
        pass "$1"
    else
        fail "$1 -- output lacks '$2'"
        sed -n '1,30p' "$WORK/out"
    fi
}

# A scratch copy of the config dir, models.tsv, cells.tsv,
# model_sources.tsv and paid_lanes.tsv a planted case may edit.
fresh_copy() {
    rm -rf "$WORK/cfg" "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/sources.tsv" "$WORK/paid.tsv"
    mkdir -p "$WORK/cfg"
    cp "$HERE"/*.toml "$WORK/cfg/"
    cp "$MODELS_TSV" "$WORK/models.tsv"
    cp "$CELLS_TSV" "$WORK/cells.tsv"
    cp "$SOURCES_TSV" "$WORK/sources.tsv"
    cp "$PAID_TSV" "$WORK/paid.tsv"
}

# set_tier NICKNAME TIER -- in the scratch models.tsv, the one row with
# that nickname takes TIER.
set_tier() {
    python3 -I - "$WORK/models.tsv" "$1" "$2" <<'PY'
import sys
path, nick, tier = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    lines = handle.read().split("\n")
hits = [i for i, line in enumerate(lines) if line.split("\t")[1:2] == [nick]]
if len(hits) != 1:
    sys.exit(f"set_tier: want one row for {nick}, found {len(hits)}")
fields = lines[hits[0]].split("\t")
fields[3] = tier
lines[hits[0]] = "\t".join(fields)
with open(path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines))
PY
}

# add_model LANE NICKNAME PROVIDER UPSTREAM -- the scratch lane config
# gains [models.NICKNAME] just above the comment that heads [aliases].
add_model() {
    python3 -I - "$WORK/cfg/$1.toml" "$2" "$3" "$4" <<'PY'
import sys
path, nick, provider, upstream = sys.argv[1:]
anchor = "# A driver selects a candidate"
with open(path, encoding="utf-8") as handle:
    text = handle.read()
if text.count(anchor) != 1:
    sys.exit(f"add_model: no single aliases comment in {path}")
block = f'[models.{nick}]\nprovider = "{provider}"\nupstream = "{upstream}"\n\n'
with open(path, "w", encoding="utf-8") as handle:
    handle.write(text.replace(anchor, block + anchor, 1))
PY
}

# drop_model LANE NICKNAME -- the scratch lane config loses [models.NICKNAME].
drop_model() {
    python3 -I - "$WORK/cfg/$1.toml" "$2" <<'PY'
import re, sys
path, nick = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    text = handle.read()
block = re.compile(r"^\[models\." + re.escape(nick) + r"\]\nprovider = \"[^\"]+\"\nupstream = \"[^\"]+\"\n\n", re.M)
text, count = block.subn("", text)
if count != 1:
    sys.exit(f"drop_model: want one [models.{nick}] in {path}, found {count}")
with open(path, "w", encoding="utf-8") as handle:
    handle.write(text)
PY
}

# set_source LANE COLUMN VALUE -- in the scratch model_sources.tsv, the
# one row for LANE takes VALUE in COLUMN.
set_source() {
    python3 -I - "$WORK/sources.tsv" "$1" "$2" "$3" <<'PY'
import sys
path, lane, column, value = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    lines = handle.read().split("\n")
data = [i for i, line in enumerate(lines) if line and not line.startswith("#")]
header = lines[data[0]].split("\t")
hits = [i for i in data[1:] if lines[i].split("\t")[0] == lane]
if len(hits) != 1:
    sys.exit(f"set_source: want one row for {lane}, found {len(hits)}")
fields = lines[hits[0]].split("\t")
fields[header.index(column)] = value
lines[hits[0]] = "\t".join(fields)
with open(path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines))
PY
}

# source_leaks FILE -- print each model_sources.tsv source value shaped
# like a key, a profile or account reference, or a local path.
source_leaks() {
    awk -F'\t' '!/^#/ && NF == 5 && $1 != "lane" { print $4 }' "$1" |
        grep -E -i \
            -e '(sk-|akia|asia|ghp_|xox[a-z]-|bearer|token|secret|password)' \
            -e '(profile|arn:|@|=|:)' \
            -e '[0-9]{12}' \
            -e '(^|[[:space:]])(/|~|[.][.]?/)' \
            -e '(home|users)/'
}

lane_configs=("$HERE"/*.toml)
RUNNER="$REPO_ROOT/scripts/capture_driver.sh"

# --- every lane's daemon checks every attempt ----------------------------
expect_rc "the runner boots every lane with ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 and no lane config carries [wire_check]" 0 \
    python3 -I "$CHECKER" wire-check "$RUNNER" "${lane_configs[@]}"

grep -v '^  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 \\$' "$RUNNER" >"$WORK/runner-unset.sh"
expect_rc "a runner whose daemon exec lost the variable fails" 1 \
    python3 -I "$CHECKER" wire-check "$WORK/runner-unset.sh" "${lane_configs[@]}"
expect_output "the failure names the missing variable" "sets ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN to None"

sed 's/^  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 \\$/  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=100 \\/' "$RUNNER" \
    >"$WORK/runner-sampled.sh"
expect_rc "a runner sampling 1 in 100 fails" 1 \
    python3 -I "$CHECKER" wire-check "$WORK/runner-sampled.sh" "${lane_configs[@]}"
expect_output "the failure names the wrong rate" "to '100', want '1'"

awk '/^  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1 \\$/ { held = $0; next }
     /^    exec "\$ROUTECTL_BIN"/ { print; if (held) print held; next } { print }' \
    "$RUNNER" >"$WORK/runner-after-exec.sh"
expect_rc "a variable set after the daemon exec, not on it, fails" 1 \
    python3 -I "$CHECKER" wire-check "$WORK/runner-after-exec.sh" "${lane_configs[@]}"

fresh_copy
printf '\n[wire_check]\nsample_one_in = 1\n' >>"$WORK/cfg/openai-responses.toml"
expect_rc "a lane config carrying [wire_check] fails" 1 \
    python3 -I "$CHECKER" wire-check "$RUNNER" "$WORK/cfg/openai-responses.toml"
expect_output "the failure names the retired table" "carries a [wire_check] table"

# --- the anthropic-api twins differ only by [mitm] -----------------------
# Comments and blank lines carry no wire meaning; the [mitm] table is
# dropped wherever it appears.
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
    diff -q <(config_wire_lines "$1") <(config_wire_lines "$2") >/dev/null 2>&1
}
if twins_agree "$HERE/anthropic-api.toml" "$HERE/anthropic-api.front-proxy.toml"; then
    pass "the anthropic-api twins differ only by [mitm] and comments"
else
    fail "the anthropic-api twins differ outside [mitm]"
fi
fresh_copy
sed 's/^upstream = "claude-opus-5-5"$/upstream = "claude-opus-4-7"/' "$HERE/anthropic-api.front-proxy.toml" \
    >"$WORK/cfg/anthropic-api.front-proxy.toml"
if twins_agree "$HERE/anthropic-api.toml" "$WORK/cfg/anthropic-api.front-proxy.toml"; then
    fail "the twin comparison missed an upstream drift on one twin"
else
    pass "the twin comparison catches an upstream drift on one twin"
fi

# --- models.tsv and every cells.tsv lane config are welded --------------
expect_rc "models.tsv, cells.tsv and the lane configs agree" 0 \
    python3 -I "$CHECKER" weld "$MODELS_TSV" "$CELLS_TSV" "$HERE" "$SOURCES_TSV" "$PAID_TSV"

fresh_copy
python3 -I - "$WORK/cfg/bedrock-converse.toml" <<'PY'
import sys
path = sys.argv[1]
with open(path, encoding="utf-8") as handle:
    text = handle.read()
text = text.replace("[aliases]", '[models.converse-unlisted]\nprovider = "bedrock"\nupstream = "anthropic.claude-unlisted"\n\n[aliases]', 1)
with open(path, "w", encoding="utf-8") as handle:
    handle.write(text)
PY
expect_rc "a config model with no models.tsv row fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the unlisted model" "[models.converse-unlisted] has no models.tsv row"

fresh_copy
drop_model bedrock-mantle mantle-gpt-6-2-astra
expect_rc "an extra row with no config model fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the unconfigured nickname" "mantle-gpt-6-2-astra has no [models.mantle-gpt-6-2-astra]"

fresh_copy
add_model bedrock-converse converse-nova-pro bedrock us.amazon.nova-pro-v1:0
expect_rc "a listed row that has a config model fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the listed nickname" "converse-nova-pro is listed but has [models.converse-nova-pro]"

# The weld holds on a non-Bedrock lane too, in both directions.
fresh_copy
sed 's/^\[models\.ollama-gemma4-31b\]$/[models.ollama-gemma4-31b]\nprovider = "ollama"\nupstream = "gemma4:31b"\n\n[models.ollama-unlisted]/' \
    "$HERE/openai-compat.ollama.toml" >"$WORK/cfg/openai-compat.ollama.toml"
expect_rc "a non-Bedrock config model with no models.tsv row fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the unlisted non-Bedrock model" \
    "[models.ollama-unlisted] has no models.tsv row on lane openai-compat.ollama"

fresh_copy
printf 'openai-responses\tfixture-codex-planted\tgpt-planted\textra\tgpt-planted\tno\n' >>"$WORK/models.tsv"
expect_rc "a non-Bedrock extra row with no config model fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the unconfigured non-Bedrock nickname" \
    "fixture-codex-planted has no [models.fixture-codex-planted]"

fresh_copy
sed 's/^anthropic-api\tfixture-sonnet\tclaude-opus-5-5\t/anthropic-api\tfixture-sonnet\tclaude-opus-4-7\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a non-Bedrock upstream that differs from the config fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the mismatched non-Bedrock upstream" \
    "fixture-sonnet upstream 'claude-opus-4-7' != config 'claude-opus-5-5'"

fresh_copy
sed 's/^default  = "fixture-codex"$/default  = "gpt-5-other"/' \
    "$HERE/openai-responses.toml" >"$WORK/cfg/openai-responses.toml"
expect_rc "a non-Bedrock default alias not pointing at the primary fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the non-Bedrock default" \
    "openai-responses.toml: [aliases] default is 'gpt-5-other', want primary 'fixture-codex'"

fresh_copy
grep -vP '^openai-compat\.ollama\t' "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a cells.tsv lane with no models.tsv rows fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the lane without rows" "models.tsv: no rows for lane openai-compat.ollama"

fresh_copy
printf 'openai-compat\tfixture-gpt\tgpt-4o\tprimary\tgpt\tno\n' >>"$WORK/models.tsv"
expect_rc "a models.tsv lane no cells.tsv row names fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the lane outside cells.tsv" "models.tsv: lane 'openai-compat' is not a cells.tsv lane"

# --- six extras per lane, one per family before a second -----------------
fresh_copy
set_tier invoke-claude-sonnet-5 extra
add_model bedrock-invoke invoke-claude-sonnet-5 bedrock us.anthropic.claude-sonnet-5
expect_rc "a lane with seven extras fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the extra count" "lane bedrock-invoke: 7 extras, at most 6"

fresh_copy
set_tier converse-ministral-3-14b listed
drop_model bedrock-converse converse-ministral-3-14b
set_tier converse-claude-opus-5-5 extra
add_model bedrock-converse converse-claude-opus-5-5 bedrock us.anthropic.claude-opus-5-5
expect_rc "a second extra in a family while another family has none fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the doubled family" "lane bedrock-converse: family claude holds 2 extras while"

fresh_copy
set_tier converse-nova-2-lite listed
drop_model bedrock-converse converse-nova-2-lite
set_tier converse-glm-5-3 extra
add_model bedrock-converse converse-glm-5-3 bedrock us.zai.glm-5.3
expect_rc "six extras over six distinct families pass" 0 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"

fresh_copy
grep -P '^bedrock-converse\tconverse-nova-pro\t' "$MODELS_TSV" >>"$WORK/models.tsv"
expect_rc "a nickname twice on a lane fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the duplicate nickname" "duplicate nickname converse-nova-pro on lane bedrock-converse"

fresh_copy
sed 's/\tinvoke-claude-opus-5-5-global\tglobal\.anthropic\.claude-opus-5-5\t/\tinvoke-claude-opus-5-5-global\tus.anthropic.claude-opus-5-5\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
sed 's/^upstream = "global\.anthropic\.claude-opus-5-5"$/upstream = "us.anthropic.claude-opus-5-5"/' \
    "$HERE/bedrock-invoke.toml" >"$WORK/cfg/bedrock-invoke.toml"
expect_rc "an upstream run twice on a lane fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the duplicate upstream" "duplicate upstream us.anthropic.claude-opus-5-5 on lane bedrock-invoke"

fresh_copy
sed 's/\tinvoke-claude-haiku-5-5\t\([^\t]*\)\textra\t/\tinvoke-claude-haiku-5-5\t\1\tprimary\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a lane with two primaries fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the lane's primaries" "lane bedrock-invoke: want exactly one primary"

fresh_copy
sed 's/\tmantle-gpt-6-sol\t\([^\t]*\)\tprimary\t/\tmantle-gpt-6-sol\t\1\textra\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a lane with no primary fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the primary-less lane" "lane bedrock-mantle: want exactly one primary, got []"

# --- every row's tier and family are well formed --------------------------
fresh_copy
sed 's/\tinvoke-claude-haiku-5-5\t\([^\t]*\)\textra\t/\tinvoke-claude-haiku-5-5\t\1\tsweep\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a row with an unknown tier fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the unknown tier" "tier 'sweep' not in ['extra', 'listed', 'primary']"

fresh_copy
sed 's/\tinvoke-claude-haiku-5-5\t\([^\t]*\)\textra\tclaude\t/\tinvoke-claude-haiku-5-5\t\1\textra\t\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a row with an empty family fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the empty family" "family '' must match"

fresh_copy
sed 's/\tmantle-gpt-6-sol\t\([^\t]*\)\tprimary\tgpt\t/\tmantle-gpt-6-sol\t\1\tprimary\tGPT 6\t/' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "a family that is not a lowercase token fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the bad family" "family 'GPT 6' must match"

fresh_copy
awk -F'\t' 'BEGIN { OFS = "\t" } /^#/ || NF == 0 { print; next } { print $1, $2, $3, $4, $6 }' \
    "$MODELS_TSV" >"$WORK/models.tsv"
expect_rc "the old five-column file without family is a parse error" 2 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the error names the wanted header" "header must be ['lane', 'nickname', 'upstream', 'tier', 'family', 'thinking'], got ['lane', 'nickname', 'upstream', 'tier', 'thinking']"

fresh_copy
sed 's/^default = "converse-claude-sonnet-5-5"$/default = "converse-claude-haiku-5-5"/' \
    "$HERE/bedrock-converse.toml" >"$WORK/cfg/bedrock-converse.toml"
expect_rc "a default alias not pointing at the primary fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the default" "[aliases] default is 'converse-claude-haiku-5-5'"

fresh_copy
sed 's/^"claude-\*" = /"invoke-claude-*" = /' "$HERE/bedrock-invoke.toml" >"$WORK/cfg/bedrock-invoke.toml"
expect_rc "an alias glob that prefixes a nickname fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the shadowing glob" "alias glob 'invoke-claude-*' shadows nickname"

fresh_copy
sed 's/^upstream = "openai.gpt-6.2-astra"$/upstream = "openai.gpt-6.2-astral"/' \
    "$HERE/bedrock-mantle.toml" >"$WORK/cfg/bedrock-mantle.toml"
expect_rc "a config upstream that differs from models.tsv fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the mismatched upstream" "mantle-gpt-6-2-astra upstream 'openai.gpt-6.2-astra' != config 'openai.gpt-6.2-astral'"

# --- switch aliases: both or neither, run-tier targets, two formats -----
# set_switch FROM TARGET -- the scratch bedrock-mantle config's switch
# aliases become FROM and TARGET; an empty value leaves that alias out.
# [aliases] is the file's last table, so an appended line lands in it.
set_switch() {
    sed -i '/^"switch-\(from\|target\)" = /d' "$WORK/cfg/bedrock-mantle.toml"
    if [ -n "$1" ]; then printf '"switch-from" = "%s"\n' "$1" >>"$WORK/cfg/bedrock-mantle.toml"; fi
    if [ -n "$2" ]; then printf '"switch-target" = "%s"\n' "$2" >>"$WORK/cfg/bedrock-mantle.toml"; fi
}
weld_scratch() {
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
}

fresh_copy
set_switch mantle-claude-opus-5-5 mantle-gemma-4-26b-a4b
expect_rc "switch aliases across anthropic-messages and openai-chat pass" 0 weld_scratch

fresh_copy
set_switch mantle-gpt-6-sol mantle-gpt-6-2-astra
expect_rc "switch aliases whose targets share a format fail" 1 weld_scratch
expect_output "the failure names the lane and the shared format" \
    "lane bedrock-mantle: aliases 'switch-from' and 'switch-target' share format 'openai-responses'"

fresh_copy
set_switch mantle-claude-opus-5-5 ""
expect_rc "switch-from without switch-target fails" 1 weld_scratch
expect_output "the failure names the lone switch-from" \
    "lane bedrock-mantle: alias 'switch-from' without 'switch-target'"

fresh_copy
set_switch "" mantle-gemma-4-26b-a4b
expect_rc "switch-target without switch-from fails" 1 weld_scratch
expect_output "the failure names the lone switch-target" \
    "lane bedrock-mantle: alias 'switch-target' without 'switch-from'"

fresh_copy
set_switch mantle-claude-opus-5-5 mantle-claude-opus-5
expect_rc "a switch target that is a listed nickname fails" 1 weld_scratch
expect_output "the failure names the listed target" \
    "lane bedrock-mantle: alias 'switch-target' targets 'mantle-claude-opus-5', which is not a primary or extra"

fresh_copy
set_switch mantle-no-such-model mantle-gemma-4-26b-a4b
expect_rc "a switch target that names no nickname fails" 1 weld_scratch
expect_output "the failure names the absent target" \
    "lane bedrock-mantle: alias 'switch-from' targets 'mantle-no-such-model', which is not a primary or extra"

# --- an openrouter.ai provider on a free lane runs free models only ------
# plant_openrouter UPSTREAM [BASE_URL] -- a fresh scratch tree gains a lane
# `openai-compat.openrouter-planted` with one cells.tsv row and one primary model
# running UPSTREAM on a provider at BASE_URL (default the openrouter.ai API).
plant_openrouter() {
    local base_url="${2:-https://openrouter.ai/api/v1}"
    fresh_copy
    grep -P '^hermes-chat\.sh\topenai\topenai-compat\.ollama\t' "$CELLS_TSV" |
        sed 's/openai-compat\.ollama/openai-compat.openrouter-planted/; s/\tollama\tollama-api-key\t/\topenrouter\topenrouter-api-key\t/' \
        >>"$WORK/cells.tsv"
    printf 'openai-compat.openrouter-planted\topenrouter-primary\t%s\tprimary\tgpt-oss\tno\n' "$1" >>"$WORK/models.tsv"
    printf 'openai-compat.openrouter-planted\thand\t2026-12-01\topenrouter.ai models page\thand-unverified\n' >>"$WORK/sources.tsv"
    cat >"$WORK/cfg/openai-compat.openrouter-planted.toml" <<EOF
version = 5

[providers.openrouter]
format     = "openai-chat"
base_url   = "$base_url"
credential = "env://ROUTECTL_DRIVER_OPENROUTER_API_KEY"
auth       = "bearer"

[models.openrouter-primary]
provider = "openrouter"
upstream = "$1"

[aliases]
default = "openrouter-primary"
EOF
}

# set_paid LANE -- the scratch paid_lanes.tsv gains a row for LANE, every
# other column `-`, placed by the header so the row fits any column layout.
set_paid() {
    python3 -I - "$WORK/paid.tsv" "$1" <<'PY'
import sys
path, lane = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    lines = handle.read().rstrip("\n").split("\n")
header = next(line for line in lines if line and not line.startswith("#")).split("\t")
row = ["-"] * len(header)
row[header.index("lane")] = lane
lines.append("\t".join(row))
with open(path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines) + "\n")
PY
}

plant_openrouter "openai/gpt-oss-120b:free"
expect_rc "a free lane running a :free openrouter.ai id passes" 0 weld_scratch

plant_openrouter "openai/gpt-oss-120b"
expect_rc "a free lane running a paid openrouter.ai id fails" 1 weld_scratch
expect_output "the failure names the lane, the model and the id" \
    "lane openai-compat.openrouter-planted is not a paid lane, so openrouter-primary on openrouter.ai provider 'openrouter' must run a ':free' upstream, got 'openai/gpt-oss-120b'"

set_paid openai-compat.openrouter-planted
expect_rc "the same lane passes once paid_lanes.tsv lists it" 0 weld_scratch

cp "$PAID_TSV" "$WORK/paid.tsv"
expect_rc "the same lane fails again once its paid row is gone" 1 weld_scratch
expect_output "the refusal is the free-only rule again" "must run a ':free' upstream"

plant_openrouter "openai/gpt-oss-120b"
sed 's|https://openrouter.ai/api/v1|https://ollama.com/v1|' "$WORK/cfg/openai-compat.openrouter-planted.toml" >"$WORK/or.toml"
mv "$WORK/or.toml" "$WORK/cfg/openai-compat.openrouter-planted.toml"
expect_rc "a non-:free id on a host other than openrouter.ai passes" 0 weld_scratch

# upstream ids on the openrouter.ai API, each with the weld exit it must get
while IFS='|' read -r label upstream want; do
    plant_openrouter "$upstream"
    expect_rc "upstream $label: weld exits $want" "$want" weld_scratch
    if [ "$want" -eq 1 ]; then
        expect_output "upstream $label: the refusal is the free-only rule" "must run a ':free' upstream, got '$upstream'"
    fi
done <<'ROWS'
bare suffix ':free'|:free|1
suffix not at the end 'x:free:extra'|x:free:extra|1
one-character id 'x:free'|x:free|0
ROWS

# base_url hosts for a paid upstream id, each with the weld exit it must
# get: 1 where the host is read as openrouter.ai (port, case, subdomain and
# one trailing dot all are), 0 where it is another host.
while IFS='|' read -r label base_url want; do
    plant_openrouter "openai/gpt-oss-120b" "$base_url"
    expect_rc "host $label: weld exits $want" "$want" weld_scratch
    if [ "$want" -eq 1 ]; then
        expect_output "host $label: the refusal is the free-only rule" "must run a ':free' upstream"
    fi
done <<'ROWS'
upper case with a port|https://OPENROUTER.AI:443/api/v1|1
a subdomain|https://api.openrouter.ai/v1|1
a trailing dot|https://openrouter.ai./api/v1|1
userinfo before the host|https://u@openrouter.ai/api/v1|1
openrouter.ai as a label of another host|https://openrouter.ai.evil.example/api/v1|0
a host that only ends in openrouter.ai|https://notopenrouter.ai/api/v1|0
ROWS

# base_url values whose host the weld cannot read plainly: refused on a
# free lane whatever the upstream, naming the lane and the provider.
while IFS='|' read -r label base_url; do
    plant_openrouter "openai/gpt-oss-120b:free" "$base_url"
    expect_rc "unreadable host $label: weld fails" 1 weld_scratch
    expect_output "unreadable host $label: the failure names the lane and provider" \
        "lane openai-compat.openrouter-planted is not a paid lane, so openrouter-primary's provider 'openrouter' needs a base_url with a plain host"
done <<'ROWS'
a unicode escape for the dot|https://openrouter\u002eai/api/v1
an escaped character after the host|https://openrouter.ai/api\u002fv1
a host with a percent escape|https://openrouter%2Eai/api/v1
ROWS

plant_openrouter "openai/gpt-oss-120b:free"
sed "s|^base_url   = .*|base_url   = 'https://openrouter.ai/api/v1'|" "$WORK/cfg/openai-compat.openrouter-planted.toml" >"$WORK/or.toml"
mv "$WORK/or.toml" "$WORK/cfg/openai-compat.openrouter-planted.toml"
expect_rc "a literal-string base_url on a free lane fails" 1 weld_scratch
expect_output "the literal-string failure names the provider" "provider 'openrouter' needs a base_url with a plain host"

plant_openrouter "openai/gpt-oss-120b" "https://openrouter\\u002eai/api/v1"
set_paid openai-compat.openrouter-planted
expect_rc "an escaped base_url on a paid lane is not held to the free rule" 0 weld_scratch

# --- model_sources.tsv: one well-formed row per models.tsv lane ---------
sources_rows() {
    awk -F'\t' '!/^#/ && NF == 5 && $1 != "lane"' "$SOURCES_TSV"
}
rows_total="$(sources_rows | wc -l)"
rows_hand="$(sources_rows | awk -F'\t' '$2 == "hand" && $5 == "hand-unverified"' | wc -l)"
rows_refreshed="$(sources_rows | awk -F'\t' '$2 == "refreshed" && $5 != "hand-unverified"' | wc -l)"
if [ "$rows_total" -eq 14 ] && [ "$rows_hand" -eq 7 ] && [ "$rows_refreshed" -eq 7 ]; then
    pass "the committed model_sources.tsv has 14 rows: 7 hand and hand-unverified, 7 refreshed with a lookup window"
else
    fail "the committed model_sources.tsv has $rows_total rows, $rows_hand hand and hand-unverified, $rows_refreshed refreshed; want 14, 7 and 7"
fi

if leaks="$(source_leaks "$SOURCES_TSV")"; then
    fail "a committed source value has a key, profile, account id or path shape: $leaks"
else
    pass "no committed source value has a key, profile, account id or path shape"
fi
TILDE='~'
for planted in "aws sts profile routectl-cell" "bedrock list for 123456789012" "$TILDE/keys/aws" \
    "read /home/user/models.txt" "https://docs.aws.amazon.com" "sk-ant-api03-planted" "ops@host"; do
    fresh_copy
    set_source bedrock-invoke source "$planted"
    if source_leaks "$WORK/sources.tsv" >/dev/null; then
        pass "the source scan flags a planted '$planted'"
    else
        fail "the source scan misses a planted '$planted'"
    fi
done

fresh_copy
grep -vP '^openai-compat\.ollama\t' "$SOURCES_TSV" >"$WORK/sources.tsv"
expect_rc "a models.tsv lane with no model_sources.tsv row fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the lane without a source" "no row for models.tsv lane openai-compat.ollama"

fresh_copy
printf 'openai-compat\thand\t2026-10-12\thand-picked in lane config\thand-unverified\n' >>"$WORK/sources.tsv"
expect_rc "a model_sources.tsv row for a lane without models fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the lane without models" "lane 'openai-compat' has no models.tsv rows"

fresh_copy
grep -P '^bedrock-mantle\t' "$SOURCES_TSV" >>"$WORK/sources.tsv"
expect_rc "a lane twice in model_sources.tsv fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names the duplicate lane" "duplicate lane bedrock-mantle"

# planted_source LABEL LANE COLUMN VALUE NEEDLE -- that one field planted
# in a fresh copy fails the weld for the reason NEEDLE names.
planted_source() {
    fresh_copy
    set_source "$2" "$3" "$4"
    expect_rc "$1 fails" 1 \
        python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
    expect_output "the failure names $1" "$5"
}
planted_source "state stale" bedrock-invoke state stale "state 'stale' not in ['hand', 'refreshed']"
planted_source "as_of 2026-13-01" bedrock-converse as_of 2026-13-01 "as_of '2026-13-01' is not a YYYY-MM-DD date"
planted_source "as_of 2026-1-01" bedrock-converse as_of 2026-1-01 "as_of '2026-1-01' is not a YYYY-MM-DD date"
planted_source "an empty source" openai-responses source "" "source is empty"
planted_source "a source with a home path" openai-responses source "$TILDE/lists/models" \
    "source '$TILDE/lists/models' must match"
planted_source "a source with an account id" bedrock-mantle source "bedrock list 123456789012" "hold no 12-digit run"
planted_source "an empty window" anthropic-api window "" "window is empty"
planted_source "an unknown window token" anthropic-api window vendor-lists "window 'vendor-lists' not in"
fresh_copy
set_source bedrock-invoke state hand
set_source bedrock-invoke window bedrock-lifecycle-active
expect_rc "a hand row claiming a lookup window fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names a hand row claiming a lookup window" \
    "a hand list cannot claim window 'bedrock-lifecycle-active'"

fresh_copy
set_source bedrock-invoke state refreshed
set_source bedrock-invoke window hand-unverified
expect_rc "a refreshed row with no lookup window fails" 1 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
expect_output "the failure names a refreshed row with no lookup window" "a refreshed list must name its window"

fresh_copy
set_source bedrock-invoke state refreshed
set_source bedrock-invoke window bedrock-lifecycle-active
set_source bedrock-invoke as_of 2026-12-04
set_source bedrock-invoke source "bedrock.us-west-2.amazonaws.com ListFoundationModels"
set_source openai-responses state refreshed
set_source openai-responses window codex-client-endpoint
set_source openai-compat.ollama state refreshed
set_source openai-compat.ollama window vendor-list
expect_rc "refreshed rows naming each lookup window pass" 0 \
    python3 -I "$CHECKER" weld "$WORK/models.tsv" "$WORK/cells.tsv" "$WORK/cfg" "$WORK/sources.tsv" "$WORK/paid.tsv"
if source_leaks "$WORK/sources.tsv" >/dev/null; then
    fail "the source scan flags a host-and-command source"
else
    pass "the source scan accepts a host-and-command source"
fi

# --- each Bedrock lane names only its key's region -----------------------
expect_rc "Invoke/Converse name only us-west-2 and Mantle only us-east-1" 0 \
    python3 -I "$CHECKER" regions "$HERE"

fresh_copy
sed 's/^cloud      = { name = "aws", region = "us-west-2" }$/cloud      = { name = "aws", region = "us-east-1" }/' \
    "$HERE/bedrock-converse.toml" >"$WORK/cfg/bedrock-converse.toml"
expect_rc "a Converse config in us-east-1 fails" 1 \
    python3 -I "$CHECKER" regions "$WORK/cfg"
expect_output "the failure names the wrong region" "region 'us-east-1', lane allows only 'us-west-2'"

fresh_copy
python3 -I - "$WORK/cfg/bedrock-mantle.toml" <<'PY'
import sys
path = sys.argv[1]
with open(path, encoding="utf-8") as handle:
    lines = handle.read().split("\n")
for index, line in enumerate(lines):
    if line == 'cloud      = { name = "aws", region = "us-east-1" }':
        lines[index] = 'cloud      = { name = "aws", region = "us-west-2" }'
        break
else:
    sys.exit("planted mutation found no mantle cloud line")
with open(path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines))
PY
expect_rc "one Mantle provider in us-west-2 fails" 1 \
    python3 -I "$CHECKER" regions "$WORK/cfg"
expect_output "the failure names the Mantle region" "region 'us-west-2', lane allows only 'us-east-1'"

fresh_copy
sed 's/^cloud      = { name = "aws", region = "us-west-2" }$/cloud      = { region = "us-west-2", name = "aws" }/' \
    "$HERE/bedrock-invoke.toml" >"$WORK/cfg/bedrock-invoke.toml"
expect_rc "a cloud off the one supported spelling fails" 1 \
    python3 -I "$CHECKER" regions "$WORK/cfg"
expect_output "the failure names the unreadable cloud" "[providers.bedrock] cloud is not"

fresh_copy
grep -v '^cloud      = ' "$HERE/bedrock-invoke.toml" >"$WORK/cfg/bedrock-invoke.toml"
expect_rc "a lane config with no cloud fails" 1 \
    python3 -I "$CHECKER" regions "$WORK/cfg"
expect_output "the failure names the missing region" "names no cloud region"

# --- the reader refuses what it does not understand ----------------------
fresh_copy
printf 'models = [\n  "x",\n]\n' >>"$WORK/cfg/bedrock-invoke.toml"
expect_rc "a multi-line value is a parse error, not a silent skip" 2 \
    python3 -I "$CHECKER" regions "$WORK/cfg"

echo
if [ "$fails" -eq 0 ]; then
    echo "lane_configs.test.sh: all checks passed"
    exit 0
fi
echo "lane_configs.test.sh: $fails check(s) failed"
exit 1
