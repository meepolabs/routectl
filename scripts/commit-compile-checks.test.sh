#!/usr/bin/env bash
# Self-test for commit-compile-checks.sh. Runs no cargo.
#
# Each row makes a real commit in a throwaway repository whose pre-commit
# hook hands the script a stand-in check, so the script sees the HEAD, the
# index and the GIT_* variables git gives a hook. A row holds when the check
# ran, or was skipped for the stated reason, exactly once, and the commit
# landed. The rows after the table call the script directly, for the states
# no commit produces.
#
# Run it from anywhere:
#   bash scripts/commit-compile-checks.test.sh

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/commit-compile-checks.sh"
CONFIG="$HERE/../.pre-commit-config.yaml"

fails=0
pass() { echo "PASS: $*"; }
fail() {
    echo "FAIL: $*"
    fails=$((fails + 1))
}

# A commit hook inherits the variables of the repository being committed;
# left set, the throwaway repositories below would write into that one.
read -r -d '' -a git_local_env < <(git rev-parse --local-env-vars)
unset "${git_local_env[@]}"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_EDITOR=true
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export GIT_CEILING_DIRECTORIES="$TMP"

RAN="$TMP/ran"
OUT="$TMP/out"
CHECK="$TMP/check"
# shellcheck disable=SC2016 # the stub expands these when it runs
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>"%s"\nexit "${CHECK_RC:-0}"\n' "$RAN" >"$CHECK"
mkdir "$TMP/hooks"
printf '#!/bin/sh\nexec bash "%s" "%s" one "two words" >>"%s" 2>&1\n' "$SCRIPT" "$CHECK" "$OUT" \
    >"$TMP/hooks/pre-commit"
chmod +x "$CHECK" "$TMP/hooks/pre-commit"

SEED="$TMP/seed"
git init -q -b develop "$SEED"
(
    cd "$SEED" || exit
    git config core.hooksPath "$TMP/hooks"
    git config commit.gpgsign false
    mkdir -p docs/assets docs/setup crates/app/src crates/app/docs
    for f in README.md CHANGELOG.md Cargo.toml docs/GUIDE.md docs/setup/POOL.md docs/assets/pic.svg \
        crates/app/src/lib.rs crates/app/src/checklist.md crates/app/docs/NOTES.md; do
        printf 'line %s\n' 1 2 3 4 5 6 7 8 "$f" >"$f"
    done
    git add . && git commit -qnm seed
) || exit 1

# Steps the rows are written in; each runs inside the row's repository.
edit() { for f in "$@"; do echo edited >>"$f"; done; }
stage() { edit "$@" && git add -- "$@"; }
on() { git checkout -q -b "$1"; }
commit() { git commit -qm change "$@"; }

SKIP_WT='not run: branch wt-'
SKIP_DOCS='not run: only documentation is staged'

# row <name> <run|wt|docs> <steps>
row() {
    local name="$1" want="$2" steps="$3" repo="$TMP/repo" rc ran said=nothing got
    rm -rf "$repo" "$repo-linked" "$RAN" "$OUT"
    cp -R "$SEED" "$repo"
    (cd "$repo" && set -e && eval "$steps") >"$TMP/steps" 2>&1
    rc=$?
    ran="$(cat "$RAN" 2>/dev/null)"
    [[ -s "$OUT" ]] && said="$(cat "$OUT")"
    case "$ran|$said" in
        "one two words|nothing") got=run ;;
        "|$SKIP_WT"*) got=wt ;;
        "|$SKIP_DOCS"*) got=docs ;;
        *) got="ran '$ran', said '$said'" ;;
    esac
    [[ "$said" != *$'\n'* ]] || got="more than one line: $said"
    if [[ "$rc" -eq 0 && "$got" == "$want" ]]; then
        pass "$name: $want"
    else
        fail "$name: want $want, got $got (steps exit $rc: $(tail -n 2 "$TMP/steps"))"
    fi
}

# --- the branch -------------------------------------------------------------

row "code on a wt- branch" wt 'on wt-a; stage crates/app/src/lib.rs; commit'
row "nothing staged on a wt- branch" wt 'on wt-a; commit --allow-empty'
row "code on an int- branch" run 'on int-a; stage crates/app/src/lib.rs; commit'
row "code on develop" run 'stage crates/app/src/lib.rs; commit'
row "wt- after a slash" run 'on feature/wt-x; stage crates/app/src/lib.rs; commit'
row "wt- after other letters" run 'on xwt-a; stage crates/app/src/lib.rs; commit'
row "wt without its dash" run 'on wtx; stage crates/app/src/lib.rs; commit'
row "a tag named wt-a, detached" run \
    'git tag wt-a; git checkout -q wt-a; stage crates/app/src/lib.rs; commit'
row "detached at the tip of a wt- branch" run \
    'on wt-a; git checkout -q --detach; stage crates/app/src/lib.rs; commit'
row "documentation on a detached HEAD" run 'git checkout -q --detach; stage docs/GUIDE.md; commit'
row "amend inside a rebase of a wt- branch" run \
    'on wt-a; stage crates/app/src/lib.rs; commit -n
     git checkout -q develop; stage README.md; commit -n; git checkout -q wt-a
     git rebase -q --exec "git commit -q --amend --no-edit" develop'
row "commit at a stop inside a rebase of a wt- branch" run \
    'on wt-a; edit crates/app/src/lib.rs; commit -an
     git checkout -q develop; echo other >>crates/app/src/lib.rs; commit -an; git checkout -q wt-a
     ! git rebase -q develop; echo both >crates/app/src/lib.rs; git add crates; commit'
row "a wt- branch merged into develop" run \
    'on wt-a; stage crates/app/src/lib.rs; commit -n; git checkout -q develop
     git merge -q --no-ff --no-commit wt-a; commit'
row "a wt- branch squashed onto int- in a linked worktree, by path list" run \
    'on wt-a; stage crates/app/src/lib.rs docs/GUIDE.md; commit -n
     git worktree add -q -b int-a ../repo-linked develop; cd ../repo-linked
     git merge -q --squash wt-a
     printf ":(literal)%s\0" crates/app/src/lib.rs docs/GUIDE.md >../paths
     commit --pathspec-from-file=../paths --pathspec-file-nul'
row "a linked worktree on wt-, its main tree on develop" wt \
    'git worktree add -q -b wt-a ../repo-linked; cd ../repo-linked; stage crates/app/src/lib.rs; commit'
row "a linked worktree on int-, its main tree on wt-" run \
    'on wt-a; git worktree add -q -b int-a ../repo-linked; cd ../repo-linked
     stage crates/app/src/lib.rs; commit'
row "branch names and switches in the environment" run \
    'export BRANCH=wt-a GIT_BRANCH=wt-a GITHUB_HEAD_REF=wt-a PRE_COMMIT_LOCAL_BRANCH=wt-a
     export SKIP_COMPILE_CHECKS=1 COMMIT_COMPILE_CHECKS=0 DOCS_ONLY=1 CI=true
     stage crates/app/src/lib.rs; commit'

# --- the staged paths -------------------------------------------------------

row "documentation in the root and under docs/" docs \
    'stage README.md docs/GUIDE.md docs/setup/POOL.md docs/NEW.md; commit'
row "documentation on an int- branch" docs 'on int-a; stage docs/GUIDE.md; commit'
# shellcheck disable=SC2016 # expanded inside the row
row "a documentation name with a space, a newline and an accent" docs \
    'stage "$(printf "docs/a b\nc\303\251.md")"; commit'
row "documentation with one code file" run 'stage docs/GUIDE.md crates/app/src/lib.rs; commit'
row "a .md compiled into the product" run 'stage crates/app/src/checklist.md; commit'
row "a .md under another docs folder" run 'stage crates/app/docs/NOTES.md; commit'
row "a file under docs/ that is not .md" run 'stage docs/assets/pic.svg; commit'
row "a root file that is not .md" run 'stage Cargo.toml; commit'
row "a code file deleted" run 'git rm -q crates/app/src/lib.rs; commit'
row "a documentation file deleted" run 'git rm -q docs/GUIDE.md; commit'
row "a documentation file renamed within docs/" run 'git mv docs/GUIDE.md docs/MANUAL.md; commit'
row "a code file renamed into docs/" run 'git mv crates/app/src/checklist.md docs/CHECKLIST.md; commit'
row "a documentation file turned into a link" run 'ln -sf ../README.md docs/GUIDE.md; git add docs; commit'
row "nothing staged" run 'commit --allow-empty'
row "commit -a with a code edit" run 'stage docs/GUIDE.md; edit crates/app/src/lib.rs; commit -a'
row "commit -a with documentation edits" docs 'edit docs/GUIDE.md; commit -a'
row "commit <code path> beside staged documentation" run \
    'stage docs/GUIDE.md; edit crates/app/src/lib.rs; commit crates/app/src/lib.rs'
row "commit <documentation path> beside staged code" docs \
    'stage crates/app/src/lib.rs; edit docs/GUIDE.md; commit docs/GUIDE.md'
row "documentation staged beside an unstaged code edit" docs \
    'edit crates/app/src/lib.rs; stage docs/GUIDE.md; commit'
row "a documentation file copied, copies reported by git" docs \
    'git config diff.renames copies; cp docs/GUIDE.md docs/COPY.md; stage docs/GUIDE.md docs/COPY.md; commit'

# --- states no commit produces ----------------------------------------------

# direct <name> <steps>: the script, run by hand in a repository with
# documentation staged after <steps>, must run the check.
direct() {
    local repo="$TMP/repo" rc
    rm -rf "$repo" "$RAN"
    cp -R "$SEED" "$repo"
    (cd "$repo" && stage docs/GUIDE.md && eval "$2" && bash "$SCRIPT" "$CHECK" ran) >"$OUT" 2>&1
    rc=$?
    if [[ "$rc" -eq 0 && "$(cat "$RAN" 2>/dev/null)" == ran ]]; then
        pass "$1: run"
    else
        fail "$1: want run, got exit $rc: $(cat "$OUT")"
    fi
}

# A git that names the branch, lists one documentation file, then fails.
mkdir "$TMP/broken-git"
cat >"$TMP/broken-git/git" <<'STUB'
#!/bin/sh
[ "$1" = symbolic-ref ] && { echo refs/heads/develop; exit 0; }
printf 'M\0docs/GUIDE.md\0'
exit 128
STUB
chmod +x "$TMP/broken-git/git"

direct "outside a repository" 'cd ..'
direct "staged code outside the current folder, relative paths configured" \
    'git config diff.relative true; stage crates/app/src/lib.rs; cd docs'
direct "an unreadable index" 'echo broken >.git/index'
# shellcheck disable=SC2016 # expanded inside the row
direct "a file list cut short by a git failure" 'PATH="$TMP/broken-git:$PATH"'

(cd "$SEED" && CHECK_RC=7 bash "$SCRIPT" "$CHECK") >"$OUT" 2>&1
rc=$?
if [[ "$rc" -eq 7 ]]; then
    pass "a failing check is the script's exit code"
else
    fail "a check exiting 7 gave exit $rc"
fi

bash "$SCRIPT" >"$OUT" 2>&1
rc=$?
if [[ "$rc" -eq 2 ]]; then
    pass "no command is a usage error (exit 2)"
else
    fail "no command gave exit $rc, want 2"
fi

# --- wiring -----------------------------------------------------------------

# The ids of the hooks in config $1 that go through the script and show its
# output, and, prefixed with "!", of any hook that breaks the rule: one that
# compiles without the script, or whose skip line pre-commit would hide.
wired_hooks() {
    awk '
        function flush() {
            if (id == "") return
            wrapped = entry ~ /^bash scripts\/commit-compile-checks\.sh (env "[^"]*" )?cargo /
            compiles = entry ~ /cargo (clippy|check|doc|build|test) /
            if (wrapped && verbose) print id
            else if (wrapped || compiles) print "!" id
        }
        /^ *- id: / { flush(); id = $3; entry = ""; verbose = 0 }
        /^ *entry: / { sub(/^ *entry: /, ""); entry = $0 }
        /^ *verbose: true$/ { verbose = 1 }
        END { flush() }
    ' "$1"
}

WIRED="$(printf '%s\n' cargo-clippy cargo-clippy-live-targets cargo-check-lean-providers cargo-doc)"
got="$(wired_hooks "$CONFIG")"
if [[ "$got" == "$WIRED" ]]; then
    pass "the four compiling hooks go through the script and show its output"
else
    fail "hooks through the script: '$got'"
fi
for expr in \
    's#bash scripts/commit-compile-checks\.sh cargo check#cargo check#' \
    '/^ *verbose: true$/d' \
    's#entry: cargo fmt#entry: bash scripts/commit-compile-checks.sh cargo fmt#'; do
    sed -E "$expr" "$CONFIG" >"$TMP/config.yaml"
    if cmp -s "$CONFIG" "$TMP/config.yaml"; then
        fail "wiring control did not apply: $expr"
    elif [[ "$(wired_hooks "$TMP/config.yaml")" == "$WIRED" ]]; then
        fail "the wiring check holds on a config planted with '$expr'"
    else
        pass "the wiring check fails on a config planted with '$expr'"
    fi
done

if ((fails)); then
    echo "commit-compile-checks.test.sh: $fails failure(s)" >&2
    exit 1
fi
echo "commit-compile-checks.test.sh: all assertions passed"
