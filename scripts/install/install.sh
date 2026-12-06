#!/bin/sh
# Install the latest routectl release binary for this machine:
#
#   curl -q --proto '=https' --tlsv1.2 -fsSL https://github.com/meepolabs/routectl/releases/latest/download/install.sh | sh
#
# Environment:
#   ROUTECTL_INSTALL_DIR       directory to install into (default: $HOME/.local/bin)
#   ROUTECTL_INSTALL_BASE_URL  where to download the release from; https:// or
#                              file:// only (default: the latest GitHub release)
#
# The downloaded binary runs only after its SHA-256 digest matches the one
# SHA256SUMS lists for it, and, when a cosign without a known verification
# bypass is installed, after cosign has verified the signature on SHA256SUMS.
# Every function is defined before the single call on the last line, so a
# download cut short runs nothing.

DEFAULT_BASE_URL='https://github.com/meepolabs/routectl/releases/latest/download'
BIN_NAME='routectl'
# The identity release.yml signs SHA256SUMS with. install.test.sh checks these
# against the `cosign verify-blob` example in that workflow's header.
COSIGN_IDENTITY_REGEXP='^https://github\.com/meepolabs/routectl/\.github/workflows/release\.yml@refs/tags/v[0-9]'
COSIGN_WORKFLOW_REPOSITORY='meepolabs/routectl'
COSIGN_OIDC_ISSUER='https://token.actions.githubusercontent.com'
# The version pattern release.yml accepts for a release.
SEMVER_ERE='[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.]+)?'

work_dir=''

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# Prints the first $2 lines of file $1 to stderr with every byte outside
# printable ASCII removed, so tool output cannot send terminal escapes.
show_log() {
    LC_ALL=C tr -cd ' -~\n' <"$1" | sed -n "1,$2p" >&2
}

is_sha256_hex() {
    case "$1" in
        *[!0123456789abcdef]*) return 1 ;;
    esac
    [ "${#1}" -eq 64 ]
}

cleanup() {
    if [ -n "$work_dir" ]; then
        rm -rf "$work_dir"
    fi
}

resolve_base_url() {
    base="${ROUTECTL_INSTALL_BASE_URL:-}"
    if [ -z "$base" ]; then
        base="$DEFAULT_BASE_URL"
        proto='=https'
        return
    fi
    case "$base" in
        *[[:space:][:cntrl:]]*)
            die "ROUTECTL_INSTALL_BASE_URL contains a space or a control character."
            ;;
    esac
    say "Using ROUTECTL_INSTALL_BASE_URL: $base"
    # curl may only use the base URL's own scheme, for redirects too.
    case "$base" in
        https://?*) proto='=https' ;;
        file://?*) proto='=file' ;;
        *) die "ROUTECTL_INSTALL_BASE_URL must start with https:// or file://." ;;
    esac
    base="${base%/}"
}

detect_platform() {
    os="$(uname -s 2>/dev/null)" || os='unknown'
    arch="$(uname -m 2>/dev/null)" || arch='unknown'
    case "$os/$arch" in
        Linux/x86_64 | Linux/amd64) platform='linux-x86_64' ;;
        Linux/aarch64 | Linux/arm64) platform='linux-aarch64' ;;
        Darwin/arm64 | Darwin/aarch64) platform='macos-aarch64' ;;
        *)
            die "no routectl release binary for $os $arch. This script installs on Linux x86_64, Linux aarch64 and macOS on Apple silicon."
            ;;
    esac
}

require_tools() {
    command -v curl >/dev/null 2>&1 || die "curl is not installed. Install curl and run this script again."
    if command -v sha256sum >/dev/null 2>&1; then
        sha_tool='sha256sum'
    elif command -v shasum >/dev/null 2>&1; then
        sha_tool='shasum'
    else
        die "neither sha256sum nor shasum is installed, so the download cannot be checked. Nothing was installed."
    fi
}

resolve_install_dir() {
    if [ -n "${ROUTECTL_INSTALL_DIR:-}" ]; then
        install_dir="$ROUTECTL_INSTALL_DIR"
    elif [ -n "${HOME:-}" ]; then
        install_dir="$HOME/.local/bin"
    else
        die "HOME is not set. Set ROUTECTL_INSTALL_DIR to the directory to install into."
    fi
    case "$install_dir" in
        /) ;;
        /*) install_dir="${install_dir%/}" ;;
        *) die "ROUTECTL_INSTALL_DIR must be an absolute path, not $install_dir." ;;
    esac
}

make_work_dir() {
    mkdir -p "$install_dir" || die "could not create $install_dir."
    work_dir="$(mktemp -d "$install_dir/.routectl-install.XXXXXX")" ||
        die "could not create a temporary directory in $install_dir."
}

# -q must stay the first argument: it stops curl reading the user's .curlrc,
# which could turn off certificate checks or widen the allowed protocols.
# curl's error text can quote bytes the server chose (a certificate name), so
# it is printed only through show_log.
fetch() {
    if ! curl -q --proto "$proto" --proto-redir "$proto" --tlsv1.2 \
        --fail --silent --show-error --location \
        --output "$2" "$1" 2>"$work_dir/curl.log"; then
        show_log "$work_dir/curl.log" 5
        die "could not download $1. Nothing was installed."
    fi
}

# Picks this platform's line out of SHA256SUMS. Exactly one line may name the
# asset, and that line must be "<64 lowercase hex>  <asset>" after a trailing
# CR is removed; anything else refuses. Lines for other assets are ignored.
select_asset() {
    LC_ALL=C tr -d ' -~\r\n' <"$work_dir/SHA256SUMS" >"$work_dir/SHA256SUMS.other" ||
        die "could not read SHA256SUMS."
    if [ -s "$work_dir/SHA256SUMS.other" ]; then
        die "SHA256SUMS holds bytes that are not printable text. Nothing was installed."
    fi
    cr="$(printf '\r')"
    sed "s/${cr}\$//" "$work_dir/SHA256SUMS" >"$work_dir/SHA256SUMS.lines" ||
        die "could not read SHA256SUMS."
    name_ere="${BIN_NAME}-${SEMVER_ERE}-${platform}"
    named="$(LC_ALL=C grep -a -c -E -e "[ *]${name_ere}\$" "$work_dir/SHA256SUMS.lines")"
    case "$named" in
        0) die "SHA256SUMS has no line for $platform. Nothing was installed." ;;
        1) ;;
        *[!0-9]* | '') die "could not read SHA256SUMS." ;;
        *) die "SHA256SUMS has $named lines for $platform; expected exactly one. Nothing was installed." ;;
    esac
    line="$(LC_ALL=C grep -a -E -e "^[0-9a-f]{64}  ${name_ere}\$" "$work_dir/SHA256SUMS.lines")" ||
        die "SHA256SUMS has a malformed line for $platform. Nothing was installed."
    digest="${line%%  *}"
    asset="${line#*  }"
    version="${asset#"$BIN_NAME"-}"
    version="${version%-"$platform"}"
    check_selected_fields
}

check_selected_fields() {
    malformed="SHA256SUMS has a malformed line for $platform. Nothing was installed."
    is_sha256_hex "$digest" || die "$malformed"
    case "$version" in
        '' | [!0123456789]* | *[!0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz.-]*)
            die "$malformed"
            ;;
    esac
    [ "$asset" = "$BIN_NAME-$version-$platform" ] || die "$malformed"
}

sha256_of() {
    case "$sha_tool" in
        sha256sum) sum="$(sha256sum <"$1")" || return 1 ;;
        shasum) sum="$(shasum -a 256 <"$1")" || return 1 ;;
        *) return 1 ;;
    esac
    printf '%s\n' "${sum%% *}"
}

verify_checksum() {
    actual="$(sha256_of "$work_dir/$BIN_NAME")" ||
        die "could not compute the checksum of $asset. Nothing was installed."
    is_sha256_hex "$actual" ||
        die "could not compute the checksum of $asset. Nothing was installed."
    if [ "$actual" != "$digest" ]; then
        die "checksum mismatch for $asset: SHA256SUMS lists $digest, the download has $actual. Nothing was installed."
    fi
    say 'checksum: verified'
}

# Sets cosign_major, cosign_minor, cosign_patch and cosign_pre ('yes' for a
# pre-release suffix) from the first GitVersion line of `cosign version`,
# whose value has the form v<major>.<minor>.<patch> with an optional
# -<pre-release> or +<build> suffix. Returns 1 when the version cannot be read.
read_cosign_version() {
    cosign version >"$work_dir/cosign-version.log" 2>&1 || return 1
    v="$(LC_ALL=C tr -d '\r' <"$work_dir/cosign-version.log" |
        sed -n 's/^GitVersion:[[:blank:]]*\([^[:blank:]]*\)[[:blank:]]*$/\1/p' | sed -n 1p)"
    case "$v" in
        v*.*.*) v="${v#v}" ;;
        *) return 1 ;;
    esac
    cosign_major="${v%%.*}"
    v="${v#*.}"
    cosign_minor="${v%%.*}"
    v="${v#*.}"
    cosign_patch="${v%%[!0123456789]*}"
    v="${v#"$cosign_patch"}"
    for n in "$cosign_major" "$cosign_minor" "$cosign_patch"; do
        case "$n" in
            '' | *[!0123456789]* | ???????*) return 1 ;;
        esac
    done
    case "$v" in
        '' | +*) cosign_pre='no' ;;
        -?*) cosign_pre='yes' ;;
        *) return 1 ;;
    esac
}

# cosign v2.6.5 and v3.1.3 fixed a verify-blob bypass (GHSA-fx35-mq7g-6g98)
# that accepts a bundle signed by any key; a pre-release of a fixed version
# counts as older than it.
cosign_is_fixed() {
    if [ "$cosign_major" -ge 4 ]; then
        return 0
    fi
    case "$cosign_major" in
        2) floor_minor=6 floor_patch=5 ;;
        3) floor_minor=1 floor_patch=3 ;;
        *) return 1 ;;
    esac
    [ "$cosign_minor" -gt "$floor_minor" ] && return 0
    [ "$cosign_minor" -lt "$floor_minor" ] && return 1
    [ "$cosign_patch" -gt "$floor_patch" ] && return 0
    [ "$cosign_patch" -eq "$floor_patch" ] && [ "$cosign_pre" = 'no' ]
}

verify_signature() {
    if ! command -v cosign >/dev/null 2>&1; then
        say 'signature: not checked (cosign not installed)'
        return
    fi
    if ! read_cosign_version; then
        say 'signature: not checked (cosign version unknown)'
        return
    fi
    if ! cosign_is_fixed; then
        cosign_shown="v$cosign_major.$cosign_minor.$cosign_patch"
        if [ "$cosign_pre" = 'yes' ]; then
            cosign_shown="$cosign_shown pre-release"
        fi
        say "signature: not checked (cosign $cosign_shown has a known verification bypass; upgrade to v3.1.3 or later)"
        return
    fi
    fetch "$base/SHA256SUMS.cosign.bundle" "$work_dir/SHA256SUMS.cosign.bundle"
    if ! cosign verify-blob \
        --certificate-identity-regexp "$COSIGN_IDENTITY_REGEXP" \
        --certificate-github-workflow-repository "$COSIGN_WORKFLOW_REPOSITORY" \
        --certificate-oidc-issuer "$COSIGN_OIDC_ISSUER" \
        --bundle "$work_dir/SHA256SUMS.cosign.bundle" \
        "$work_dir/SHA256SUMS" >"$work_dir/cosign.log" 2>&1; then
        show_log "$work_dir/cosign.log" 10
        die "cosign could not verify the signature on SHA256SUMS. Nothing was installed."
    fi
    say 'signature: verified with cosign'
}

check_binary_starts() {
    chmod 755 "$work_dir/$BIN_NAME" || die "could not make the download executable."
    if "$work_dir/$BIN_NAME" --version >"$work_dir/version.log" 2>&1; then
        return
    fi
    show_log "$work_dir/version.log" 5
    case "$platform" in
        linux-*)
            die "the downloaded routectl did not start. Release binaries for Linux need glibc 2.35 or later; musl systems such as Alpine are not supported. Nothing was installed."
            ;;
        *) die "the downloaded routectl did not start. Nothing was installed." ;;
    esac
}

install_binary() {
    target="$install_dir/$BIN_NAME"
    if [ -d "$target" ]; then
        die "$target is a directory. Nothing was installed."
    fi
    replaced='no'
    if [ -e "$target" ] || [ -L "$target" ]; then
        replaced='yes'
    fi
    mv -f "$work_dir/$BIN_NAME" "$target" || die "could not move routectl into $install_dir."
    say "Installed routectl $version to $target"
    if [ "$replaced" = 'yes' ]; then
        say "A routectl that is already running keeps its old version until you restart it."
    fi
}

print_path_hint() {
    case ":${PATH:-}:" in
        *":$install_dir:"*) return ;;
    esac
    say "$install_dir is not on your PATH. To run routectl by name, add this line to your shell startup file:"
    say "  export PATH=\"$install_dir:\$PATH\""
}

main() {
    set -u
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    resolve_base_url
    detect_platform
    require_tools
    resolve_install_dir
    say "Installing routectl for $platform"
    make_work_dir
    fetch "$base/SHA256SUMS" "$work_dir/SHA256SUMS"
    select_asset
    say "version: $version"
    fetch "$base/$asset" "$work_dir/$BIN_NAME"
    verify_checksum
    verify_signature
    check_binary_starts
    install_binary
    print_path_hint
}

main "$@"
