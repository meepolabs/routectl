#!/usr/bin/env bash
# Runs one compiling check of the commit gate, or skips it and prints one
# line that says why. It skips on a branch named wt-*, whose work is checked
# when it is committed to another branch, and for a commit that only adds or
# edits documentation: *.md in the repo root or under docs/. Any other *.md
# can be compiled into the product. A removed page is not skipped, because
# tests include pages by path. When git gives no clear answer (a detached
# HEAD, a rebase, an error, or nothing staged on another branch) the check
# runs. No flag or variable of its own turns the skip on.
#
# Usage: commit-compile-checks.sh COMMAND [ARGS...]
# Exit codes: the command's own; 0 when skipped; 2 = usage.

set -uo pipefail

if [[ $# -eq 0 ]]; then
    echo "usage: commit-compile-checks.sh COMMAND [ARGS...]" >&2
    exit 2
fi

skip() {
    echo "not run: $1"
    exit 0
}

# Succeeds when at least one path is staged and each is an added or edited
# page. Git's exit code follows the list, so a list cut short is no answer.
only_docs_staged() {
    local status path staged=0
    while IFS= read -r -d '' status; do
        [[ "$status" != "exit 0" ]] || return $((staged == 0))
        IFS= read -r -d '' path || return 1
        [[ "$status" == [AM] && "$path" == *.md ]] || return 1
        [[ "$path" == docs/* || "$path" != */* ]] || return 1
        staged=1
    done < <(git diff --cached --name-status --no-renames --no-relative -z
        printf 'exit %d\0' "$?")
    return 1
}

if head="$(git symbolic-ref -q HEAD)"; then
    [[ "$head" != refs/heads/wt-* ]] || skip "branch ${head#refs/heads/}; checked when committed to another branch"
    ! only_docs_staged || skip "only documentation is staged"
fi
exec "$@"
