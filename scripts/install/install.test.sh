#!/usr/bin/env bash
# Behavior test for install.sh. Exits 0 when every row passes, non-zero
# otherwise.
#
# No network, no docker. Every row runs the real script under `sh` with a
# clean environment and a PATH this test builds: stub `uname` and `cosign`,
# logging wrappers around the host's checksum tools, a curl wrapper that
# passes file:// URLs to the host curl and refuses every other URL, and
# nothing else. The release is a file:// stage of fake binaries (shell scripts that
# record each run in a marker file), so a row can tell whether the script
# executed a download.
#
# Run it from anywhere:
#   bash scripts/install/install.test.sh

# Row conditions are single-quoted strings that `check` evaluates after the
# case has run, so their variables expand then, not where they are written.
# shellcheck disable=SC2016

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"
SCRIPT="$HERE/install.sh"
RELEASE_YML="$REPO_ROOT/.github/workflows/release.yml"
VERSION='0.9.0'
EXPECTED_ROWS=116

for tool in sh curl sha256sum shasum mktemp mkdir rm sed grep tr chmod mv cmp stat; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "FAIL: $tool not found on PATH; the test needs it" >&2
        exit 1
    fi
done
SH_BIN="$(command -v sh)"

rows=0
fails=0
pass() {
    rows=$((rows + 1))
    echo "PASS: $*"
}
fail() {
    rows=$((rows + 1))
    fails=$((fails + 1))
    echo "FAIL: $*"
    if [[ -n "${C:-}" && -f "$C/out" ]]; then
        sed 's/^/    | /' "$C/out"
    fi
}
check() {
    local name="$1"
    shift
    if "$@"; then pass "$name"; else fail "$name"; fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
case_no=0
C=''

# --- fixtures ---------------------------------------------------------------

# A fake routectl: appends to the case's marker file on every run and exits
# with $2 on --version.
write_fake_binary() {
    local path="$1" version_rc="$2"
    cat >"$path" <<EOF
#!/bin/sh
printf 'ran %s\n' "\$*" >>'$C/marker'
if [ "\${1:-}" = --version ]; then
    echo "routectl $VERSION"
    exit $version_rc
fi
EOF
    chmod 644 "$path"
}

digest_of() {
    local sum
    sum="$(sha256sum <"$1")"
    printf '%s' "${sum%% *}"
}

# A release stage in the producer's layout: this script and four assets,
# SHA256SUMS lines "<hex>  <name>" in the aggregate step's glob order
# (install.sh first) with the windows line ending in CRLF, and a bundle.
make_stage() {
    local version_rc="${1:-0}" name p
    mkdir -p "$C/stage"
    cp "$SCRIPT" "$C/stage/install.sh"
    printf '%s  install.sh\n' "$(digest_of "$C/stage/install.sh")" >"$C/stage/SHA256SUMS"
    for p in linux-aarch64 linux-x86_64 macos-aarch64; do
        name="routectl-$VERSION-$p"
        write_fake_binary "$C/stage/$name" "$version_rc"
        printf '%s  %s\n' "$(digest_of "$C/stage/$name")" "$name" >>"$C/stage/SHA256SUMS"
    done
    name="routectl-$VERSION-windows-x86_64.exe"
    printf 'MZ not a unix binary\n' >"$C/stage/$name"
    printf '%s  %s\r\n' "$(digest_of "$C/stage/$name")" "$name" >>"$C/stage/SHA256SUMS"
    printf 'bundle\n' >"$C/stage/SHA256SUMS.cosign.bundle"
}

asset_line() {
    grep -F "  routectl-$VERSION-$1" "$C/stage/SHA256SUMS" | grep -v '\.exe'
}

stub_uname() {
    cat >"$C/bin/uname" <<EOF
#!/bin/sh
case "\${1:-}" in
    -s) echo '$1' ;;
    -m) echo '$2' ;;
    *) echo '$1' ;;
esac
EOF
    chmod 755 "$C/bin/uname"
}

# Wraps a host tool so each call is logged to $C/<name>.log.
wrap_tool() {
    local name="$1" real
    real="$(command -v "$name")"
    cat >"$C/bin/$name" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >>'$C/$name.log'
exec '$real' "\$@"
EOF
    chmod 755 "$C/bin/$name"
}

# Wraps the host curl like wrap_tool, but refuses any URL that is not
# file://, so no row can reach the network.
wrap_curl() {
    local real
    real="$(command -v curl)"
    cat >"$C/bin/curl" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >>'$C/curl.log'
for a in "\$@"; do
    case "\$a" in
        file://*) ;;
        *://*)
            printf '%s\n' "\$a" >>'$C/curl.refused'
            echo 'test curl wrapper: refused a non-file URL' >&2
            exit 97
            ;;
    esac
done
exec '$real' "\$@"
EOF
    chmod 755 "$C/bin/curl"
}

# The `cosign version` text of a release with the verify-blob fix.
USABLE_COSIGN_VERSION='GitVersion:    v3.1.4\nGitCommit:     0000000\n'

# A cosign that logs each call on one line to cosign.calls. `cosign version`
# prints printf format $3 (USABLE_COSIGN_VERSION when $3 is unset) and exits 0; any
# other call records its argv one per line in cosign.argv, prints printf
# format $2 and exits with $1.
stub_cosign() {
    cat >"$C/bin/cosign" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >>'$C/cosign.calls'
if [ "\$*" = version ]; then
    printf '${3-$USABLE_COSIGN_VERSION}'
    exit 0
fi
for a in "\$@"; do printf '%s\n' "\$a" >>'$C/cosign.argv'; done
printf '${2:-}'
exit $1
EOF
    chmod 755 "$C/bin/cosign"
}

# A fresh case: its own HOME, TMPDIR, install dir, stage and PATH. The PATH
# holds only links to the tools the script needs, Linux x86_64 by default,
# and no cosign.
new_case() {
    local tool
    case_no=$((case_no + 1))
    C="$TMP/case$case_no"
    mkdir -p "$C/bin" "$C/home" "$C/tmp" "$C/install"
    for tool in mktemp mkdir rm sed grep tr chmod mv; do
        ln -s "$(command -v "$tool")" "$C/bin/$tool"
    done
    wrap_curl
    wrap_tool sha256sum
    wrap_tool shasum
    stub_uname Linux x86_64
}

# Runs the script with the case's environment plus any NAME=value args.
run_install() {
    env -i HOME="$C/home" TMPDIR="$C/tmp" PATH="$C/bin" \
        ROUTECTL_INSTALL_BASE_URL="file://$C/stage" \
        ROUTECTL_INSTALL_DIR="$C/install" \
        "$@" "$SH_BIN" "$SCRIPT" >"$C/out" 2>&1
    RC=$?
}

out_has() { grep -qF -- "$1" "$C/out"; }
refused() { [[ "$RC" -ne 0 ]]; }
installed_ok() { [[ "$RC" -eq 0 ]] && cmp -s "$C/install/routectl" "$C/stage/routectl-$VERSION-$1"; }
install_dir_empty() { [[ -z "$(ls -A "$C/install")" ]]; }
never_ran() { [[ ! -e "$C/marker" ]]; }
no_download() { [[ ! -s "$C/curl.log" ]]; }
no_escape() { ! LC_ALL=C grep -q $'\033' "$C/out"; }
only_printable() { ! LC_ALL=C grep -q '[^ -~]' "$C/out"; }
verify_blob_called() { grep -q '^verify-blob ' "$C/cosign.calls" 2>/dev/null; }
nothing_installed() { install_dir_empty && never_ran; }

# --- tampered binary and its positive control --------------------------------

new_case
make_stage
printf 'tampered\n' >>"$C/stage/routectl-$VERSION-linux-x86_64"
run_install
check "tampered binary: refused with a checksum message" \
    eval 'refused && out_has "checksum mismatch for routectl-$VERSION-linux-x86_64"'
check "tampered binary: install dir is empty" install_dir_empty
check "tampered binary: the download was never executed" never_ran
check "tampered binary: no success line printed" eval '! out_has "checksum: verified"'

new_case
make_stage
run_install
check "correct checksum: installs bytes identical to the staged asset" installed_ok linux-x86_64
check "correct checksum: prints checksum: verified" out_has 'checksum: verified'
check "correct checksum: installed file is executable" test -x "$C/install/routectl"
check "correct checksum: uses sha256sum when present" test -s "$C/sha256sum.log"
check "correct checksum: install dir holds only routectl" eval '[[ "$(ls -A "$C/install")" == routectl ]]'
check "fixture control: SHA256SUMS starts with the install.sh line" \
    eval '[[ "$(sed -n 1p "$C/stage/SHA256SUMS")" =~ ^[0-9a-f]{64}"  install.sh"$ ]]'

# --- SHA256SUMS parsing -----------------------------------------------------

# Rewrites SHA256SUMS through sed expression $2, runs, and expects a refusal
# whose output contains $3, with nothing installed and nothing executed.
sums_refusal_row() {
    local name="$1" expr="$2" message="$3"
    new_case
    make_stage
    sed -i -e "$expr" "$C/stage/SHA256SUMS"
    run_install
    if refused && out_has "$message" && nothing_installed; then
        pass "SHA256SUMS refused: $name"
    else
        fail "SHA256SUMS refused: $name"
    fi
}

sums_refusal_row "no line for the platform" \
    "/-linux-x86_64\$/d" "has no line for linux-x86_64"
sums_refusal_row "two lines for the platform" \
    "/-linux-x86_64\$/{p;s/$VERSION/9.9.9/}" "has 2 lines for linux-x86_64"
sums_refusal_row "digest of 63 hex" \
    "/-linux-x86_64\$/s/^./ /;/-linux-x86_64\$/s/^ //" "malformed line for linux-x86_64"
sums_refusal_row "uppercase digest" \
    "/-linux-x86_64\$/s/^\\([0-9]*\\)[a-f]/\\1A/" "malformed line for linux-x86_64"
sums_refusal_row "binary-mode '*' marker" \
    "/-linux-x86_64\$/s/  / */" "malformed line for linux-x86_64"
sums_refusal_row "single space separator" \
    "/-linux-x86_64\$/s/  / /" "malformed line for linux-x86_64"
sums_refusal_row "name that only prefixes the platform" \
    "s/-linux-x86_64\$/-linux-x86_64.exe/" "has no line for linux-x86_64"
sums_refusal_row "name in a subdirectory" \
    "s#  routectl-$VERSION-linux-x86_64\$#  dist/routectl-$VERSION-linux-x86_64#" "has no line for linux-x86_64"

# Fixture controls: each rewrite above must actually produce its defect.
new_case
make_stage
is_lower_hex_with_letter() { [[ "$1" =~ ^[0-9a-f]{64}$ && "$1" =~ [a-f] ]]; }
line="$(asset_line linux-x86_64)"
check "fixture control: the staged digest is 64 lowercase hex with a letter" \
    is_lower_hex_with_letter "${line%%  *}"
check "fixture control: the windows line ends in CRLF" \
    eval 'grep -q $'"'"'\.exe\r$'"'"' "$C/stage/SHA256SUMS"'

new_case
make_stage
sed -i -e 's/$/\r/' -e 's/\r\r$/\r/' "$C/stage/SHA256SUMS"
run_install
check "SHA256SUMS accepted: CRLF line for the platform" eval 'grep -q $'"'"'x86_64\r$'"'"' "$C/stage/SHA256SUMS" && installed_ok linux-x86_64'

new_case
make_stage
printf 'x\0y\n' >>"$C/stage/SHA256SUMS"
run_install
check "SHA256SUMS refused: a NUL byte beside a valid line, nothing fetched after it" \
    eval 'refused && out_has "SHA256SUMS holds bytes that are not printable text" && nothing_installed &&
        [[ "$(wc -l <"$C/curl.log")" -eq 1 ]] && grep -q "/SHA256SUMS\$" "$C/curl.log"'
check "fixture control: the NUL row's SHA256SUMS holds a NUL and a valid line" \
    eval '[[ "$(LC_ALL=C tr -cd "\\000" <"$C/stage/SHA256SUMS" | wc -c)" -eq 1 ]] &&
        LC_ALL=C grep -a -qE "^[0-9a-f]{64}  routectl-$VERSION-linux-x86_64\$" "$C/stage/SHA256SUMS"'

# --- platforms --------------------------------------------------------------

unsupported_row() {
    new_case
    make_stage
    stub_uname "$1" "$2"
    run_install
    if refused && out_has "no routectl release binary for $1 $2" && no_download && nothing_installed; then
        pass "unsupported platform refused before any download: $1 $2"
    else
        fail "unsupported platform refused before any download: $1 $2"
    fi
}
unsupported_row Darwin x86_64
unsupported_row MINGW64_NT-10.0-19045 x86_64
unsupported_row FreeBSD amd64
unsupported_row Linux riscv64

supported_row() {
    local s="$1" m="$2" platform="$3"
    new_case
    make_stage
    stub_uname "$s" "$m"
    run_install
    if installed_ok "$platform" && out_has "Installing routectl for $platform" &&
        out_has "version: $VERSION" && out_has 'checksum: verified' && grep -q '^signature: ' "$C/out"; then
        pass "supported platform installs: $s $m"
    else
        fail "supported platform installs: $s $m"
    fi
}
supported_row Linux x86_64 linux-x86_64
supported_row Linux aarch64 linux-aarch64
supported_row Darwin arm64 macos-aarch64

# --- cosign -----------------------------------------------------------------

new_case
make_stage
stub_cosign 1
run_install
check "cosign failure: refused, nothing installed, never executed" \
    eval 'refused && out_has "cosign could not verify" && nothing_installed'

new_case
make_stage
stub_cosign 1 'bad bundle \033]0;title\007\033[2Jend\n'
run_install
check "cosign failure output: printed without escape bytes" \
    eval 'refused && out_has "bad bundle ]0;title[2Jend" && no_escape && nothing_installed'

new_case
make_stage
stub_cosign 0
run_install
check "cosign success: prints signature: verified with cosign" \
    eval 'installed_ok linux-x86_64 && out_has "signature: verified with cosign"'

expected_argv="$TMP/cosign.expected"
{
    echo verify-blob
    echo --certificate-identity-regexp
    sed -n "s/.*--certificate-identity-regexp '\\([^']*\\)'.*/\\1/p" "$RELEASE_YML" | sed -n 1p
    echo --certificate-github-workflow-repository
    sed -n 's/.*--certificate-github-workflow-repository \([^ ]*\).*/\1/p' "$RELEASE_YML" | sed -n 1p
    echo --certificate-oidc-issuer
    sed -n 's/.*--certificate-oidc-issuer \([^ ]*\).*/\1/p' "$RELEASE_YML" | sed -n 1p
    echo --bundle
} >"$expected_argv"
check "cosign identity: release.yml header carries the three values read" \
    eval '[[ "$(grep -c "^[^-]" "$expected_argv")" -eq 4 ]]'
check "cosign identity: argv equals release.yml's verify-blob identity" \
    eval '[[ "$(sed -n 1,8p "$C/cosign.argv")" == "$(cat "$expected_argv")" ]] &&
        [[ "$(sed -n 9,10p "$C/cosign.argv")" == *"/SHA256SUMS.cosign.bundle"$'"'"'\n'"'"'*"/SHA256SUMS" ]]'
check "cosign identity: each value appears verbatim in release.yml (grep -F)" \
    eval 'grep -qF -- "--certificate-identity-regexp '"'"'$(sed -n 3p "$C/cosign.argv")'"'"'" "$RELEASE_YML" &&
        grep -qF -- "--certificate-github-workflow-repository $(sed -n 5p "$C/cosign.argv")" "$RELEASE_YML" &&
        grep -qF -- "--certificate-oidc-issuer $(sed -n 7p "$C/cosign.argv")" "$RELEASE_YML"'

new_case
make_stage
run_install
check "no cosign on PATH: the test PATH has no cosign" eval '[[ ! -e "$C/bin/cosign" ]]'
check "no cosign on PATH: prints signature: not checked (cosign not installed)" \
    eval 'installed_ok linux-x86_64 && out_has "signature: not checked (cosign not installed)"'

# --- cosign version floor -----------------------------------------------------

# Stubs a cosign whose `cosign version` prints printf format $2 and runs the
# script. $3 is "verified" when verify-blob must run, or the exact signature
# line expected without it.
cosign_version_row() {
    local name="$1" version_text="$2" want="$3"
    new_case
    make_stage
    stub_cosign 0 '' "$version_text"
    run_install
    if [[ "$want" == verified ]]; then
        if installed_ok linux-x86_64 && verify_blob_called && out_has 'signature: verified with cosign'; then
            pass "cosign version $name: verify-blob runs"
        else
            fail "cosign version $name: verify-blob runs"
        fi
    elif installed_ok linux-x86_64 && grep -qxF -- "$want" "$C/out" && ! verify_blob_called &&
        ! grep -q 'SHA256SUMS\.cosign\.bundle' "$C/curl.log" && out_has 'checksum: verified' &&
        ! out_has 'signature: verified' && only_printable; then
        pass "cosign version $name: not checked, installs on the checksum"
    else
        fail "cosign version $name: not checked, installs on the checksum"
    fi
}
old_cosign() {
    printf 'signature: not checked (cosign %s has a known verification bypass; upgrade to v3.1.3 or later)' "$1"
}
UNKNOWN_COSIGN='signature: not checked (cosign version unknown)'
cosign_text() { printf 'cosign: A tool\\n\\nGitVersion:    %s\\nGitCommit:     0000000\\n' "$1"; }

cosign_version_row v1.13.1 "$(cosign_text v1.13.1)" "$(old_cosign v1.13.1)"
cosign_version_row v2.6.2 "$(cosign_text v2.6.2)" "$(old_cosign v2.6.2)"
cosign_version_row v2.6.4 "$(cosign_text v2.6.4)" "$(old_cosign v2.6.4)"
cosign_version_row v2.6.5 "$(cosign_text v2.6.5)" verified
cosign_version_row v2.7.0 "$(cosign_text v2.7.0)" verified
cosign_version_row v3.0.0 "$(cosign_text v3.0.0)" "$(old_cosign v3.0.0)"
cosign_version_row v3.1.2 "$(cosign_text v3.1.2)" "$(old_cosign v3.1.2)"
cosign_version_row v3.1.3 "$(cosign_text v3.1.3)" verified
cosign_version_row v3.1.10 "$(cosign_text v3.1.10)" verified
cosign_version_row v3.10.0 "$(cosign_text v3.10.0)" verified
cosign_version_row v4.0.0 "$(cosign_text v4.0.0)" verified
cosign_version_row v10.0.0 "$(cosign_text v10.0.0)" verified
cosign_version_row "v3.1.4 with a +build suffix" "$(cosign_text v3.1.4+abc.1)" verified
cosign_version_row "v3.1.4-rc.1 (pre-release past the floor)" "$(cosign_text v3.1.4-rc.1)" verified
cosign_version_row "v3.1.3-rc.1 (pre-release of the floor)" "$(cosign_text v3.1.3-rc.1)" \
    "$(old_cosign 'v3.1.3 pre-release')"
cosign_version_row "v2.6.5-rc.1 (pre-release of the floor)" "$(cosign_text v2.6.5-rc.1)" \
    "$(old_cosign 'v2.6.5 pre-release')"
cosign_version_row "v3.1.4 with CRLF line ends" 'GitVersion:    v3.1.4\r\nGitCommit:     0000000\r\n' verified
cosign_version_row "no GitVersion line" 'cosign version 3.1.4\n' "$UNKNOWN_COSIGN"
cosign_version_row "GitVersion devel" "$(cosign_text devel)" "$UNKNOWN_COSIGN"
cosign_version_row "GitVersion without the v" "$(cosign_text 3.1.4)" "$UNKNOWN_COSIGN"
cosign_version_row "two-part version" "$(cosign_text v3.1)" "$UNKNOWN_COSIGN"
cosign_version_row "letters in the patch" "$(cosign_text v3.1.x4)" "$UNKNOWN_COSIGN"
cosign_version_row "trailing junk after the patch" "$(cosign_text v3.1.4junk)" "$UNKNOWN_COSIGN"
cosign_version_row "escape bytes in the version" "$(cosign_text 'v3.1.4\033]0;x\007')" "$UNKNOWN_COSIGN"
check "fixture control: the escape-bytes row's stub prints ESC" \
    eval 'LC_ALL=C grep -q $'"'"'\033'"'"' <("$C/bin/cosign" version)'
cosign_version_row "empty output" '' "$UNKNOWN_COSIGN"

# --- checksum tools ---------------------------------------------------------

new_case
make_stage
rm "$C/bin/sha256sum"
run_install
check "sha256sum absent: uses shasum -a 256" \
    eval 'installed_ok linux-x86_64 && grep -qx -- "-a 256" "$C/shasum.log" && [[ ! -e "$C/sha256sum.log" ]]'

new_case
make_stage
rm "$C/bin/sha256sum" "$C/bin/shasum"
run_install
check "sha256sum and shasum absent: refused before any download" \
    eval 'refused && out_has "neither sha256sum nor shasum" && no_download && nothing_installed'

new_case
make_stage
printf '#!/bin/sh\nexit 0\n' >"$C/bin/sha256sum"
run_install
check "sha256sum that prints nothing: refused on its own check" \
    eval 'refused && out_has "could not compute the checksum of routectl-$VERSION-linux-x86_64" &&
        ! out_has "checksum mismatch" && nothing_installed'

# A grep that reports a match without printing the line, as GNU grep does
# for input it takes as binary (older versions print a notice instead). The
# fields split from that output must be refused before anything is fetched.
grep_without_line_row() {
    local name="$1" notice="$2"
    new_case
    make_stage
    rm "$C/bin/grep"
    cat >"$C/bin/grep" <<EOF
#!/bin/sh
case " \$* " in
    *' -c '*) echo 1 ;;
    *) printf '$notice' ;;
esac
exit 0
EOF
    chmod 755 "$C/bin/grep"
    run_install
    if refused && out_has "malformed line for linux-x86_64" && ! out_has "checksum mismatch" &&
        [[ "$(wc -l <"$C/curl.log")" -eq 1 ]] && nothing_installed; then
        pass "SHA256SUMS refused on its own field check: $name"
    else
        fail "SHA256SUMS refused on its own field check: $name"
    fi
}
grep_without_line_row "grep matches but prints nothing" ''
grep_without_line_row "grep prints a binary-file notice" 'Binary file (standard input) matches\n'

# --- the pre-install run ----------------------------------------------------

new_case
make_stage 1
run_install
check "failing --version on Linux: not installed, names glibc 2.35 and musl" \
    eval 'refused && out_has "glibc 2.35" && out_has "musl" && install_dir_empty'
check "failing --version: ran only after the checksum passed" \
    eval 'out_has "checksum: verified" && [[ -s "$C/marker" ]]'

new_case
make_stage 1
stub_uname Darwin arm64
run_install
check "failing --version on macOS: not installed, no glibc text" \
    eval 'refused && ! out_has "glibc" && install_dir_empty'

new_case
make_stage 1
sed -i 's/echo "routectl /printf "\\033[31mrouted\\033[0m\\n"; echo "routectl /' \
    "$C/stage/routectl-$VERSION-linux-x86_64"
line="$(asset_line linux-x86_64)"
sed -i "s/^${line%%  *}/$(digest_of "$C/stage/routectl-$VERSION-linux-x86_64")/" "$C/stage/SHA256SUMS"
run_install
check "failing --version output: printed without escape bytes" \
    eval 'refused && out_has "[31mrouted[0m" && no_escape && install_dir_empty'

# --- existing installs ------------------------------------------------------

new_case
make_stage
printf 'previous install\n' >"$C/install/routectl"
cp "$C/install/routectl" "$C/previous"
printf 'tampered\n' >>"$C/stage/routectl-$VERSION-linux-x86_64"
run_install
check "failure keeps an existing install byte-identical, no temp file left" \
    eval 'refused && cmp -s "$C/install/routectl" "$C/previous" && [[ "$(ls -A "$C/install")" == routectl ]]'

new_case
make_stage
run_install
first_inode="$(stat -c %i "$C/install/routectl")"
check "first install: no not-restarted note" eval '[[ "$RC" -eq 0 ]] && ! out_has "keeps its old version"'
printf 'tampered\n' >>"$C/stage/routectl-$VERSION-linux-x86_64"
line="$(asset_line linux-x86_64)"
sed -i "s/^${line%%  *}/$(digest_of "$C/stage/routectl-$VERSION-linux-x86_64")/" "$C/stage/SHA256SUMS"
run_install
replaced_by_rename() {
    installed_ok linux-x86_64 && [[ "$(stat -c %i "$C/install/routectl")" != "$1" ]] &&
        out_has "A routectl that is already running keeps its old version until you restart it."
}
check "rerun: replaces by rename and prints the not-restarted note" replaced_by_rename "$first_inode"

# --- base URL ---------------------------------------------------------------

scheme_row() {
    new_case
    make_stage
    run_install ROUTECTL_INSTALL_BASE_URL="$1"
    if refused && [[ "$(sed -n 1p "$C/out")" == "Using ROUTECTL_INSTALL_BASE_URL: $1" ]] &&
        out_has "must start with https:// or file://" && no_download && nothing_installed; then
        pass "base URL refused: $1"
    else
        fail "base URL refused: $1"
    fi
}
scheme_row "http://github.com/meepolabs/routectl/releases/latest/download"
scheme_row "ftp://example.com/routectl"
scheme_row "HTTPS://example.com/routectl"
scheme_row "github.com/meepolabs/routectl/releases/latest/download"
scheme_row "https://"

new_case
make_stage
run_install ROUTECTL_INSTALL_BASE_URL="file://$C/stage/"
check "set base URL: printed on line 1 of a successful run" \
    eval 'installed_ok linux-x86_64 && [[ "$(sed -n 1p "$C/out")" == "Using ROUTECTL_INSTALL_BASE_URL: file://$C/stage/" ]]'
check "file:// base: curl limited to file for requests and redirects" \
    eval 'grep -q -- "--proto =file --proto-redir =file" "$C/curl.log" && ! grep -v -- "--proto =file --proto-redir =file" "$C/curl.log" | grep . >/dev/null'

# The default base is never fetched here: curl is a stub that only logs.
new_case
make_stage
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>'"'$C/curl.log'"'\nexit 22\n' >"$C/bin/curl"
env -i HOME="$C/home" TMPDIR="$C/tmp" PATH="$C/bin" ROUTECTL_INSTALL_DIR="$C/install" \
    "$SH_BIN" "$SCRIPT" >"$C/out" 2>&1
RC=$?
check "default base: https only for requests and redirects, release download address" \
    eval 'refused && grep -qF -- "--proto =https --proto-redir =https" "$C/curl.log" &&
        grep -qF "https://github.com/meepolabs/routectl/releases/latest/download/SHA256SUMS" "$C/curl.log" &&
        ! out_has "ROUTECTL_INSTALL_BASE_URL" && nothing_installed'

# A curl whose error text holds terminal escapes, as a server-chosen
# certificate name can make it.
new_case
make_stage
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>'"'$C/curl.log'"'\nprintf "curl: (60) SSL: subject x\\033]0;PWNED\\007y\\n" >&2\nexit 22\n' >"$C/bin/curl"
run_install
check "curl error text: shown without bytes outside printable ASCII" \
    eval 'refused && out_has "curl: (60) SSL: subject x]0;PWNEDy" && out_has "could not download" &&
        only_printable && nothing_installed'
check "fixture control: the curl stub writes ESC and BEL to stderr" \
    eval '[[ "$("$C/bin/curl" x 2>&1 >/dev/null | LC_ALL=C tr -cd "\\033\\007" | wc -c)" -eq 2 ]]'

# --- curl configuration and network ------------------------------------------

# A .curlrc in HOME that would loosen every check and print a marker after
# each transfer. The marker is the observable: curl prints it only when it
# has read the file.
new_case
make_stage
printf 'insecure\nproto = "=all"\nproto-redir = "=all"\nwrite-out = "curlrc-was-read\\n"\n' >"$C/home/.curlrc"
run_install
check "user .curlrc: every curl call starts with -q" \
    eval '[[ -s "$C/curl.log" ]] && ! grep -v "^-q " "$C/curl.log" | grep . >/dev/null'
check "user .curlrc: ignored, install unchanged" \
    eval 'installed_ok linux-x86_64 && ! out_has "curlrc-was-read"'
check "fixture control: the host curl reads this .curlrc without -q" \
    eval 'HOME="$C/home" "$C/bin/curl" --silent --output /dev/null "file://$C/stage/SHA256SUMS" | grep -x curlrc-was-read >/dev/null'

new_case
check "curl wrapper: refuses an https URL without connecting" \
    eval '! "$C/bin/curl" --silent --output "$C/fetched" https://github.com/ 2>/dev/null &&
        [[ -s "$C/curl.refused" && ! -e "$C/fetched" ]]'
rm -f "$C/curl.refused"

# --- footprint, PATH hint, pipe -----------------------------------------------

new_case
make_stage
env -i HOME="$C/home" TMPDIR="$C/tmp" PATH="$C/bin" \
    ROUTECTL_INSTALL_BASE_URL="file://$C/stage" "$SH_BIN" "$SCRIPT" >"$C/out" 2>&1
RC=$?
check "default dir: installs into HOME/.local/bin" \
    eval '[[ "$RC" -eq 0 ]] && cmp -s "$C/home/.local/bin/routectl" "$C/stage/routectl-$VERSION-linux-x86_64"'
check "default dir: nothing else created under HOME, no startup file" \
    eval '[[ "$(cd "$C/home" && find . -mindepth 1 | LC_ALL=C sort | tr "\n" " ")" == "./.local ./.local/bin ./.local/bin/routectl " ]]'
check "default dir: TMPDIR left empty" eval '[[ -z "$(ls -A "$C/tmp")" ]]'
check "PATH hint: printed when the dir is not on PATH" out_has 'is not on your PATH'

new_case
make_stage
run_install PATH="$C/bin:$C/install"
check "PATH hint: absent when the dir is on PATH" eval 'installed_ok linux-x86_64 && ! out_has "PATH"'

new_case
make_stage
env -i HOME="$C/home" TMPDIR="$C/tmp" PATH="$C/bin" ROUTECTL_INSTALL_DIR="$C/install" \
    ROUTECTL_INSTALL_BASE_URL="file://$C/stage" "$SH_BIN" <"$SCRIPT" >"$C/out" 2>&1
RC=$?
check "piped into sh: installs" installed_ok linux-x86_64

new_case
make_stage
sed '$d' "$SCRIPT" >"$C/truncated.sh"
env -i HOME="$C/home" TMPDIR="$C/tmp" PATH="$C/bin" ROUTECTL_INSTALL_DIR="$C/install" \
    ROUTECTL_INSTALL_BASE_URL="file://$C/stage" "$SH_BIN" <"$C/truncated.sh" >"$C/out" 2>&1
RC=$?
check "truncated script: last line is the only call and nothing runs without it" \
    eval '[[ "$(sed -n "\$p" "$SCRIPT")" == "main \"\$@\"" && "$RC" -eq 0 && ! -s "$C/out" ]] && no_download && install_dir_empty'

C=''
check "no row asked curl for a non-file URL" \
    eval '[[ -z "$(find "$TMP" -name curl.refused)" ]]'
check "script is ASCII only" eval '! LC_ALL=C grep -q "[^[:print:][:space:]]" "$SCRIPT"'

# --- release wiring ---------------------------------------------------------

# The release job publishes this script as an asset and lists it in the
# signed SHA256SUMS. Each predicate reads the real release.yml in its
# canonical block layout (two-space job keys, six-space step items) and
# fails closed when that layout is not where it expects it. Each holds on
# the real file and fails on a copy with one defect planted.
STAGE_STEP='stage install script'
STAGE_RUN_LINES='          set -euo pipefail
          cp scripts/install/install.sh dist/install.sh
          cd dist
          shasum -a 256 install.sh > install.sh.sha256'
# Every non-comment line of release.yml that may name install.sh.
INSTALL_SH_LINES='cp scripts/install/install.sh dist/install.sh
shasum -a 256 install.sh > install.sh.sha256
if [ ! -f dist/install.sh ]; then
echo "FAIL: missing install script: dist/install.sh" >&2'

# Lines of job $2 in workflow $1, minus whole-line comments and blanks.
job_block() {
    awk -v head="  $2:" '
        $0 == head { in_job = 1; next }
        in_job && /^  [A-Za-z0-9_-]+:$/ { exit }
        in_job && !/^[[:space:]]*(#.*)?$/ { print }
    ' "$1"
}

# One label per step of job $2 in workflow $1, in order: its name, or for
# an unnamed step the action it uses without owner or pin. A step item of
# any other shape prints a line that matches no label.
job_step_labels() {
    job_block "$1" "$2" | awk '
        /^      - name: / { sub(/^      - name: /, ""); print; next }
        /^      - uses: / { s = $0; sub(/^      - uses: [^\/]*\//, "", s); sub(/@.*/, "", s); print s; next }
        /^      - / { print "unrecognized step item" }
    '
}

# Lines of the step named $3 in job $2 of workflow $1, its name line
# included.
job_step_block() {
    job_block "$1" "$2" | awk -v head="      - name: $3" '
        $0 == head { in_step = 1; print; next }
        in_step && /^      - / { exit }
        in_step { print }
    '
}

# Holds when the release job runs download-artifact, the stage step, the
# assert step, the aggregate step and the sign step in that order, each
# exactly once, and the stage step copies the repo script into dist.
release_stages_install_before_aggregate() {
    local labels want block
    labels="$(job_step_labels "$1" release)"
    want="download-artifact
$STAGE_STEP
assert all matrix targets present
aggregate checksums
sign aggregate SHA256SUMS"
    [[ "$(grep -xF -f <(printf '%s\n' "$want") <<<"$labels")" == "$want" ]] || return 1
    block="$(job_step_block "$1" release "$STAGE_STEP")"
    grep -qx '          cp scripts/install/install.sh dist/install.sh' <<<"$block"
}

# Holds when the stage step's run block is exactly the copy, a cd into
# dist, and a shasum of the bare name into its sidecar.
release_sidecar_names_bare_file() {
    local block
    block="$(job_step_block "$1" release "$STAGE_STEP")"
    [[ -n "$block" ]] || return 1
    [[ "$(sed -n '/^        run: |$/,$p' <<<"$block" | sed 1d)" == "$STAGE_RUN_LINES" ]]
}

# Holds when the assert step refuses to go on without dist/install.sh.
release_assert_requires_install() {
    local block
    block="$(job_step_block "$1" release 'assert all matrix targets present')"
    grep -qxF '          if [ ! -f dist/install.sh ]; then' <<<"$block" &&
        grep -qxF '            exit 1' <<<"$(sed -n '/dist\/install\.sh ]; then$/,/^          fi$/p' <<<"$block")"
}

# Holds when the copy line is present and every non-comment line in the
# workflow that names install.sh is one of INSTALL_SH_LINES, so nothing
# else (a sed, an envsubst, a redirect) writes the published script.
release_writes_install_once() {
    local found
    found="$(grep -v '^[[:space:]]*#' "$1" | grep -F 'install.sh' | sed 's/^[[:space:]]*//')"
    grep -qxF 'cp scripts/install/install.sh dist/install.sh' <<<"$found" || return 1
    ! grep -vxF -f <(printf '%s\n' "$INSTALL_SH_LINES") <<<"$found" | grep . >/dev/null
}

VALIDATE_TEST_STEP='      - name: install script behavior test
        timeout-minutes: 5
        run: bash scripts/install/install.test.sh'

# Holds when the validate job's first steps are checkout, the AWS-LC
# preflight and this test, and the test step is exactly the run line with a
# five-minute cap, so the script is tested before anything is built.
validate_runs_install_test() {
    local want='checkout
AWS-LC build environment preflight
install script behavior test'
    [[ "$(job_step_labels "$1" validate | sed -n 1,3p)" == "$want" ]] || return 1
    [[ "$(job_step_block "$1" validate 'install script behavior test')" == "$VALIDATE_TEST_STEP" ]]
}

WIRING_DIR="$TMP/wiring"
mkdir -p "$WIRING_DIR"

# Runs predicate $2 on the real release.yml (must hold), then on a copy
# planted with each remaining sed script (each must fail). A sed script
# that changes nothing is a failure, so a stale plant cannot pass as caught.
assert_release_wiring() {
    local desc="$1" predicate="$2" expr copy n=0
    shift 2
    if "$predicate" "$RELEASE_YML"; then
        pass "release wiring: $desc"
    else
        fail "release wiring: $desc: does not hold on the real release.yml"
    fi
    for expr in "$@"; do
        n=$((n + 1))
        copy="$WIRING_DIR/$predicate.$n.yml"
        if ! sed -E "$expr" "$RELEASE_YML" >"$copy" || cmp -s "$RELEASE_YML" "$copy"; then
            fail "release wiring: $desc: plant did not apply: $expr"
        elif "$predicate" "$copy"; then
            fail "release wiring: $desc: holds on a copy planted with '$expr'"
        else
            pass "release wiring: $desc: fails on a copy planted with '$expr'"
        fi
    done
}

assert_release_wiring "install script staged after download, before assert and aggregate" \
    release_stages_install_before_aggregate \
    '/^      - name: stage install script$/,/install\.sh\.sha256$/d' \
    '/^      - name: stage install script$/,/install\.sh\.sha256$/{H;d};/^          rm -f \.\/\*\.sha256$/{p;x;s/^\n//}'
assert_release_wiring "sidecar written inside dist on the bare name" \
    release_sidecar_names_bare_file \
    's#^          shasum -a 256 install\.sh > install\.sh\.sha256$#          shasum -a 256 dist/install.sh > dist/install.sh.sha256#' \
    '/^      - name: stage install script$/,/install\.sh\.sha256$/{/^          cd dist$/d}'
assert_release_wiring "assert step requires dist/install.sh" \
    release_assert_requires_install \
    '/^          if \[ ! -f dist\/install\.sh \]; then$/,/^          fi$/d'
assert_release_wiring "nothing but the stage step writes dist/install.sh" \
    release_writes_install_once \
    's#^(          cp scripts/install/install\.sh dist/install\.sh)$#\1\n          sed -i "s/@VERSION@/1.2.3/" dist/install.sh#' \
    's#^(          cp scripts/install/install\.sh dist/install\.sh)$#\1\n          echo "VERSION=1.2.3" >> dist/install.sh#'
assert_release_wiring "validate tests the install script before any build step" \
    validate_runs_install_test \
    '/^      - name: install script behavior test$/,/install\.test\.sh$/d' \
    '/^      - name: install script behavior test$/,/install\.test\.sh$/{H;d};/^        run: cargo fmt --all -- --check$/{p;x;s/^\n//}' \
    's#^(        run: bash scripts/install/install\.test\.sh)$#\1 || true#' \
    '/^      - name: install script behavior test$/{n;/^        timeout-minutes: 5$/d}' \
    's#^(      - name: install script behavior test)$#\1\n        if: false#'

# --- summary ----------------------------------------------------------------

if [[ "$rows" -ne "$EXPECTED_ROWS" ]]; then
    echo "FAIL: ran $rows rows, expected $EXPECTED_ROWS"
    fails=$((fails + 1))
fi
if [[ "$fails" -ne 0 ]]; then
    echo "install.test.sh: $fails of $rows rows failed" >&2
    exit 1
fi
echo "install.test.sh: all $rows rows passed"
