# Development workflow

Contributor workflow for routectl: the verification gate, debug
runbooks, and the worked examples for adding a new model or egress
provider. For repo layout see [ARCHITECTURE.md](ARCHITECTURE.md);
for TOML configuration see [CONFIGURATION.md](CONFIGURATION.md).

## Verification gate

Test commands build with the `test-release` profile (workspace
`Cargo.toml`). It inherits the shipped release profile's correctness
semantics unchanged -- debug assertions off, overflow checks off -- and
differs only in build cost and diagnostics: `opt-level = "z"` where the
program ships at 3, no LTO, 8 codegen units, std debuginfo stripped to
save disk (symbols and the panic's file:line location still print), and
`panic = "unwind"` (the test harness unwinds, so an inherited abort would
build the dependency graph twice). So the tests do not run at the shipped
optimization level. What still runs the shipped code generation is
smaller: CI's `release-build` job builds the release binary, checks that
it starts, answers `/health` and stops cleanly, and sends requests through
it to a mock upstream; the release workflow starts each platform's binary
once with `--version`. The tests below that are run by hand with `--release`
use it too. Plain `cargo test` is still the fast debug build for local
iteration. Because the profile compiles out `debug_assert!` and overflow
checks, CI's `debug lanes` job runs clippy and `cargo test` per crate on
the plain debug profile -- every workspace crate has at least one leg, and
crates with feature gates also get reduced-feature legs. The exact gate
commands live in [`scripts/test-gate.sh`](../scripts/test-gate.sh); run it
with no
arguments to list them (`bash scripts/test-gate.sh pre-push` reproduces
the pre-push test leg: the wire-watch self-test, clippy and then
`cargo test` on the reduced-feature lanes CI's `debug lanes` job covers,
then the workspace `cargo test`;
`bash scripts/test-gate.sh public-api` runs the informational public-API
baseline check on demand, which needs the tooling described under
"Commit gate").

Every change must keep all of the following green:

```bash
# Unit + integration tests across the whole workspace.
cargo test --workspace --features bedrock --profile test-release

# Some context-management integration tests are gated on
# `#[cfg(feature = "test-utils")]` to keep the production API surface
# clean. To include them:
cargo test --workspace --features bedrock,test-utils --profile test-release

# Live matrix against real providers. It makes provider calls and spends
# real money. The live targets (`live_matrix`, `live_anthropic_oauth`, and
# routectl-router's `live_learned_capability`) are `test = false`, so no
# command above -- nor `--all-features`, `--all-targets`, or `--tests` --
# builds or runs them, whatever
# credentials the shell carries. Any invocation that enables
# `live-integration` AND selects a live target explicitly IS live: a
# `--test` naming one, or a `--test` glob that matches one (`'live*'`,
# `'*'`). Each provider's tests skip cleanly when their env key is absent, so set
# keys for whatever you want to exercise:
#   OPENROUTER_API_KEY / OPENCODE_GO_API_KEY / NIM_API_KEY
#                                  -- openai-compat matrix (5 tests)
#   AWS_BEARER_TOKEN_BEDROCK (+ AWS_REGION)
#                                  -- bedrock invoke + converse (7 tests)
#   OPENAI_BEARER_KEY / OPENAI_ACCOUNT_ID
#                                  -- openai-responses (2 tests)
# There is no single absolute pass count: only the providers whose keys
# are present run, and a missing key SKIPS that provider's tests rather
# than failing them. Each test prints a PASS / FAIL row per model.
cargo test -p routectl-cli --features live-integration --profile test-release \
  --test live_matrix -- --nocapture --test-threads=1

# Lean build for downstream library consumers who don't want the
# AWS dependency tree. Scoped to the providers library: a full
# --workspace build can never be AWS-free because routectl-cli
# hardcodes the bedrock provider on its routectl-providers dependency,
# and Cargo feature unification then re-enables bedrock (and the AWS
# SDK) for the whole graph. The routectl CLI itself declares no
# provider-gating features -- it ships every provider by design.
# This providers-scoped check is what the commit gate runs, when it
# compiles at all (see "When the compiling checks run").
cargo check -p routectl-providers --no-default-features \
  --features openai-compat,anthropic-api

# Rustdoc lints, denied. Catches broken intra-doc links and public docs
# that link PRIVATE items -- such a link resolves locally but renders as
# dead text in the published docs. Deliberately NOT run with
# --document-private-items: that flag makes private targets resolvable,
# which would green-light exactly the links this gate rejects.
RUSTDOCFLAGS="-D rustdoc::all" cargo doc --workspace --all-features --no-deps

# The standard gate under hostile conditions: plants a synthetic value in
# every credential variable the live tests read plus a fixed set of product
# and router-smoke credential names, runs
# `cargo test --workspace --all-features` inside private user, network, pid
# and mount namespaces, and fails on any packet to a non-loopback address
# or to the resolver. Host Unix sockets (/run, /var/run, SSH agent, D-Bus,
# Docker) are masked, and a test-owned canary socket proves the mask. As
# positive controls it runs each live target by name under the same
# variables and requires each to attempt. CI runs it with --require-netns;
# locally it skips by name where unprivileged user namespaces are
# unavailable. It does not pass --ignored or --include-ignored.
bash scripts/check-live-gate-isolation.sh
# Its static contract (deadline budget vs the CI step timeout, the fixed
# credential names, run-from-anywhere source resolution, LIVE_TARGETS
# matching every live `test = false` target in the crate manifests), no
# namespace:
bash scripts/check-live-gate-isolation.test.sh
```

Safe and live commands, side by side:

| | Command | Provider calls |
|---|---|---|
| Standard gate (CI, pre-push, local) | `cargo test --workspace [--all-features] --profile test-release` | never, regardless of environment |
| Live gate (explicit, costs money) | `cargo test -p routectl-cli --features live-integration --profile test-release --test live_matrix [--test live_anthropic_oauth]` | yes, for every provider whose credential is set |
| Router live smoke (explicit, costs money) | `cargo test -p routectl-router --features live-integration --profile test-release --test live_learned_capability` | yes; panics when `ROUTECTL_LIVE_BASE_URL` or `ROUTECTL_LIVE_API_KEY` is unset |

The safe rows stay safe only while they select no live target. Adding a
`--test` that names a live target, or a `--test` glob that matches one,
to a command with `live-integration` enabled makes it a live command.

Every live test sits in a `test = false` target, so `--ignored` /
`--include-ignored` on a safe row select no live test; they do add the
multi-minute measurement rows and the private-corpus diagnostics under
"Explicit runs" below. The isolation
check does not pass those flags, so that half rests on where the live
tests live, not on a network observation.

The workspace has eight crates: `routectl-core`, `routectl-auth`,
`routectl-providers`, `routectl-router`, `routectl-usage` (SQLite
per-request usage accounting + the `routectl usage` CLI subcommand),
`routectl-cli`, `routectl-testkit` (dev-only shared test
doubles), and `routectl-wiremock` (dev-only; the `wiremock` the
suites import). All eight are covered by the `--workspace` test
commands above.

The live matrix is slow (~30s) and costs cents per run. Use it as a
final gate, not a tight inner loop.

`.cargo/config.toml` forces `XDG_CONFIG_HOME` to `target/test-xdg`
(resolved against the workspace root) for every process cargo runs, so
under `cargo test` and `cargo run` every path resolved from
`XDG_CONFIG_HOME` -- config, credentials, secrets, the usage db, the
OpenAI-responses Cloudflare cookie jar -- lands there, never under
`~/.config/routectl`.
`crates/routectl-cli/tests/test_env_isolation.rs` pins it.
`ROUTECTL_COOKIE_FILE` still points the cookie jar elsewhere.
The path is relative to the config file, so each git worktree gets its
own sandbox under its own `target/`, independent of `CARGO_TARGET_DIR`.
The sandbox persists between runs, and `cargo run` and `cargo test`
share it; reset it with `rm -rf target/test-xdg`. Setting
`CARGO_ENV_XDG_CONFIG_HOME` (cargo's environment form of the `[env]`
entry) replaces the forced value for one invocation, but it also drops
the `force` flag, so an `XDG_CONFIG_HOME` already exported in the shell
wins: set both to the same directory. The live-gate isolation script
does this per leg, so the pin test follows the override. After touching
that test, check the override path with
`XDG_CONFIG_HOME=<scratch dir> CARGO_ENV_XDG_CONFIG_HOME=<scratch dir> cargo test -p routectl-cli --test test_env_isolation`.
Running a test
binary directly, or `cargo --manifest-path` from outside the repo,
skips the config file and therefore the sandbox. Against a live config,
run the installed binary, not `cargo run`.

`crates/routectl-cli/tests/deadline_retry_class.rs` (attempt deadlines are the `timeout` class, transport failures `network-error`) needs only loopback: it dials ports it owns.

## Explicit runs (never in the default gate)

Every `#[ignore]`d test in the workspace is listed here, plus the
router live smoke (a `test = false` target rather than an ignored test),
with the one command that runs it by exact name. None is wired into CI
or the pre-push gate: the live rows spend money, the measurement rows need
a quiet, stable machine, and the private-corpus rows read captures that
exist only on your machine.
Never run a broad `--ignored` / `--include-ignored` sweep -- it would
mix live calls, multi-minute benchmarks and private-corpus reads into one
run.

| Test | What it costs | Command | When to run it |
|---|---|---|---|
| `oauth_antigravity_servable_set_sweep` | Live: one Cloud Code call per servable model id, on a quota-metered seat. Needs `GEMINI_OAUTH_ACCESS_TOKEN` | `cargo test -p routectl-cli --features live-integration --profile test-release --test live_matrix -- --ignored --exact oauth_antigravity::oauth_antigravity_servable_set_sweep --nocapture --test-threads=1` | Refreshing the servable-set snapshot in `docs/LIVE-MATRIX.md`, or after bumping the pinned IDE version |
| `live_openai_unsupported_parameter_is_learned` | Live: real calls to the openai-compat provider at `ROUTECTL_LIVE_BASE_URL` (needs `ROUTECTL_LIVE_API_KEY`); panics when either is unset | `cargo test -p routectl-router --features live-integration --profile test-release --test live_learned_capability -- --exact live_openai_unsupported_parameter_is_learned --nocapture` | After changing the learned-capability resolver or the upstream 400 parsing it relies on |
| `a_million_row_ledger_answers_inside_the_budget` | Seeds a 1M-row usage ledger: minutes of disk I/O | `cargo test -p routectl-cli --release --lib -- --ignored --exact handlers::status::usage::tests::a_million_row_ledger_answers_inside_the_budget --nocapture` | After changing the `/status/usage` panel collection or its read budget |
| `a_five_million_row_ledger_answers_every_window_inside_the_query_budget` | Seeds a 5M-row, 90-day live-mix usage ledger in 10k-row transactions: about 35 s of seeding, then the timed matrix (6 windows x no series / series x cold / warm, 5 reps each, plus the `/status/usage` panel for today and all), about 15 min in all; 8.5 GB on disk under `TMPDIR`, removed on exit. Set `TMPDIR` to real storage (a tmpfs `/tmp` flatters every number) and cap memory with `ulimit -v`. Cold timing evicts the ledger with `posix_fadvise`, so it runs on Linux only | `(ulimit -v 16000000; TMPDIR=/var/tmp cargo test -p routectl-cli --release --lib -- --ignored --exact handlers::status::usage::read_budget_bench_tests::a_five_million_row_ledger_answers_every_window_inside_the_query_budget --nocapture)` | Before changing either status read budget, or after changing the usage query, its fold, the pricer, or the `requests` indexes |
| `a_real_ledger_copy_answers_every_window_inside_two_seconds` | File-copies the ledger named by `ROUTECTL_BENCH_LEDGER_SNAPSHOT` into `TMPDIR` (the source is never opened by SQLite), migrates the copy to the current schema (the index build is timed and printed), then runs the same matrix against a 2 s ceiling. About 1 min plus the copy for a 1.4 GB ledger; the copy is removed on exit. Prints a skip line and passes when the variable is unset. Point it at a COPY you made of a ledger, never the live `usage.db` | `(ulimit -v 16000000; TMPDIR=/var/tmp ROUTECTL_BENCH_LEDGER_SNAPSHOT=/path/to/ledger-copy.db cargo test -p routectl-cli --release --lib -- --ignored --exact handlers::status::usage::read_budget_bench_tests::a_real_ledger_copy_answers_every_window_inside_two_seconds --nocapture)` | With the 5M run, and before a release that adds a ledger migration |
| `exact_timing_percentiles_on_five_million_rows` | Seeds the same 5M-row live-mix ledger (8.5 GB under `TMPDIR`, removed on exit), then times every `/status/query` cell cold and warm with the six `ttft_*` / `latency_*` percentile fields checked on every group, total and bucket (present, ordered, at or under the max), prints the peak resident memory of an all-time read and a last-7-days provider table beside the `routectl usage` TTFT p50. Fails when a cell reaches the query budget. About 15 min; Linux only, same `TMPDIR` and `ulimit -v` rules as above | `(ulimit -v 16000000; TMPDIR=/var/tmp cargo test -p routectl-cli --release --lib -- --ignored --exact handlers::status::usage::read_budget_bench_tests::exact_timing_percentiles_on_five_million_rows --nocapture)` | After changing the timing read, its slice merge or the `requests` indexes |
| `exact_timing_percentiles_on_a_real_ledger_copy` | The percentile matrix, peak memory and provider table above, on a file copy of the ledger named by `ROUTECTL_BENCH_LEDGER_SNAPSHOT` (the copy is made writable and migrated; the source is never opened by SQLite), against the 2 s ceiling. Prints a skip line and passes when the variable is unset. Point it at a COPY you made of a ledger, never the live `usage.db` | `(ulimit -v 16000000; TMPDIR=/var/tmp ROUTECTL_BENCH_LEDGER_SNAPSHOT=/path/to/ledger-copy.db cargo test -p routectl-cli --release --lib -- --ignored --exact handlers::status::usage::read_budget_bench_tests::exact_timing_percentiles_on_a_real_ledger_copy --nocapture)` | With the 5M percentile run |
| `a_history_message_on_ninety_days_of_readings` | Seeds 414,720 `account_readings` rows (8 accounts, 2 windows, 90 days) under `TMPDIR`, removed on exit, then prints how long the usage writer takes for a reading that starts a 5-minute slot, one that raises it and one that changes nothing. Under a minute in release. Set `TMPDIR` to real storage | `TMPDIR=/var/tmp cargo test -p routectl-usage --release --lib -- --ignored --exact account_reading::bench_tests::a_history_message_on_ninety_days_of_readings --nocapture` | After changing the reading history's stored-row rule or its lookup |
| `the_request_paths_share_of_the_history` | A few seconds, no disk or network. Prints the time one accepted reading adds to a request, skipped and sent | `cargo test -p routectl-cli --release --lib -- --ignored --exact server::reading_history::tests::the_request_paths_share_of_the_history --nocapture` | After changing the reading history recorder |
| `every_row_stays_within_its_token_calls_in_real_time` | About 3 min, loopback only. The token-call table of `reload_login_token_calls_tests.rs` in real time with the real file watcher. Its limits are the counts on the held clock, or a little above. A count varies in real time and now and then doubles, so each row runs five times and fails when at least three runs are over, with all five counts printed. That shows a shift of the usual count, not a rare high one. The limits that hold are those of the same rows on a held clock, in the default run | `cargo test -p routectl-cli --lib -- --ignored --exact server::reload::reload_tests::login_token_calls::every_row_stays_within_its_token_calls_in_real_time` | After changing when a stored login is renewed, paused or marked unusable |
| `every_case_stays_within_its_token_calls_in_real_time` | About 1 min, loopback only. As the row above, for the rows of `reload_login_token_calls_events_tests.rs`: a login that comes due, is renewed by another client or gets a heavy overlap. | `cargo test -p routectl-cli --lib -- --ignored --exact server::reload::reload_tests::login_token_calls::events::every_case_stays_within_its_token_calls_in_real_time` | As the row above |
| `short_tokens_under_the_background_check_stay_within_their_token_calls` | A few seconds, loopback only. Five simulated minutes of 70 s tokens, a request every 10 s and the background check every minute | `cargo test -p routectl-cli --lib -- --ignored --exact server::reload::reload_tests::login_token_calls::events::short_tokens_under_the_background_check_stay_within_their_token_calls` | After changing when a token counts as due, or the background check |
| `egress_replay_all` | Private corpus: replays each fixture under your own `captured/` through the matching egress provider's request normalization and compares the body with the captured outgoing request; scope and skips are in REPLAY-FIXTURES.md "Corpus scope". Offline, no provider calls. Ends in one of the outcomes below | `cargo test -p routectl-cli --profile test-release --test replay_egress -- --ignored --exact egress_replay_all --nocapture` | After changing an ingress parser or an egress request build, against captures you hold |
| `ingress_replay_all` | Private corpus: serves each fixture's captured upstream response from a local mock, renders the result through the Anthropic ingress and compares it with the captured `egress_response`; scope and skips are in REPLAY-FIXTURES.md "Corpus scope". Offline, no provider calls. Ends in one of the outcomes below | `cargo test -p routectl-cli --profile test-release --test replay_ingress -- --ignored --exact ingress_replay_all --nocapture` | After changing an egress response parse or the ingress response render, against captures you hold |
| `conservation_over_the_private_corpus` | Private corpus: adjudicates each fixture's captured ingress body against its captured outgoing body through the lane class and the exception table, printing one bounded line per lane first (and no PASS / FAIL verdict line of its own: the outcome is the verdict). Re-runs no routectl code; never gateable. Ends in one of the outcomes below | `cargo test -p routectl-cli --profile test-release --test conservation -- --ignored --exact conservation_over_the_private_corpus --nocapture` | After changing the exception table or the lane classes, or to check a fresh capture for unexplained wire loss |
| `every_private_fixture_transcript_passes_pairing_validation` | Private corpus: runs tool call / tool result pairing validation over each fixture's parsed ingress transcript. Offline. Ends in one of the outcomes below | `cargo test -p routectl-cli --profile test-release --test tool_pairing_ingress -- --ignored --exact every_private_fixture_transcript_passes_pairing_validation --nocapture` | After changing tool-pairing validation or an ingress parser, against captures you hold |

The four private-corpus rows read
`crates/routectl-cli/tests/fixtures/captured/`, the gitignored live-box
corpus you capture yourself (see "Adding a replay fixture from a real
session" below). No normal test, no pre-push leg and no CI job reads it.
Each of these rows ends in exactly one outcome, so a run that compared
nothing never reads as a pass:

- `UNAVAILABLE: <test>: ...` (the test fails): the root is absent (the
  state of every fresh checkout), is not a directory, or cannot be read.
  The line names the root as `tests/fixtures/captured`, never an
  absolute path, and the failure class.
- `UNUSABLE: <test>: <counts>; a run that compares nothing is not a pass`
  (the test fails): the root opened, but no fixture loaded or none was
  asserted.
- `DIFFERENCE: <test>: <counts>` followed by one `  - ` line per failure
  (the test fails): at least one fixture failed, or for conservation a lane
  or exception-table rule failed.
- Pass (the test reads `ok`): at least one fixture was asserted and
  nothing failed. It prints one line,
  `PASS: <test>: loaded=N unloadable=N asserted=N skipped=N failed=0`,
  which only `--nocapture` shows.

`<counts>` is `loaded=N unloadable=N asserted=N skipped=N failed=N`:
fixtures loaded, entries that would not load, fixtures compared, fixtures
skipped with a logged reason, and failure lines. Every line stays bounded
to fixture labels, divergence paths and kinds, error classes, closed
protocol tokens and counts, because the corpus is real prompt traffic: a
captured key, value, model name, header name or kind that no closed list
covers prints as a placeholder with its length, and a private fixture
directory prints only as its walk position and length.
See REPLAY-FIXTURES.md "Failure reporting is value-bounded".

## Commit gate (one-time setup)

The local commit gate is a [pre-commit](https://pre-commit.com) config,
[`.pre-commit-config.yaml`](../.pre-commit-config.yaml). Install it once
per clone (install `pre-commit` itself first, e.g. `pipx install
pre-commit`, `pip install --user pre-commit` or `brew install pre-commit`):

```bash
pre-commit install --install-hooks
```

That installs the `pre-commit`, `commit-msg` and `pre-push` stages and
pre-builds each hook's environment, so the first commit does not pay for
a toolchain fetch. Do not pass `--hook-type`: the stage list comes from
`default_install_hook_types` in the config, and naming stages on the
command line stops the config being the single source of truth for which
stages are wired. The command is idempotent. Installing from a linked
worktree writes the clone's shared hooks directory, so one run covers
every worktree. Re-run it after any change to the stage list, since a
stage added to the config is not installed until something installs it.

A clone that previously used the retired hand-rolled hooks will also
carry `.git/hooks/*.legacy` files: pre-commit preserves whatever hook it
displaced. They point at scripts that no longer exist and nothing
invokes them, so they are inert -- delete them or ignore them.

The full detail of every leg -- exact command, flags, and skip/fail
conditions -- lives in the config itself, each leg named as it runs;
treat the list below as a same-order summary, not a substitute for
reading it. In order: a toolchain preflight, the gitleaks staged-secret
scan (its `rev` pins the binary as the full commit sha of a release tag,
named in a trailing comment, equal to the gitleaks version the shared
`meepolabs/meepolabs-conventions` security-floor action pins, which
`.github/workflows/security.yml` runs; bump it by hand from
`git ls-remote` on that tag as the config comment describes, never with
`pre-commit autoupdate`; it also loads the root
`.gitleaks.toml`, which adds a `GOCSPX-` Google client-secret rule the
defaults lack and exempts one exact public value, with no repo path
allowlist, though gitleaks' built-in default path skips still apply; the CI
scan ignores that file and removes those skips),
an internal-identifier scan and its
self-test, a
log-sink inventory (the escaping formatter is the only production
subscriber), a navigation-doc check that fails on a new source file with
no row in `docs/CODEMAP.md` or this file (pre-existing gaps are listed in
`scripts/check-nav-index.allowlist`, which only shrinks) and its self-test,
`cargo fmt --check`, a separate leg that runs rustfmt on `include!`d
fragments `cargo fmt` never opens, the self-test of the script that
decides whether the compiling checks run, those checks (`cargo clippy`,
`cargo clippy` on the live test targets, a lean providers-only
`cargo check`, and `cargo doc` with rustdoc lints denied; see "When the
compiling checks run" below), and the gate-registry self-test. The `commit-msg` stage
applies the same identifier scan to the commit message, plus a
subject-line length check.

`cargo test` is deliberately not a COMMIT-stage leg: it was 275 of the
305 seconds a commit used to take, and a multi-minute release suite on
every commit is what drives people to bypass the gate wholesale, taking
the fast legs with it. It runs at the `pre-push` stage instead, once
per push rather than once per commit -- the same protection against
pushing a broken branch, at a fraction of the cost.
That leg runs the wire-watch self-test
(`scripts/wire_watch/wire_watch.test.sh`, stdlib python, two to four minutes)
first, so a daemon wire-schema bump whose wire-watch weld was not updated
fails before the workspace build starts rather than in CI after the push.
Then it lints and tests each reduced-feature lane of CI's `debug lanes` job,
on the plain debug profile as CI does, and last runs the workspace suite.

### When the compiling checks run

The four checks that compile go through `scripts/commit-compile-checks.sh`,
which runs them or prints one `not run:` line with the reason. pre-commit
still shows such a hook as `Passed`, so read the line under it.

| Commit | Compiling checks | Every other commit check |
|---|---|---|
| on a branch named `wt-*` (a task branch) | not run | run |
| only adds or edits `*.md` in the repo root or under `docs/`, on any branch | not run | run |
| anything else: other branches, code, any other `*.md`, a removed or renamed page | run | run |
| git gives no clear answer: a detached HEAD, a rebase, an error, or nothing staged on a branch not named `wt-*` | run | run |

The script has no flag or variable of its own. pre-commit's own
`SKIP=<hook-id>` still skips a hook it names, and pre-commit then shows that
hook as `Skipped`. `scripts/commit-compile-checks.test.sh` is the script's
self-test and runs in the commit stage.

What a skipped commit still needs before it lands:

- **Work on a `wt-*` branch** has to be committed to its target branch, for
  example with `git merge --squash wt-x` and then `git commit`: that commit
  runs the checks. A fast-forward, a `git merge` without conflicts, a plain
  `git cherry-pick` and a branch rename do not run the commit-stage checks, so
  the work would arrive unchecked. The pre-push leg does not make up for it:
  it runs neither the all-features clippy nor `cargo doc`. If you land work
  one of those ways, run the four commands from `.pre-commit-config.yaml` by
  hand first.
- **A documentation commit** needs the test suite, since tests read these
  pages. The pre-push leg runs it.

The public-API baseline check is not a hook at any stage. It is
informational (see [`public-api/POLICY.md`](../public-api/POLICY.md)):
CI's `public-api` job runs it through `scripts/public-api-report.sh`,
which reports clean, drift (crates named) or could-not-run as one warning
or notice annotation and always exits 0. The job continues on error and
is not in the `required` job's `needs`, so it never blocks a merge.
`scripts/test-gate.test.sh` is the self-test for the registry's
`pre-push` and `public-api` subcommands, that wrapper, and this wiring (the CI job runs
the wrapper, `required` does not depend on it, no hook runs the check);
it runs in the commit stage and in CI.

The three stages divide by a single rule: a check belongs at the
earliest stage where it is cheap and the latest stage where it is
authoritative. The secret scan is the clearest case for the commit
stage and stays there, because catching a secret after it is pushed is
already too late -- it is in history and needs rotating. The test suite
is authoritative about a branch, not about one commit, so it sits at
pre-push. Everything with no local counterpart -- the advisory and
licence scans -- is authoritative in CI. The public-API baseline check
is authoritative nowhere: CI reports it on every change and nothing fails
on it.

To run the public-API check locally, install the tooling once per machine
(the exact lines, with the current pins, are at the top of
[`scripts/public-api.sh`](../scripts/public-api.sh)):

```bash
cargo install cargo-public-api --version <pinned version>
rustup toolchain install <PUBLIC_API_NIGHTLY> --profile minimal
```

Then check on demand. Baselines are not regenerated per change; the
policy file says when they are refreshed with `generate`:

```bash
bash scripts/public-api.sh --check all        # or: --check <crate>
bash scripts/public-api.sh generate <crate>   # or: generate all
```

One thing the pre-push stage does NOT do: it does not prevent a
non-bisectable individual commit. It runs against the branch tip, so a
mid-branch commit can be broken while the tip is green. Nothing here
closes that gap.


Every leg runs against the STAGED tree, not the working tree --
pre-commit stashes unstaged changes for the duration and restores them
afterwards. A partially staged commit is therefore checked on exactly
the code it contains. To skip one leg for one commit:
`SKIP=<hook-id> git commit`; the ids are in the config.

Every gate leg invokes `cargo` and `rustfmt` bare and relies on the
rustup shim to honor the exact-patch pin in `rust-toolchain.toml`.
`scripts/assert-toolchain.sh` verifies that reliance held before any leg
runs: it asserts the effective `rustc` reports the pinned version and
that `rustfmt` comes from the same toolchain build, so an exported
`RUSTUP_TOOLCHAIN`, a stale `rustup override`, or a system toolchain
ahead of the shim on `PATH` fails the hook instead of silently changing
which compiler the gates cleared against. It is a version check, not a
rustup check -- a toolchain that IS the pinned version passes however it
was installed. It runs as the commit gate's first leg and from
`scripts/fmt-fragments.sh` (which is also invoked standalone); CI's rust
jobs select their toolchain through the setup action and so do not need
it, but CI does run its self-test:

```bash
bash scripts/assert-toolchain.sh
bash scripts/assert-toolchain.test.sh
```

`scripts/check-aws-lc-pin.sh` guards the other half of the build
toolchain: it fails unless `ci.yml` and `release.yml` each carry
`AWS_LC_SYS_USE_SYSTEM: "0"` and `AWS_LC_SYS_STATIC: "1"` in their single
top-level `env:`, and fails if either variable (or a target-suffixed
form of it) is set anywhere else in the file -- a job or step `env:`, a
`$GITHUB_ENV` write, a duplicate key. Those pins keep `aws-lc-sys`
building its vendored AWS-LC as a static library instead of adopting one
found on the runner. It runs in the commit gate and in CI, alongside its
self-test:

```bash
bash scripts/check-aws-lc-pin.sh
bash scripts/check-aws-lc-pin.test.sh
```

A pin cannot outrank a target-suffixed variable the runner itself exports,
so `scripts/assert-aws-lc-env.sh` runs as the step right after checkout in
every CI and release job except the few `check-aws-lc-pin.sh` lists as
exempt with a reason. It fails on any variable of the
`AWS_LC_SYS_{USE_SYSTEM,STATIC,SYSTEM_DIR,SYSTEM_BINDINGS,NO_PREFIX}`
families, suffixed or not and in any case, other than exactly
`AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_STATIC=1`, and prints names only,
never values. Only its self-test, `bash scripts/assert-aws-lc-env.test.sh`,
runs in the commit gate, since a developer machine may set these variables
legitimately.
`check-aws-lc-pin.sh` is a drift guard for accidental edits to plain
block-style workflow YAML, not an adversarial parser -- YAML forms it cannot
follow are rejected where it recognizes them and otherwise out of scope, and
the runtime preflight is what enforces against runner-exported overrides.

`cargo fmt` walks the module tree, so it never opens a file pulled in by
`include!` -- the fmt gate passes vacuously on those fragments, and this
repo uses them to keep large test modules under the file-size ceiling.
`scripts/fmt-fragments.sh` closes that hole: it resolves every
`include!` call site and runs `rustfmt --edition 2024 --check` on each
target. It runs as its own commit-gate leg and CI step, and takes no
arguments:

```bash
bash scripts/fmt-fragments.sh
```

## Maintenance recipes

Informational, run by hand, gating nothing. Each leaves the workspace
`rust-toolchain.toml` pin in charge: leave `RUSTUP_TOOLCHAIN` unset.

### Coverage snapshot

`cargo-llvm-cov` over the workspace. There is no baseline in the repo and
no threshold; it shows where production behavior is exercised (test
sidecars are excluded from its report by default). Install once per
machine, then run from the repo root into an output dir outside the tree:

```bash
cargo install cargo-llvm-cov --locked --version 0.8.7
rustup component add llvm-tools-preview

out=<outdir>; mkdir -p "$out"
git rev-parse HEAD >"$out/git-head.txt"
CARGO_TARGET_DIR=.cargo-target-cov RUSTFLAGS="-C debuginfo=0" \
    cargo llvm-cov --workspace --features bedrock --release \
    --json --output-path "$out/coverage.json"
CARGO_TARGET_DIR=.cargo-target-cov RUSTFLAGS="-C debuginfo=0" \
    cargo llvm-cov report --release --summary-only >"$out/summary.txt"
```

`debuginfo=0` keeps the instrumented binaries small. Both commands use the
same target dir because `report` reads the profile data the first one wrote
there.

### Test inventory

To audit a test-consolidation or gate-command change by test NAME rather
than by count, enumerate before and after (`--list` runs nothing) and diff.
Use a dedicated target dir: one warmed at another commit can fail to
rebuild the test binaries there. The `awk` tags each test with its binary
(cargo's hash suffix stripped) and drops doctests:

```bash
inventory() {
    local raw rc=0
    raw="$(mktemp)"
    CARGO_TARGET_DIR=.cargo-target-inventory \
        cargo test --workspace --features bedrock --release -- --list \
        >"$raw" 2>&1 </dev/null || rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "inventory: cargo failed (exit $rc), log kept at $raw" >&2
        return 1
    fi
    awk '/Running .*\(/ { b = $0; sub(/.*\(/, "", b); sub(/\).*/, "", b)
                         sub(/.*\//, "", b); sub(/-[0-9a-f]+$/, "", b); next }
         /Doc-tests/    { b = ""; next }
         b != "" && /: test$/ { sub(/: test$/, ""); print b "::" $0 }' "$raw" |
        LC_ALL=C sort -u
    rm -f "$raw"
}
inventory >before.txt     # at the base
inventory >after.txt      # at the tip
LC_ALL=C comm -23 before.txt after.txt   # REMOVED
LC_ALL=C comm -13 before.txt after.txt   # ADDED
```

The `comm` output means something only when both `inventory` runs returned 0;
otherwise it compares a failed or partial list.

Swap the cargo selection (for example `--all-features --profile
test-release`) on both sides to audit a gate-command change.

### Stray build dirs

A private `CARGO_TARGET_DIR` (used to dodge the shared `target/` lock) is
never torn down, and two of its hiding places are invisible to `git
status`: a dir nested inside `target/` (covered by the `target` ignore
rule) and one beside the repo, outside it. List the candidates with their
sizes from the repo root:

```bash
du -sh .cargo-target-* target-* .target-* 2>/dev/null
ls -d target/*/ 2>/dev/null |
    grep -Ev '^target/(debug|release|doc|tmp|package|flycheck[^/]*)/$' |
    xargs -r du -sh
du -sh ../*target* ../.*target* 2>/dev/null
du -sh target/debug 2>/dev/null
```

A dir holding a `CACHEDIR.TAG`, or nothing but `debug`/`release`/`doc`/
`tmp`/`package`, is cargo scratch. This is a report, never a deletion:
removing a build cache mid-gate breaks the run, so check `pgrep -a
'cargo|rustc'` first and remove only what you do not need. A large
`target/debug` is cheaper to drop alone (`rm -rf target/debug`) than via
`cargo clean`, which also discards the slower-to-rebuild release cache.

## Releasing

Each release ships a price table, `crates/routectl-router/src/prices_shipped.json`,
that routectl reads when no refreshed copy prices a model. Regenerate it
before tagging with the same `routectl prices refresh` users run, into a
scratch config folder under `target/`, from the repo root:

```bash
d="$PWD/target/release-prices" && XDG_CONFIG_HOME="$d" CARGO_ENV_XDG_CONFIG_HOME="$d" cargo run -p routectl-cli -- prices refresh && cp "$d/routectl/prices.json" crates/routectl-router/src/prices_shipped.json
```

Both variables are needed because `.cargo/config.toml` forces
`XDG_CONFIG_HOME` for `cargo run` (see "Verification gate"). The copy runs
only when the refresh succeeded. Review the diff, then run
`cargo test -p routectl-router`, which parses the embedded table.
`prices_shipped.NOTICE` beside it carries the models.dev license.

## When the Anthropic ingress breaks (a real client sending a real body)

1. **Reproduce against routectl directly** with a captured request
   body:

   ```bash
   curl -sN http://127.0.0.1:8787/v1/messages \
     -H "x-api-key: $ROUTECTL_TOKEN" \
     -H "content-type: application/json" \
     -d @failing-body.json | tee out.log
   ```

2. **Inspect what the egress sent upstream** with
   `ROUTECTL_LOG=routectl_providers=debug` or by running the
   `anthropic_ingress` integration test against a wiremock that
   captures the body. The failing dimension is usually one of:
   - cache_control dropped on a position routectl doesn't yet handle
     (system block / tool def / message block).
   - Unknown content block type that ContentBlock::Other should pass
     through but doesn't (custom Deserialize edge case).
   - thinking signature missing on a multi-turn assistant message
     (callers must echo `reasoning_details` with the
     `anthropic-claude-v1` format tag verbatim). When the original
     stream had a thinking block whose `signature_delta` Anthropic
     omitted (Claude 4.5 occasionally does this on tool-only thinking
     turns), routectl logs a WARN and skips that detail on replay
     -- partial echo is better than a hard 400, but is a known
     residual seam. See "Anthropic streaming reasoning replay" below.

3. **Pick the right fix site**:
   - Body translation issue (Anthropic Messages -> canonical):
     `routectl-cli/src/ingress/anthropic/parse.rs::translate_request`.
   - Content-block translation (canonical -> Anthropic wire):
     `routectl-providers/src/anthropic_api/messages.rs::translate_content_part`.
   - Missing wire field on the response side: extend
     `routectl-providers/src/anthropic_api/types.rs::AnthropicResponse`
     and `walk_content_blocks`.
   - SSE event ordering (e.g. Anthropic emits a new event type):
     `routectl-cli/src/ingress/anthropic/stream.rs::render_chunk_internal`
     state machine; mirror the wire decoder in
     `routectl-providers/src/anthropic_api/sse.rs::SseState`.

4. **Add an integration test** in
   `crates/routectl-cli/tests/anthropic_ingress.rs` that drives the
   server with the failing body and asserts on the upstream-side
   wiremock body. Re-run the live matrix.

## When a model breaks the live matrix

1. **Add the failing target to the matrix** in
   `crates/routectl-cli/tests/live_matrix/openai_compat.rs`. The const
   arrays are `OPENROUTER_MODELS`, `OPENCODE_GO_MODELS`, `NIM_MODELS`.
   One string per row; the test harness handles the rest.

2. **Run the matrix** and capture the failing row:

   ```bash
   ROUTECTL_LOG=routectl_providers=debug cargo test -p routectl-cli \
     --features live-integration --profile test-release --test live_matrix \
     <test_name> -- --nocapture --test-threads=1
   ```

   Read the `FAIL` line for the target. The error message tells you
   which layer failed (upstream HTTP, response normalization, chunk
   deserialization, ...).

3. **Capture the raw upstream JSON or SSE** with curl. For
   non-streaming, hit the provider directly with the same request body
   the test sends. For streaming, add `"stream": true` and pipe to a
   file. This is the truth source -- match the failure mode against
   the gotchas below.

4. **Pick the right fix site**:

   - **Model refuses a sampling param**: on an `openai-compat` lane,
     learned field repair drops a refused `temperature`, `top_p` or
     penalty per lane. The OpenAI chat-lane rule
     (`crates/routectl-providers/src/model_profile.rs::uses_modern_chat_shape`)
     is a fixed id predicate, not a per-model table; it is not the
     place for a new model's quirk.

   - **Provider returns a previously-unseen wire format**: drop a new
     file in `crates/routectl-providers/src/openai_compat/dialects/`,
     add one variant to `ReasoningDialect` in
     `crates/routectl-providers/src/openai_compat/dialect.rs`, and add
     one arm to `ReasoningDialect::as_dyn()` in
     `crates/routectl-providers/src/openai_compat/dialects/mod.rs`.
     Three edits in two files.

   - **Schema-shape edge case** (missing field, null value, duplicate
     key): the schema in `crates/routectl-core/src/schema.rs` is
     already defensive. If the bug is a new shape, prefer fixing the
     openai-compat preprocessor in
     `crates/routectl-providers/src/openai_compat/response.rs::merge_reasoning_keys`
     or
     `crates/routectl-providers/src/openai_compat/sse.rs::coalesce_chunk_reasoning_keys`
     before changing the schema.

5. **Re-run the matrix.** Commit only if green.

## Adding a new model to the matrix

Step-by-step example: "OpenAI launches o5-mini on OpenRouter."

1. Append to `OPENROUTER_MODELS` in
   `crates/routectl-cli/tests/live_matrix/openai_compat.rs`:
   ```rust
   "openai/o5-mini",
   ```

2. Run the live matrix gate. Done.

## Adding a new egress provider

A new egress implements `routectl_core::Provider` in
`routectl-providers`. Beyond the body traces, it MUST wire dir-2
(outgoing) and dir-3 (upstream -- on BOTH the `complete()` AND
`stream()` paths) header tracing via
`routectl_providers::header_trace::{outgoing, upstream}`; both helpers
are gated on `ROUTECTL_TRACE_HEADERS` (build nothing when off) and the
fixture capture in `scripts/capture_fixtures.sh` depends on dir-3
firing on the stream path too.

## Adding a replay fixture from a real session

The normal test suite reads only the committed driver corpus under
`crates/routectl-cli/tests/fixtures/driver/` (see "Driver-mode capture"
below), so it proves the same thing on every checkout. The recipe below
builds a second, private corpus under
`crates/routectl-cli/tests/fixtures/captured/`. That directory is
gitignored: each contributor maintains their own corpus locally, relevant
to their own development and regression-testing needs. Only the four
private-corpus diagnostics under "Explicit runs" read it (the replay
drivers in `crates/routectl-cli/tests/replay_egress.rs` and
`replay_ingress.rs`, plus the private conservation and tool-pairing
checks), each run by hand; no normal test, pre-push leg or CI job does.
The repo ships the harness and the capture script; the corpus is yours.

For the per-fixture directory layout and the `meta.json` schema, see
[REPLAY-FIXTURES.md](REPLAY-FIXTURES.md). The recipe below walks the
day-to-day capture flow.

1. **Enable TRACE knobs in your routectl env file** (or for a
   foreground `routectl serve` run):

   ```
   ROUTECTL_LOG=routectl=info,routectl_core::log_safe=trace
   ROUTECTL_TRACE_HEADERS=1
   ROUTECTL_TRACE_BODY_BYTES=2097152
   ```

   If you run routectl as a service, put these in the service's env
   file; for a foreground run, export them in the shell.

2. **Restart the daemon.** Send traffic through it via your normal
   clients (claude-code, codex, custom scripts, etc.). The capture rig
   only sees completed requests, so let some real exchanges flow.

3. **Point the capture script at a flat trace log written by a FILE
   SINK.** The script reads from a file path, and that file must be one
   the daemon's stderr was redirected into:

   ```
   routectl serve 2>/tmp/routectl-trace.log
   ```

   **The journal is not an option for capture.** Do not bridge
   `journalctl` output into the log the rig reads. journald's default
   `LineMax` (~48 KiB) silently truncates a long trace line wherever the
   cut lands -- in practice mid JSON-string-escape -- and the daemon's own
   `... [truncated at N bytes]` marker is never emitted, so the rig writes
   a malformed body to disk with nothing signalling the damage. Draining a
   multi-hour session through the journal also stalls on long streams.
   A corpus captured that way is unrecoverable: the bytes are gone, not
   reorderable.

   This is why `scripts/capture_driver.sh` redirects
   `routectl serve --port <port> 2> "$RUN/trace.log"` -- that redirect IS
   the driver runner's capture sink, and the driven daemon is not a service
   unit, so nothing truncates or journals it.

   **The sink must be styled: run the daemon with `NO_COLOR` unset.** The
   rig selects a trace line only on the `routectl_core::log_safe` target as
   the formatter draws it with styling on (dimmed target, dimmed `:`). The
   log sink writes an ESC inside any span or field value as the visible
   text `\x1b`, so no logged value can spell that styled target, while the
   same target as plain text can come from a span value (the client-chosen
   model name is logged raw as the `alias` span field). Styling is removed
   only from a line already selected, and timestamps come from its
   unstyled prefix. A log written with `NO_COLOR` set has no styled target
   at all: the rig lands nothing from it and says so on stderr. The driver
   runner boots its daemon with `NO_COLOR` unset for the same reason.

4. **Run the capture script:**

   ```
   scripts/capture_fixtures.sh --log /tmp/routectl-trace.log
   ```

   Fixtures land under
   `crates/routectl-cli/tests/fixtures/captured/<request_id>/`. The
   directory is gitignored: never commit it.

   Before promoting each fixture the rig runs
   `scripts/scrub-fixture.sh --write` over it, which rewrites your own
   home path (both `$HOME/...` and the dash-encoded `-home-...` form
   that appears in `.claude/projects/` dir names) to a neutral
   `/home/user` placeholder, and replaces the VALUE of every
   credential-shaped header with a redaction placeholder while keeping
   the header NAME. Auth redaction happens at write time on purpose: a
   capture against an OAuth lane records a live bearer token, and a
   corpus that ever held one is unpublishable no matter what a later
   scan says.

   Everything the write pass cannot safely rewrite is REFUSED rather
   than guessed at. Run the gate over a fresh capture:

   ```
   scripts/scrub-fixture.sh --check \
     crates/routectl-cli/tests/fixtures/captured/<request_id>
   ```

   It exits non-zero and names the pattern class (never the matched
   value) when a fixture still carries your git author name or email, a
   third party's `/home/<name>` prefix (plain or dash-encoded), your
   hostname, an `ls -l` / `ls -l@` / `ls -o` owner column naming a real
   account, an unredacted credential header, a `bearer <token>` value,
   or a raw vendor key (`sk-ant-api03-...`, `ghp_...`, `AKIA...`). The
   last two scan raw bytes anywhere in the fixture, not just header
   files: a body that captured a `cat .env` or a
   `~/.claude/.credentials.json` transcript carries a live credential
   with no header structure to key on.

   There is no automatic rewrite for those: remove the content by hand,
   or recapture the request without it. The deny set is derived at
   runtime from `$HOME`, `git config user.name` / `user.email`, and the
   hostname, so it works on any contributor's machine; a value the gate
   cannot read prints a warning naming the dropped class rather than
   silently narrowing.

5. **Run the private-corpus diagnostics against your corpus.** Each is
   an ignored test, run one at a time by exact name with the command in
   its row under "Explicit runs" above:

   ```
   cargo test -p routectl-cli --profile test-release --test replay_egress -- --ignored --exact egress_replay_all --nocapture
   cargo test -p routectl-cli --profile test-release --test replay_ingress -- --ignored --exact ingress_replay_all --nocapture
   cargo test -p routectl-cli --profile test-release --test conservation -- --ignored --exact conservation_over_the_private_corpus --nocapture
   cargo test -p routectl-cli --profile test-release --test tool_pairing_ingress -- --ignored --exact every_private_fixture_transcript_passes_pairing_validation --nocapture
   ```

   Each run ends in one of the outcomes described under "Explicit
   runs": `UNAVAILABLE:`, `UNUSABLE:`, `DIFFERENCE:`, or a pass with one
   `PASS:` count line. `--nocapture` also surfaces the per-fixture skip
   reasons and, for conservation, the bounded per-lane lines; without it
   cargo shows only the panic message of a run that did not pass.

   The two replay diagnostics drive real routectl code, so a fixture the
   replay path cannot reproduce (an unresolved model alias, a capture
   predating an invariant) is a `DIFFERENCE:`, not a skip; see
   [REPLAY-FIXTURES.md](REPLAY-FIXTURES.md) "Corpus scope" for what each
   replays and skips. Conservation re-runs no routectl code: it compares
   each fixture's captured ingress body against its captured outgoing body
   through the lane class and the exception table.

The replay corpus is per-contributor and ephemeral. Recapture freely
when routectl's wire output changes. The harness and the capture
script are the shared contract; the corpus is yours.

### Driver-mode capture

The recipe above is the LIVE-BOX mode: a trace drained from your own real
session, where the rig cannot observe which scenario produced the request,
which config was in force, how the client connected, or which wire shape
the scenario was meant to exercise. That mode stays tolerant of all four
being unset, because an empty pin is honest there.

`scripts/capture_fixtures.sh --driver-mode` is the other mode, for a
hermetic capture where a driver KNOWS every pin. It changes six things:

- **Seven pins become mandatory.** `ROUTECTL_FIXTURE_CASE_ID`,
  `ROUTECTL_FIXTURE_CONFIG_SHA`, `ROUTECTL_FIXTURE_CONNECTION_MODE`,
  `ROUTECTL_FIXTURE_WIRE_PATTERN`, `ROUTECTL_FIXTURE_EXPECTED_INGRESS`,
  `ROUTECTL_FIXTURE_DRIVER` and `ROUTECTL_FIXTURE_CONFIG_VARIANT` must be
  set; an unset one aborts the run naming the variable. An empty case id,
  driver or config variant would collapse distinct captures onto one
  landing directory and the corpus would quietly overwrite itself, and an
  empty wire pattern would land a fixture whose
  coverage claim nothing downstream can tell from a claim nobody recorded.

  **There is no `--wire-pattern` flag, and looking for one is the wrong
  move.** The runner DERIVES that pin from the case file, by reading
  `wire_pattern` out of `scripts/drivers/cases/<case-id>.json` through
  `scripts/drivers/lib/validate_case.py --field wire_pattern`. A flag
  would let a caller declare a pattern the case does not claim, which is
  the coverage lie one layer earlier than the fixture. If you drive the
  rig directly rather than through `scripts/capture_driver.sh`, you export
  the variable yourself; if you go through the runner, it is already set
  for you. Read the value the same way the runner does:

  ```
  python3 scripts/drivers/lib/validate_case.py --field wire_pattern \
    scripts/drivers/cases/plain-turn-01.json
  ```

  `ROUTECTL_FIXTURE_EXPECTED_INGRESS` is the exception that DOES arrive on
  argv, as the runner's `--expected-ingress`. Nothing the runner reads
  names the value: a lane config declares the EGRESS provider and says
  nothing about the client's inbound dialect (a translation lane exists so
  the two differ), and a case describes a dialect-agnostic interaction on
  purpose. The pin is a property of the (driver, lane) pairing the caller
  chose, so the caller supplies it -- with no default, because a default
  of `anthropic` would be silently wrong for exactly the non-Anthropic
  client the gate below exists to catch.

- **The expected ingress dialect is enforced against the TRACED one.**
  `meta.ingress_kind` is parsed out of the daemon's own trace, so it says
  which adapter really handled the request; the pin says which one the run
  was set up to reach. A client that accepts the runner's connection
  carriers and then talks its own dialect anyway lands a fixture that is
  evidence for the wrong dialect, and no environment check can see that --
  the environment recorded the intent faithfully. A disagreement refuses
  the promotion. The dialect vocabulary lives in
  `scripts/drivers/lib/ingress_kinds.sh` (a replica of `IngressAdapter::id()`,
  welded to it by the shell self-tests), and a pin outside it is a usage
  error rather than a guaranteed mismatch.
- **Landing keys on `(lane, case_id, driver, config variant)`**, at
  `<out>/<lane>/<case_id>__<driver>__<config_variant>/` rather than
  `<out>/<request_id>/`, so a rerun of the same case with the same driver
  and lane config produces a DIFF instead of a fresh sibling, while two
  drivers of one client (`claude-code`, `claude-code-print`) or two
  configs of one lane (`bedrock-invoke`, `bedrock-converse`) land side by
  side. `<driver>` is the name the driver recorded (its script basename)
  and `<config_variant>` the runner's `--lane` stem; each token must match
  `^[a-z0-9]+([.-][a-z0-9]+)*$` and the leaf is at most 255 bytes, or the
  rig exits 2. The rerun replaces the previous directory wholesale. Keep case ids neutral scenario names
  (`tools-multiturn-01`) and never derive one from the environment: the
  scrub check below reads `meta.json` too, so a hostname or a real path
  in a case id refuses the fixture.
- **A missing structural summary on either request-side direction fails
  that fixture** rather than warning. A capture with half its structural
  evidence is not a canonical fixture.
- **`scrub-fixture.sh --check` runs after `--write`** and a non-zero exit
  refuses the promotion, so a driver fixture is canonical by construction
  or it is not landed.
- **The lane must be CLASSIFIED by the scrub gate.** The rig asks
  `scrub-fixture.sh --lane-known <lane>` and refuses to promote on a
  non-zero answer. A `--check` pass says the fixture carries no residue of
  the credential shapes the gate knows; on a lane whose credential shape
  nobody has classified that proof is vacuous, so an unclassified lane
  fails closed. A lane the gate records as having no prefix-detectable
  shape -- with the reason written beside it, as bedrock's prefix-less AWS
  secret is -- counts as classified: that is a verdict, not ignorance. The
  table lives in `scripts/scrub-fixture.sh` and nowhere else, so adding a
  provider lane means adding its row there.

Any refusal exits non-zero, which is the signal a runner reads as "this
case produced no fixture". The full policy split is in the script header
(`scripts/capture_fixtures.sh --help`); the on-disk layout is in
[REPLAY-FIXTURES.md](REPLAY-FIXTURES.md).

### The hermetic driver runner

`scripts/capture_driver.sh` is what actually produces a driver-mode
capture. It boots a hermetic routectl, hands the daemon to a driver
command, and feeds the resulting trace to the rig:

```
scripts/capture_driver.sh --lane anthropic-api --case tools-multiturn-01 \
  --expected-ingress anthropic \
  -- scripts/drivers/<driver-script> [args...]
```

`--expected-ingress` is required and names the dialect the driven client is
expected to reach routectl on. It is validated against
`scripts/drivers/lib/ingress_kinds.sh` before any daemon boots and compared
against the TRACED dialect before any fixture lands.

Before any daemon boots, the run reads the LANE CONFIG and the CASE FILE.
The lane config it copies into the run's config root; the case file it reads
for the wire-pattern pin. Both are fail-closed: a lane with no committed
config, or a case whose file is missing or declares no valid `wire_pattern`,
is a usage error (exit 2) rather than a run that boots and lands an unpinned
fixture. Reading the case file at all is new -- the runner used to treat
`--case` as an opaque scalar and leave the case file entirely to the drivers.

What each run then does, in order:

1. Builds a throwaway workspace: a fresh `HOME` (empty), a fresh cwd that
   is a git repo with a SYNTHETIC author (`Fixture Driver
   <driver@fixtures.invalid>`), a fresh daemon config root carrying
   `routectl/config.toml` copied from the lane's committed config, and a
   separate, empty `XDG_CONFIG_HOME` for the driven client. A
   driven client runs tools and reads their output back into its own
   request bodies, so hermeticity is what keeps anything personal out of
   a fixture in the first place -- the scrub gate is the proof half of
   the same story, not a substitute for it.
2. Picks a free port AFTER probing `ss -ltn`, then starts
   `routectl serve --port <port> 2> "$RUN/trace.log"`. That redirect IS
   the capture sink: `init_tracing` writes to stderr and the driven
   daemon is not a service unit, so nothing truncates or journals it.
3. Polls `/health` as a PRECONDITION, requiring both that the pid it
   captured is alive and that the endpoint answers -- an occupied port
   leaves someone else's listener answering, so "something responds" is
   not proof. A daemon that never comes up aborts the run (exit 3) after
   printing the tail of the trace.
4. Runs the driver command with cwd in the throwaway repo and the base
   URL plus the five driver-facing fixture pins exported (case id, config
   sha, connection mode, wire pattern, expected ingress; the rig-only pins
   are set after the driver exits). `--help` lists the exact
   variable names -- that block is the contract a driver script codes
   against.
5. After the driver exits, whatever its status, saves the daemon's
   `/status/health` and `/status/usage` snapshots (see "Per-cell evidence"
   below).
6. Stops the daemon by the pid it captured from its own `$!` (never by
   name, and never under `setsid`, which would capture the wrapper), then
   runs the rig in `--driver-mode` against the trace, landing under
   `<out>/<lane>/<case-id>__<driver>__<lane config stem>/`, where
   `<driver>` is the `name=` the driver wrote to its run record. With no
   `--out`, that is `.routectl-driver-scratch/<lane>/<that leaf>/` at the
   repo root. The runner also forwards the sha256 of
   `scripts/drivers/<driver>.sh` as `meta.client_config_sha` (empty, with
   a warning, when no committed script has that name).

A cleanup trap runs on every exit path, so an interrupted or failed run
never leaves a daemon holding its port. Exit codes: 1 a file that holds a
credential could not be removed after a run that would have exited 0, or a step
without a code of its own failed (stderr says which), 2 usage, 3 unhealthy
daemon, 4 driver failure, 5 rig refusal, 6 no free port, 7 the rig ran
clean but landed no fixture, 8 (front-proxy only) the daemon is healthy
but its MITM listener never became ready, 9 the daemon was still alive
after SIGTERM, a grace period, SIGKILL and a second bounded wait (a
process in uninterruptible sleep keeps SIGKILL pending), so the rig never
ran on a trace that may still be growing; 9 replaces any other code the run
was already exiting with. 5 and 7 are separate because a
refusal means routectl produced a fixture the gate rejected (a defect,
never retry) while a zero landing means the case produced no completed
request (retryable). 8 is separate from 3 because MITM startup failure
is non-fatal to the daemon -- `/health` stays green while the proxied
CONNECT has nothing to hit -- so an operator debugging "healthy daemon,
dead proxy" from the unhealthy-daemon message would look at the wrong
layer.

`meta.config_sha` is the sha256 of the COMMITTED lane config
(`scripts/drivers/config/<lane>.toml`), not of the copy the run boots
from. The port arrives on the serve command line rather than as a rewrite
of that file precisely so the hashed identity stays stable: a per-run sha
could not distinguish config drift from a fresh run, which is the one
question the field exists to answer.

`scripts/capture_driver.test.sh` covers the runner against a STUB daemon
(`ROUTECTL_BIN` selects the binary) -- a real boot needs a credential and
CI has none.

### Per-cell evidence

Every run whose daemon became healthy leaves `<out>/.cell-evidence/` beside
the fixture, on EVERY exit path after that point (0, 4, 5, 7, 8, a signal).
It is what a matrix aggregator reads after the run workspace, trace
included, has been removed. A run that never became healthy (exit 3, or a
usage error) leaves none, and any `.cell-evidence/` from an earlier run into
the same `--out` is removed before boot, so an absent file is never an older
run's file. One `--out` per cell: a second run into the same landing root
replaces the first run's evidence. The directory is confined under
`--out-root` by the same check as `--out` (a symlink in its place is a usage
error). None of it changes the exit codes above. Writer:
`scripts/drivers/lib/cell_evidence.py` (the snapshots are fetched by the
runner itself).

| File | Written | Content |
|---|---|---|
| `health.json` | after the driver exits, before the daemon stops | `GET /status/health` body, byte for byte |
| `usage.json` | same, once settled (below) | `GET /status/usage?window=all` body, byte for byte |
| `fidelity.log` | after the daemon stops, before workspace removal | every `envelope field verdict snapshot` INFO line in the trace, ANSI-stripped, one per line (the `rc_parser_unlocalized_total`, `rc_field_named_no_row_total`, and `rc_field_verdict_rows` fields live only here, not in the health JSON) |
| `ingress_kinds.txt` | same | the distinct traced ingress dialect tokens (`anthropic`, `openai`, `openai-responses`), sorted, one per line |
| `upstream_errors.jsonl` | same | one JSON object per `upstream error body` line: `{"excerpt": str, "provider_kind": str, "status": int}`, excerpt capped at 512 bytes and cut after every vendor request id (`req_` plus 16 or more letters and digits, as a whole token) in the body is rewritten to `req_REDACTED`, so an Anthropic-format rejection keeps its reason text; the credential checks are made on the body as traced, never only on its rewrite: when the ORIGINAL body contains the value (16+ chars, looked for as is and with the percent and JSON escapes of the body undone, all or part of them; another encoding, such as base64, is not matched) of any `ROUTECTL_DRIVER_*_API_KEY`, `*_TOKEN` or `*_ACCOUNT_ID` the run holds, `scripts/scrub-fixture.sh --check` flags the original body for any class but `upstream-request-id` or flags the rewritten body at all (a key or token echoed into its text), or the check cannot give a verdict, the excerpt is the fixed `[omitted: credential-shaped content]` instead |
| `client_result.json` | from the cleanup trap, after the files above | see below |
| `stopped_trace.log` | last, and only when a signal stopped the run | the end of the daemon's trace, at most 16 MiB from a line start, mode 0600 (below) |

A signal (a caller's time limit, `--max-seconds`, Ctrl-C) ends the driven client
first, with every process group still descended from it: SIGTERM, 2 s, SIGKILL. A
process that detached itself is not found; in a cell the container's end ends it.
The runner waits for the client in the background, because bash holds a trap back
until a foreground command ends. The snapshots are then taken as on any run, with
shorter caps, so a stopped run leaves the same files, and its `usage.json` counts
when the daemon settles in time. `stopped_trace.log` holds the request and reply
bodies of the run's prompts. The daemon redacts credentials in its trace, and the
writer (`scripts/drivers/lib/kept_trace.py`) checks it: when the text holds a key
or token the run holds, the file is one line that says the trace was dropped.
Five spellings are searched for: the value as is, JSON-escaped with `/` plain or
as `\/`, and percent-escaped (`/` included) with upper or lower case hex digits.
Any other form is not, such as base64, another choice of escaped characters, or a
value a log line cut short. An account id is masked instead. A run that ends by
itself keeps no trace.

Each snapshot fetch is bounded (10 s, 8 MiB) and lands through a temp file,
so a snapshot is either the whole 200 body or absent. Serving
`/status/health` is also what makes the daemon emit the fidelity line, so
`fidelity.log` is non-empty only when that fetch happened while the daemon
was up. The three trace files are empty, not absent, when the trace held no
matching line.

The daemon writes each request's `request finished` line (target
`routectl_cli::handlers::request_finished_log`) before it queues the
request's usage row, and a separate writer stores the row a few ms later, so
a snapshot taken the moment the driver exits can miss the cell's last
requests. Before taking `usage.json`, the runner therefore waits for the
snapshot to settle: `cell_evidence.py settle` polls `/status/usage?window=all`
every 50 ms (each GET bounded in time and size) until `data.totals.requests`
equals the number of `request finished` lines in the trace whose
`operation=` is not `count_tokens` (every line counts, a repeated request id
included; lines are matched on the styled target, as below). It gives up
after 10 s with a warning and the run goes on. After the daemon stops,
`finalize` counts the same lines in the complete trace and compares them
with the `usage.json` it kept: when the counts differ, or
`data.observation.complete` is not `true`, `usage.json` is named missing
with the reason `unsettled <traced>/<ledger>` or `usage incomplete` (or
`usage unreadable: <why>`). The counts are trusted only when the daemon
finished cleanly and the trace is complete: a request still open when the
daemon is killed has neither a `request finished` line nor a usage row, so
both counts can agree on a total that misses it. `usage.json` is therefore
also named missing, whatever it counts, when the runner had to SIGKILL the
daemon after the SIGTERM grace (`daemon killed after the stop grace`), the
daemon exited non-zero on SIGTERM (`daemon exited <n>`), it survived
SIGKILL (`daemon survived SIGKILL`, exit 9), the trace could not be read
(`trace not read`), or a trace file was truncated
(`trace artifacts truncated`). The file may still be on disk; a reader
takes the `missing` entry, so the cell reads as unknown use, never as a
lower one.

`client_result.json`:

```json
{
  "case": "tools-multiturn-01",
  "connection_mode": "base-url",
  "driver_rc": 0,
  "exit": 0,
  "expected_ingress": "anthropic",
  "lane": "anthropic-api",
  "missing": {},
  "refused_replies": [
    {"count": 2, "reason": "choices[0].index: expected u32, found string"}
  ],
  "rig_rc": 0,
  "rig_skipped": "",
  "schema": "routectl-cell-evidence/1",
  "truncated": [],
  "turns": 3
}
```

- `schema` -- the layout marker, `routectl-cell-evidence/1`. A reader treats
  any other value as an unknown layout (cell incomplete), never as empty.
- `driver_rc` / `rig_rc` -- the driver command's and the capture rig's own
  exit codes; `null` when that step never ran (a driver failure has
  `rig_rc: null`). `exit` is this runner's exit code as it stood before the
  credential files were removed: when that fails on a run with `exit` 0, the
  runner itself exits 1.
- `rig_skipped` -- empty, or why the capture rig did not run on a run whose
  trace shows only the expected dialect:
  `pattern-not-applicable:<pattern>/<dialect>/<driver>`, for a case whose
  wire pattern that dialect or that driver's client cannot put on the wire
  (`scripts/drivers/lib/pattern_applicability.tsv`). `rig_rc` is then `null`
  and `exit` is 0: nothing was checked, nothing was refused, and no fixture
  lands. A reader treats an absent key as empty, and any other value, or
  that form beside a non-null `rig_rc`, as a corrupt result (cell
  incomplete).
- `turns` -- the number of turns in the case file.
- `missing` -- artifact name -> reason, for each of the five files above
  that could not be produced: a snapshot's reason is `http <code>`,
  `curl exit <n>` (time or size cap, refused connection), or `write failed`,
  and for `usage.json` also `unsettled <traced>/<ledger>`, `usage incomplete`,
  `usage unreadable: <why>`, or one of the stop and trace reasons above;
  a trace file's is `trace unreadable: <error class>`, or
  `daemon still running` on an exit 9 run, whose trace is never read. `{}` means every file
  is present.
- `refused_replies` -- why routectl refused a provider's reply, each reason with
  how many replies, most frequent first: the daemon's own words (the path of the
  member at fault and what is wrong with it), never a value of the reply. Read
  by `scripts/drivers/lib/refused_replies.py` from the router's `fallback to next`
  and `chain exhausted` lines and from the handler's lines for a failure the
  router did not log, so a refusal logged twice counts once. At most 16 rows of
  256 bytes; a last row with a `null` reason counts the rest. A reason takes the
  same credential checks as an error excerpt. `null` when the trace was not
  read; a reader treats an absent key the same way, as not known.
- `truncated` -- names of trace files that hit their cap (1 MiB of
  fidelity lines, 1000 error rows, 16 ingress tokens) and so are not the
  whole trace's record.

Matching anchors on the event boundary the daemon's formatter draws. The
runner boots the daemon with styling on (it unsets `NO_COLOR`), and with
styling the event's own target is the first dimmed target followed by a
dimmed `:` on the line; the log sink writes any ESC inside span or event
field text as the visible text `\x1b`, so no field value can spell that
boundary. The target found there must be the one sought
(`routectl_core::log_safe` for the ingress and error lines,
`routectl_cli::handlers::status::field_verdict_log` for the fidelity line)
and, ANSI-stripped, be followed directly by the event message; the ingress
token is the event's own first field (`ingress="<token>"` right after the
message). So neither a span value written before the target -- the
client-chosen model name is logged raw as the `alias` span field and can
spell a whole trace line -- nor a request body written after it, escaped or
raw, contributes. A line with no styled target contributes nothing.

A reader checks `schema` first, then takes an artifact's absence from
`missing`: an empty trace file means the trace held no matching line, while
a file named in `missing` was not produced at all.

### Planted-drop proof and its recorded snapshots

`scripts/wire_watch/planted_drop.test.sh` drives two cells through the
real runner and the REAL routectl binary against a python mock upstream
(`scripts/wire_watch/planted_drop.py`) on a probed free loopback port, in a
copy of `scripts/` with two throwaway lane configs (the runner boots each
daemon with `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1`, so every attempt is
checked):

| Cell | Lane | Plant | Expected finding |
|---|---|---|---|
| `request-leg-plant` | `responses->openai-responses` | the Responses request sends `input` as an empty string, which goes out as an empty list | `request` leg, `/input` (`changed`) |
| `clean-control` | `chat->openai-compat` | none (plain completion) | `loss_findings: []`, nonzero `checks` |

The plant is a known undeclared loss (`KNOWN_UNDECLARED` in
`crates/routectl-cli/src/handlers/zero_detection_tests.rs`). The script
checks on every run, with or without a binary, that it is still in that
list; when the loss is fixed its entry goes, and the script fails asking
for the plant to be swapped and the snapshots re-recorded. The check parses
that list in each layout rustfmt writes (empty, one entry, several).

There is no end-to-end response-leg cell: no undeclared response-leg loss
remains to plant. The response leg is proven in process by the
zero-detection harness's positive control
`the_walk_surfaces_an_undeclared_difference`.

`scripts/wire_watch/testdata/<cell>.health.json` are the two cells'
`/status/health` snapshots, recorded from a real run (never hand-edited) and
read by the wire-watch report tests:

```bash
cargo build --release -p routectl-cli --bin routectl
bash scripts/wire_watch/planted_drop.test.sh --record   # rewrite testdata/
bash scripts/wire_watch/planted_drop.test.sh            # compare fresh vs recorded
```

Normal mode compares each fresh snapshot's (lane, leg, path, path_class)
finding set with its recording. The binary is `ROUTECTL_BIN`, else
`release/routectl` under `CARGO_TARGET_DIR` (default `target/`); with
neither, the end-to-end half is a named SKIP and the weld and source
hygiene checks still run. `--plants off` runs the cells with the plants
removed and must fail the comparison.

### The (lane, variant) convention

A lane needing a second DEPLOYMENT SHAPE of the same provider spells it
`<lane>.<variant>` and commits `scripts/drivers/config/<lane>.<variant>.toml`.
`anthropic-api.front-proxy` beside `anthropic-api` is the shipped example:
same provider, same credential, one carrying a `[mitm]` block.

There is no variant mechanism. The runner resolves `$CONFIG_DIR/$LANE.toml`
and the dot is simply part of the lane name, so the convention costs one
filename and nothing else. That is also why it needs writing down: a
contributor who commits `config/<lane>-<variant>.toml` and passes the dotted
name gets a usage error rather than a run that boots the BASE lane and lands
a fixture whose `config_sha` names a file nobody chose. Both directions are
pinned in `scripts/capture_driver.test.sh` -- the dotted name resolves to
the dotted file's sha, and the hyphenated spelling resolves to neither.

The runner boots every lane's daemon with
`ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1`, so a driven run checks every attempt;
no lane config sets it. Every lane `scripts/wire_watch/cells.tsv` names
carries one `[models.<nick>]` entry per model the lane runs (a primary,
plus extras on any lane that lists them; the Bedrock lanes are
`bedrock-invoke` and `bedrock-converse` in us-west-2 and `bedrock-mantle`
in us-east-1), and `scripts/wire_watch/models.tsv` lists the same nicknames
for every such lane, and no other, with a tier
(`primary` runs every case (a `switch_model` case only on a lane with
both switch aliases, and never on `claude-code.sh` or a hermes driver), `extra` a small set, at most
`MAX_EXTRAS_PER_LANE` = 6 per lane; `listed` is in the account's window
but not run and has no `[models.<nick>]` entry), a family (the vendor's
product line as a lowercase token: `claude` for opus, sonnet and haiku
alike, `gpt`, `gpt-oss`, `nova`, `llama`, ...) and a thinking flag.
`scripts/wire_watch/model_sources.tsv` says where each lane's list came
from: one row per models.tsv lane (and none for any other),
`lane, state, as_of, source, window`. `state` is `refreshed` when the
list was rewritten from a lookup against the vendor and `hand` when it
was not (picked by hand or carried over); a run prints a `hand` lane as
NOT REFRESHED but never refuses it. `as_of` is the date the list was
taken, `source` the public host and what was read or run there (never a
key, profile name, account id or local path; `lane_configs.py`
`SOURCE_RE` fixes its characters), and `window` the support-window rule
that decided the list, except for a row pinned by project decision, which
the models.tsv header names: `bedrock-lifecycle-active`, `vendor-list`,
`codex-client-endpoint`, or `hand-unverified` (no rule applied). A `hand`
row is always `hand-unverified` and a `refreshed` row never is.
`lane_configs.read_model_sources` is its one reader. `scripts/drivers/config/lane_configs.test.sh`
(stdlib Python checker `lane_configs.py`) enforces all of it with a planted
failing copy per rule: the runner's daemon sampling rate and no lane
config carrying `[wire_check]`, the anthropic-api twins, the
models.tsv weld in both directions for every cells.tsv lane (a lane with
no rows fails, and no `listed` row in a lane config),
the six-column header, a known tier and a well-formed family on every row,
no nickname twice and no run upstream twice on a lane, at most six extras
per lane, a family taking a second extra only once every family among the
lane's rows (listed included) has the primary or an extra, one primary per
lane that `default`
points at, no alias glob shadowing a nickname, the `switch-from` and
`switch-target` aliases both or neither (each naming a primary or extra
nickname, the two on providers of different `format`), every primary or
extra on an `openrouter.ai` provider running a non-empty id followed by
`:free` unless the lane has a `paid_lanes.tsv` row (on a lane without one,
any `base_url` a primary or extra's provider declares a plain basic string
whose host the weld can read, no TOML escape), one well-formed
model_sources.tsv row per models.tsv lane (with no key, profile, account id
or path shape in a source), and each Bedrock lane naming only its key's
region. Add or drop a run model in
the lane config AND models.tsv together; the header of models.tsv states
how the extras are chosen.

**The variant is the config stem, recorded twice and nowhere else.** It is
the third token of the landing leaf (`<case-id>__<driver>__<lane config
stem>`, under the lane the TRACE reports), so both twins land under
`anthropic-api/` and are told apart by that token; and it is
`meta.config_variant`. `config_sha` still identifies the exact config bytes
that booted. Deliberately absent:

- **No `--variant` flag and no second lane-config sha**
  (`client_config_sha` hashes the driver script, not the lane config). A wire-affecting
  per-deployment value lives INSIDE the hashed file, where the one hash
  already covers it.

### The ROUTECTL_DRIVER_* contract: stable vs internal tuning

The namespace is public the moment a stranger can contribute a driver, so
the runner's own usage header (`scripts/capture_driver.sh --help`) carries
the split, in two lists plus the fixture pins:

- **STABLE** -- the documented on-ramp: the exported run contract
  (`ROUTECTL_DRIVER_PORT` / `_RUN` / `_WORK`), the front-proxy carriers, the
  client-binary overrides, the generic-agent argv names
  (`ROUTECTL_DRIVER_AGENT_*`), the client's PLACEHOLDER credentials
  (`ROUTECTL_DRIVER_CLIENT_API_KEY` / `_BEARER`), the real upstream
  credentials under the per-provider convention
  `ROUTECTL_DRIVER_<PROVIDER>_API_KEY` (plus `_ACCOUNT_ID` where the
  provider's auth surface needs one), and the two names that change the
  captured wire (`ROUTECTL_DRIVER_REQUEST_MODEL`, `_THINKING_TOKENS`).
  Renaming one breaks a contributor's driver or changes what a landed
  fixture MEANS.
- **INTERNAL TUNING** -- names that change only HOW a run executes on one
  box, with no landed fixture's wire shape depending on any of them: the
  port search window, the pty pacing seconds, the landing-root seam, the
  print driver's session id. Renameable without notice; nothing outside
  this repo should name them.
- **The fixture pins** (`ROUTECTL_FIXTURE_*`) are a third stable list,
  stable for the same reason they are mandatory: a driver echoes them and
  the rig refuses a run missing one, so a rename breaks both ends at once.

Two of those are one letter apart in intent and a contributor will confuse
them: `ROUTECTL_DRIVER_CLIENT_API_KEY` is the PLACEHOLDER the client holds
locally, which never leaves the daemon, while
`ROUTECTL_DRIVER_<PROVIDER>_API_KEY` is the REAL upstream credential
routectl injects on egress. The provider convention is keyed on the
PROVIDER (`anthropic`, `openai`, `gemini`, `bedrock`, `ollama`, `deepseek`,
`opencode`, `nvidia`, `openrouter`), never on the lane. The daemon reads the real credentials; the runner removes them,
and every other credential-shaped variable (`*_API_KEY`, `*_TOKEN`,
`*_SECRET`, `*CREDENTIALS*`, `AWS_PROFILE`, ...), from the driven client's
environment before it starts, keeping only the two placeholders. That
keeps a client from picking a real key up natively; it does not hide the
key from a client that goes looking (see "Residual credential exposure in
a cell" below).

The header is not prose a rename can silently outdate:
`scripts/capture_driver.test.sh` derives all three lists from it, derives
the namespace and the exported pins from the scripts, and asserts the sets
are equal in both directions. A name in a script and in neither list is
red; so is a classified name no script reads, and so is a sixth pin added
without a header row.

### Client profiles

`scripts/drivers/profiles/` holds named, committed CLIENT settings a driver
applies before launching its client, loaded by
`driver_load_client_profile` in `scripts/drivers/lib/common.sh`. The
directory holds no profiles today (and so is absent from the tree) -- the
seam and its rules ship first, populated by whoever has a cell that needs
one, and the rules below are the ones the first profile author must follow.

The set of profiles is CLOSED and committed: a driver names a profile that
exists in that directory (`<client>.<profile>.env`) or the run fails. There
is no path argument, no environment seam naming an out-of-tree file, and no
default, because a profile is part of what a fixture was captured under. A
profile earns a file only if it changes the request body SHAPE (thinking
tier, tool permission, an MCP server list, the model); settings set once and
never varied belong in the driver.

A profile is PARSED, not sourced: every line is `KEY=VALUE`, `#` comments and
blank lines aside, and the value is taken literally with no expansion and no
quote stripping. The loader refuses, by name: connection carriers
(`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, the proxy variables,
`NODE_EXTRA_CA_CERTS`); any key ending in `_API_KEY`, `_TOKEN`, `_SECRET`,
`_BEARER`, `_PASSWORD` or `_CREDENTIALS` (a suffix match, so
`MAX_THINKING_TOKENS` stays legal); and a `$` or a backtick anywhere in a
value.

One of them is enforced in code rather than stated, and it is the reason
the seam shipped before its first user:

**A profile is loaded BEFORE `driver_apply_anthropic_connection_mode`; a
load AFTER it is REFUSED.** That function's first act is to unset both
modes' connection carriers, because the runner forwards the caller's
environment and an operator who routes their own client through routectl
already has `ANTHROPIC_BASE_URL` set. A profile applied after the clear
could re-set that carrier, and the run would capture the operator's LIVE
daemon while landing a fixture labelled hermetic. That is a fault this
project caught once, so the loader carries a latch instead of trusting the
order, and it refuses connection carriers and provider credentials by name
on top of it.

`meta.client_config_sha` hashes the driver SCRIPT only
(`scripts/drivers/<driver>.sh`); a profile's bytes are not part of it.

### Where a driver capture lands: scratch, then promotion

A driver fixture lands in a SCRATCH tree by default and reaches the
reviewed corpus only through a second, deliberate step. Two roots, and
they are not interchangeable:

| Root | Path | What it is |
|---|---|---|
| Scratch (default `--out`) | `.routectl-driver-scratch/` at the repo root | gitignored by definition; nothing here is ever committed |
| Corpus | `crates/routectl-cli/tests/fixtures/driver/` | the reviewed destination, reachable only through the promote script |

Unlike the live-box `captured/` corpus, a driver fixture is hermetic by
construction -- no real prompts, a synthetic git identity, an empty HOME --
which is what makes it eligible for review and for gating in the first
place. Check `git status` after a promotion: the corpus is committed, so a
promoted fixture shows up as an addition staged for review.

The runner keys a landing on `(lane, case_id, driver, config_variant)`
(`<out>/<lane>/<case_id>__<driver>__<config_variant>/`), so a rerun of a
case with the same driver and lane config replaces that fixture
wholesale. With the corpus as the default, every exploratory rerun would
therefore overwrite a reviewed fixture in place. The scratch default is
what buys you a free rerun: capture, look at it, capture again, and
nothing tracked has moved.

Two flags govern the destination:

- `--out <dir>` -- where the fixture lands. Defaults to the scratch root
  above.
- `--out-root <dir>` -- the confinement root `--out` must live under. It
  WIDENS what `--out` may name, which is why it is itself restricted to a
  closed set: the scratch root, or the value of `ROUTECTL_DRIVER_OUT_ROOT`
  when the run sets it. A root taken on trust would leave `--out` compared
  against a path the same caller chose, which confines nothing.

Both refusals are usage errors (exit 2) and both happen before a daemon
boots, so a refused run costs nothing and leaves no directory behind.
`--out-root` outside the closed set is refused as "not an allowed landing
root"; an `--out` that resolves outside the root in force is refused for
containment, including via a symlinked component anywhere along the path.
The scratch root cannot be assumed present inside a run that mounts this
repo read-only, which is why the allowed set has an environment seam at
all rather than being a single repo-relative constant.

The resume marker the rig keeps is scoped to the landing root, so a
scratch run never suppresses a later corpus recapture of the same case.

**Promotion into the corpus is `scripts/promote_fixture.sh`, never a hand
`mv`.**

```
bash scripts/promote_fixture.sh \
  --from .routectl-driver-scratch/anthropic-api/plain-turn-01__claude-code__anthropic-api \
  --scratch-root .routectl-driver-scratch \
  --expected-ingress anthropic
```

`--from`, `--scratch-root`, and `--expected-ingress` are all required.
`--expected-ingress` is the second boundary of the ingress pin: the rig
checked it at capture time, and this check is what covers the window the
scratch root exists for -- a fixture inspected and hand-edited before it
lands. It arrives on argv rather than being read off the fixture because
`meta.ingress_kind` is the traced FACT this gate compares against, and a
fact checked against itself asserts nothing; `--scratch-root` exists
because the scratch tree can sit outside the repo entirely, so there is no
constant to derive it from, and a root guessed from `--from` would confine
nothing. `--to` selects the corpus root and defaults to
`crates/routectl-cli/tests/fixtures/driver`, confined to that default -- it
can narrow the destination but never leave the corpus. `--from` must name
a path exactly two components under the scratch root
(`<scratch-root>/<lane>/<case-id>__<driver>__<lane config stem>`), because
that pair IS the corpus key.

Two things the script does that a `mv` does not:

- It lands by RENAME-ASIDE-THEN-DELETE. A `mv` of one fixture directory
  over an existing one MERGES: files the previous capture wrote survive
  beside the new ones. File presence is part of the fixture schema -- an
  `upstream_response.json` present means the run was non-stream, absent
  means it streamed -- so a merged directory is a fixture no single
  capture ever produced, and every drift signal read off it is read off
  evidence that does not exist. Promoting instead stages a copy beside the
  destination, renames the old fixture aside, renames the new one into
  place, and only then deletes the old: a reader sees the whole old
  fixture or the whole new one, never a union.
- It re-runs `scrub-fixture.sh --check` on the STAGED COPY before any
  rename. The rig already checked at capture time, but a scratch fixture is
  by design hand-inspectable and hand-editable in between -- that is what
  scratch is FOR -- so this re-check is the only thing between an edited
  scratch fixture and the corpus.

Exit codes: 0 promoted, 1 the staged content failed the scrub gate
(nothing was promoted and the destination is untouched), 2 usage, a
confinement refusal, a `--from` that is not `<lane>/<leaf>` deep, or a
scrub gate that could not run at all.

### The canonical interaction set

What a driver run captures is one CASE: a file under
`scripts/drivers/cases/`, `<case_id>.json`, describing one interaction.
The set covers wire PATTERNS rather than models -- multi-turn tool loops,
cache breakpoints, thinking, large contexts, MCP tools, a reasoning effort
level and a mid-session model switch, plus a plain-turn baseline to diff
the others against. A case file names no binary and no flag: mapping
it onto a client's argv is a driver's job, which is what lets the same case
be replayed through every drivable harness.

The schema is documented in one place,
[../scripts/drivers/cases/README.md](../scripts/drivers/cases/README.md),
and enforced in one place,
`scripts/drivers/lib/validate_case.py` -- the drivers read their case
through it on every run, so a malformed case fails before a client opens a
session:

```
python3 scripts/drivers/lib/validate_case.py --check scripts/drivers/cases/thinking-01.json
```

A case DECLARES a wire pattern; whether the captured bytes exhibit it is a
separate question, answered by `scripts/drivers/lib/verify_pattern.py`. It
takes a fixture directory plus the pattern it claims and exits non-zero
with the failing clause on stderr:

```
python3 scripts/drivers/lib/verify_pattern.py \
  crates/routectl-cli/tests/fixtures/driver/anthropic-api/plain-turn-01__claude-code__anthropic-api baseline
```

Every predicate keys on the INGRESS side only -- the case controls what the
client sends, not the provider dialect the request is translated into.
`baseline`, `thinking`, and `cache-breakpoints` read the ingress structural
summary line from `structural.txt`; `tool-use-multiturn`, `large-context`,
`mcp-tools`, `effort` and `model-switch` read `ingress_request.json` (a
resent tool-call / result pair, a body floor, a finished call to the
drivers' own MCP server, an effort level, and a
`switch-target` model request that carries an earlier assistant turn).
`mcp-tools` needs one of the server's tools offered, a call to one, and that
call's result, matched by the call's id; being offered is not enough, and a
tool search or another tool's call does not count. It accepts the tools as
`mcp__fixture__add` / `mcp__fixture__echo` in any dialect's tool list, or as
`add` / `echo` inside an `mcp__fixture` namespace, which codex puts in the
top-level list or in an `additional_tools` input item; codex's call names
`add` and carries the namespace beside it.
`effort` also reads `meta.json`: the level the body must carry is the
`knobs.effort` of the case its `case_id` names, and a fixture with no
`case_id`, or a case whose `effort` is null, is refused. The body's level
is read off the one carrier of the dialect the ingress structural line's
`id` names, never another dialect's field: `output_config.effort`
(`anthropic`), `reasoning.effort` (`openai-responses`), or for `openai`
chat a nested `reasoning.effort` key when present (a null or non-string
value there means no effort), else the top-level `reasoning_effort`. An
absent or unknown `id` is refused. An Anthropic body with no
`output_config.effort` passes only when an enabled thinking block's
`budget_tokens` falls in the level's band of the product's
budget-to-level table (`level_from_budget` in
`crates/routectl-providers/src/effort.rs`, welded by
`scripts/drivers.test.sh`). The `large-context` floor is 128 KiB of
the parsed body with its `tools` key removed (re-serialized compactly as
UTF-8), and that body must also carry the synthetic filler rows the driver
writes: tool declarations alone can be larger than the floor and are not
context. A pattern token with no predicate
is REFUSED rather than waved through, so extending the closed vocabulary
without extending the table cannot promote an unverified fixture.

Ingress side does not mean Anthropic side. `tool-use-multiturn` runs ONE
census over every ingress dialect: it picks the turn list by which key the
captured body carries (`messages` for the Anthropic and chat-completions
shapes, `input` for the Responses shape) and matches the pair in each
dialect's own spelling -- `tool_use` / `tool_result` blocks, a `tool_calls`
array plus a `role: "tool"` turn, or `function_call` /
`function_call_output` items. The turn list is selected by PRESENCE, never
by the recorded `meta.ingress_kind`: that claim sits beside the
`wire_pattern` claim the predicate exists to check. A body carrying neither
key is refused naming both.

`baseline` is the deliberate exception: it is ANTHROPIC-ONLY, scoped off
the ingress line's own `id` token, and a claim on any other dialect is
refused by name. A non-Anthropic client's floor request carries tools its
own runtime requires rather than tools a case permitted, so `tools_len == 0`
describes a request that client cannot send -- and a per-dialect tool-count
floor keyed on a measured client tool count would pin that client's VERSION
into a predicate and lie at its next release. An absent `id` token is
refused too rather than defaulted, on the same rule as an absent count.

The three structural predicates exist twice, in Python here and as
reference logic in the Rust test suite, and
`scripts/drivers/lib/wire_pattern_classification.tsv` is the shared
classification set that keeps them honest: one structural line per record,
paired with the patterns it does and does not satisfy. BOTH sides assert
against it -- the Python predicates through `scripts/drivers.test.sh` and
the Rust reference logic through
`crates/routectl-cli/tests/wire_pattern_weld.rs` -- so agreement with one
recorded verdict on both sides is the two implementations agreeing with
each other, and a divergence is red rather than silent. Scoped to those
three predicates -- the body-census predicates (`tool-use-multiturn`,
`large-context`, `mcp-tools`, `effort`, `model-switch`) have no Rust counterpart to drift from, and a
structural line carries nothing that decides them.

That same Rust test carries the other weld: it parses `WIRE_PATTERNS` out
of `validate_case.py` and the predicate table out of `verify_pattern.py`,
both as text from sentinel-delimited blocks, and asserts the covered set is
exactly the vocabulary minus an explicit deferred list (empty today -- every
token in the vocabulary has a predicate). Extending the
vocabulary therefore turns it red until a predicate or a recorded deferral
lands -- the review moment each addition deserves. Renaming a sentinel
without updating the test makes the parse fail loudly; an empty parse is a
failure, never a coverage claim over nothing.

### The harness drivers

One FILE per harness under `scripts/drivers/`, never a dispatch statement:
a harness this box cannot drive has NO file, because a dead branch still
reads as coverage and a harness whose name cannot be committed could not be
driven at all if the enumeration lived in tracked content. Shared behavior
(reading the case, seeding the throwaway cwd, the daemon precondition, the
client-version read) lives in `scripts/drivers/lib/common.sh`, and the MCP
server of an `mcp-tools` case, with the checks that it was used and is
gone, in `scripts/drivers/lib/mcp.sh` (see
[scripts/drivers/README.md](../scripts/drivers/README.md) "The MCP server").

| Driver | Client | Selected by |
|---|---|---|
| `claude-code.sh` | interactive Claude Code | `ROUTECTL_DRIVER_CLAUDE_BIN`, default `claude` |
| `claude-code-print.sh` | `claude -p` / Agent SDK print mode | same variable; the same binary, a different wire shape |
| `external-agent-cli.sh` | any third-party Anthropic-dialect CLI | `ROUTECTL_DRIVER_AGENT_BIN`, REQUIRED, no default |
| `codex.sh` | the codex CLI, which speaks the responses dialect | `ROUTECTL_DRIVER_CODEX_BIN`, default `codex` |
| `hermes-anthropic.sh` | the hermes CLI on the anthropic dialect, through `external-agent-cli.sh` | `hermes` from PATH |
| `hermes-responses.sh` | the hermes CLI on the responses dialect | `hermes` from PATH |
| `hermes-chat.sh` | the hermes CLI on the chat-completions dialect | `hermes` from PATH |
| `pi-anthropic.sh` | the pi CLI on the anthropic dialect, through `external-agent-cli.sh` | `pi` from PATH |
| `pi-responses.sh` | the pi CLI on the responses dialect | `pi` from PATH |
| `pi-chat.sh` | the pi CLI on the chat-completions dialect | `pi` from PATH |

The hermes drivers share `scripts/drivers/lib/hermes.sh`. The responses and
chat dialects have no base-url environment carrier in hermes, so those two
drivers write a hermes config under the run's throwaway HOME declaring one
custom provider (`base_url` = the daemon's `/v1`, `api_mode`
`codex_responses` or `chat_completions`, `key_env` naming the local
placeholder's variable), name that provider as `model.provider` (hermes
refuses a non-interactive turn as an unconfigured first run unless `model`
names a provider or a provider key is in the environment; a `providers:`
entry alone does not count), and select it with `--provider` on every turn.
All three clear the inherited routing variables hermes reads, so a stray
`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL` or `HERMES_TUI_GATEWAY_URL` cannot
steer a turn past the daemon, and all three refuse front-proxy mode. A
hermes turn starts a detached gateway daemon for the run's hermes home
that would otherwise idle on after the cell and keep writing into a run
workspace the runner is removing; the driver stops it with `hermes
gateway stop` when it exits, scoped to that home. The stop is bounded in
time and best effort: when it fails or times out the driver exits with
its own status and does not check that the daemon is gone. The self-test
injects a stub `hermes` through PATH; none of them names a binary
override.

The pi drivers share `scripts/drivers/lib/pi.sh`. pi has no base-url
environment carrier on any dialect -- its anthropic provider ignores
`ANTHROPIC_BASE_URL` -- so all three write `models.json` under
`$PI_CODING_AGENT_DIR` inside the run's throwaway HOME: `pi-anthropic.sh`
overrides `providers.anthropic.baseUrl` with the daemon's root, and the
responses and chat drivers declare one custom provider (`baseUrl` = the
daemon's `/v1`, `api` `openai-responses` or `openai-completions`). The file's
`apiKey` is `$PI_ROUTECTL_LOCAL_API_KEY`, a variable name pi resolves at
request time, so no key value is written. `settings.json` beside it carries
the case knobs pi takes only from settings (`defaultTools`,
`defaultThinkingLevel`, `cacheWarming`). pi's `-c` silently starts a fresh
session when there is none to continue, so turn 2 of a multi-turn case runs
only once turn 1 left a session file; `pi-anthropic.sh` gets the same check
from `lib/pi-continue-guard.sh`, the binary it hands `external-agent-cli.sh`.
All three refuse front-proxy mode, and the self-test injects a stub `pi`
through PATH.

### Running a case

Every command in this section drives a real client against a real upstream:
it needs a working credential and it SPENDS TOKENS. Nothing below is safe to
run as a smoke test.

```
scripts/capture_driver.sh --lane anthropic-api --case tools-multiturn-01 \
  --expected-ingress anthropic -- scripts/drivers/claude-code-print.sh
```

That lands
`.routectl-driver-scratch/anthropic-api/tools-multiturn-01__claude-code-print__anthropic-api/` --
scratch, not the corpus; promote it with `scripts/promote_fixture.sh` once
you have reviewed it. Add `--keep` to retain the run workspace, which holds
the trace, the client's own output, and `client.txt` (the version the driver
read from the binary at run time). A rerun of the same case re-lands on the
same path and produces a diff.

The MITM mode selects its own second port, exports the two carriers
(`ROUTECTL_DRIVER_PROXY_URL`, `ROUTECTL_DRIVER_PROXY_CA`) into the driver
environment itself, and gates the run on the proxy listener actually
being ready (exit 8 when it is not). The CA it points a client at is the
one the daemon mints at listener start, under the run's throwaway config
root at `mitm-certs/current/mitm-ca-cert.pem` -- `current` is the
generation symlink the cert store swaps on re-mint. The lane must be the
`[mitm]`-carrying twin; the mode and the lane config are checked against
each other before any daemon boots:

```
scripts/capture_driver.sh --lane anthropic-api.front-proxy --case thinking-01 \
  --connection-mode front-proxy --expected-ingress anthropic \
  -- scripts/drivers/claude-code.sh
```

Both modes matter because they emit different wire shapes: a front proxy
carries `role:"system"` turns inside `messages[]` while `base-url` inlines
the same content as system-reminder text and sends zero system turns. A
silent fallback would land a fixture labelled `front-proxy` whose shape is
`base-url`, and every later cross-mode diff would read as client drift.

Driving the third harness supplies its binary and the flags it answers to;
the driver's header lists them. A multi-turn case through it requires
`ROUTECTL_DRIVER_AGENT_CONTINUE_FLAG`, because N independent one-shots
would land a fixture labelled multi-turn whose trace holds N first turns.

```
ROUTECTL_DRIVER_AGENT_BIN=<binary> \
ROUTECTL_DRIVER_AGENT_CONTINUE_FLAG=--continue \
ROUTECTL_DRIVER_AGENT_MODEL_FLAG=-m \
scripts/capture_driver.sh --lane anthropic-api --case thinking-01 \
  --expected-ingress anthropic -- scripts/drivers/external-agent-cli.sh
```

Each hermes and pi driver pins one dialect, so the expected ingress follows from
the file:

```
scripts/capture_driver.sh --lane openai-responses --case tools-multiturn-01 \
  --expected-ingress openai-responses -- scripts/drivers/hermes-responses.sh
scripts/capture_driver.sh --lane openai-compat --case tools-multiturn-01 \
  --expected-ingress openai -- scripts/drivers/hermes-chat.sh
scripts/capture_driver.sh --lane anthropic-api --case tools-multiturn-01 \
  --expected-ingress anthropic -- scripts/drivers/pi-anthropic.sh
scripts/capture_driver.sh --lane openai-responses --case tools-multiturn-01 \
  --expected-ingress openai-responses -- scripts/drivers/pi-responses.sh
scripts/capture_driver.sh --lane openai-compat --case tools-multiturn-01 \
  --expected-ingress openai -- scripts/drivers/pi-chat.sh
```

### A driver corpus is a snapshot of a client VERSION

`meta.client.version` is the decay clock. Claude Code auto-updated 2.1.169
-> 2.1.245 across one restart and changed its request shape mid-week; every
driver reads the version from the binary at run time and fails the run when
the binary cannot state it, because a fixture with no version cannot say
which client shape it pins. Case keying is what converts that decay from
silent rot into a visible diff.

`scripts/drivers.test.sh` covers the case set and every driver against a
stub daemon AND a stub client, injected through the same binary overrides
listed above -- a real run needs a credential and spends tokens.

### Running a capture in a container

`scripts/container/` holds a second WAY TO RUN the same capture: a
Dockerfile, a build script, a host wrapper, and their self-tests. The
wrapper is a CALLER of `scripts/capture_driver.sh`, never a mode inside it.
Neither the runner nor the rig has a container-conditional branch (a
self-test asserts that), so the host path stays fully supported and
abandoning the container path costs nothing but deleting a directory.

Build the image locally. There is no registry and no published artifact --
the image is reproducible from the committed Dockerfile alone, and the base
is pinned by digest so two contributors cannot silently differ on glibc:

```
bash scripts/container/build.sh
```

The image carries four clients -- claude, codex, pi (npm package
`@earendil-works/pi-coding-agent`, installed with `npm ci` from the committed
`scripts/container/pi/package-lock.json`, on an official Node tarball
verified against its pinned sha256), and hermes (the upstream release tag, checked
against a pinned commit, dependencies from its own `uv.lock`). The pins are
the committed record of which client versions the tree builds: the claude,
codex, and hermes pins are build ARG defaults in the Dockerfile, pi's is its
committed lock, and `ARG PINS_AS_OF` records the date they were last
refreshed. Every pin is enforced at build time: each install step fails the
build when its client reports a version other than its pin (claude, codex,
and pi by exact `--version` output, hermes by its tag resolving to the pinned
commit and its version line). Re-pin by editing the ARG defaults and
`PINS_AS_OF` and committing. A one-off build can override one with
`--claude-version`, `--codex-version`, or `--hermes-version <tag>
--hermes-commit <sha>` (the two hermes flags go together, because the build
refuses a tag that does not resolve to the commit); it gets its own derived
tag. pi has no flag: its version is whatever the committed lock resolves, so
`build.sh` reads it from that lock and passes it to the build (the Dockerfile
carries no second copy). Re-pin pi by regenerating the lock.

The tag is derived from all four pins and the hermes commit
(`routectl-capture:claude<v>_codex<v>_pi<v>_hermes<v>_commit<sha>`), so
changing any one pin builds a different tag, and each pin is also recorded as
a `routectl.capture.*` image label; a build at the committed defaults also tags
`routectl-capture:default`, which is what `run_capture.sh`,
`scripts/wire_watch/run.py`, and the container self-tests use when given no
`--image`. `--tag <repo>:<tag>` names the tag outright and is the only tag
applied.
Never a bare `:latest`, which would let a rebuild replace the image a fixture
was captured under. `--dry-run` prints the resolved pins, the tags, and the
build command without touching docker. Exit codes: 0 built (or dry run
printed), 1 build failed, 2 usage, 3 docker missing. After a build the
script reports the version every client prints in the finished image, run as
an unprivileged uid; a fixture still records the version read off the running
binary.

The image carries the client and its runtime dependencies. It carries NO
routectl binary and no Rust toolchain: build routectl on the host first
(`cargo build --release`) and the wrapper bind-mounts it in. A toolchain
layer would make the image a build environment and a fixture's provenance a
question about which compiler ran where.

Then run a capture through the wrapper. This spends real tokens and needs a
real credential on the host, exactly like a host-path run:

```
bash scripts/container/run_capture.sh --scratch /var/tmp/routectl-cell -- \
  --lane anthropic-api --case plain-turn-01 --expected-ingress anthropic \
  -- /workspace/scripts/drivers/claude-code-print.sh
```

The runner `cd`s into the run's throwaway repo before it `exec`s the
driver, so it anchors a slashed relative driver path to the directory it
was INVOKED from first: `scripts/drivers/...` works from the repo root on
the host, and from the cell's `/workspace` working directory alike. The
absolute form above is equivalent; a bare name with no slash is still a
PATH lookup.

Two `--` separators, and that is deliberate: the wrapper's own flags stop at
the first one, everything after it is the runner's argv verbatim, and the
runner's own `--` still introduces the driver command. `--image <tag>`
selects a non-default image. `--name <name>` names the container so an
orchestrator can `docker rm -f` exactly that cell; it must be
`routectl-cell-` followed by 1-63 of `[a-z0-9_.-]` (first `[a-z0-9]`),
anything else is exit 2. The fixed prefix keeps a name from reading as a
hex container-id prefix, which `docker rm -f` would otherwise resolve to
another container.

Two flags bound a cell:

- `--max-seconds <n>` -- wall-clock bound on the whole cell, a positive
  integer, default 3600. The container's PID 1 is
  `timeout --foreground --kill-after=120s <n>` around the runner: SIGTERM at
  `<n>` seconds, to the runner alone so that its daemon stays up for the
  snapshots, SIGKILL 120 seconds later. The wrapper exits 124 when the bound
  fired and the runner stopped within the grace, 137 when the kill-after
  fired. Being PID 1, the bound holds even if whatever launched the wrapper
  has died; a caller with its own timeout sets this above it.
- `--tmp-size <size>` -- cap on the in-cell `/tmp` tmpfs, default `1g`
  (digits, then `k`, `m` or `g`). The runner's whole workspace (trace,
  client HOME, work dir) lives under `/tmp`, so this caps a run's bulk
  writes. A bad value for either flag is exit 2, before docker runs.

What crosses the boundary, and nothing else:

| Host side | In-container | Mode |
|---|---|---|
| this repo | `/workspace` | READ-ONLY |
| the host routectl binary | `/usr/local/lib/routectl/bin/routectl` | READ-ONLY |
| `--scratch <dir>` | `/scratch` | writable; the only host-visible output (landed fixtures and `.cell-evidence/`) |
| (no host path) | `/tmp` | tmpfs, capped at `--tmp-size`, writable and exec; discarded with the container |
| (the image itself) | `/` and everything else | READ-ONLY (`--read-only`) |
| one credential per `--provider` except `bedrock` | `ROUTECTL_DRIVER_<PROVIDER>_API_KEY` | forwarded BY NAME |
| `--provider bedrock` only: a generated one-profile AWS config | `/etc/routectl-aws/config` | READ-ONLY |
| `--provider bedrock` only: that profile's credential_process file | `/etc/routectl-aws/credential` | READ-ONLY |

#### The per-provider credential convention

Read this before writing a lane config. The variable name is keyed on the
PROVIDER, never on the lane:

```
ROUTECTL_DRIVER_<PROVIDER>_API_KEY
```

with `<PROVIDER>` the upper-cased form of a name in routectl's own provider
vocabulary -- `anthropic`, `openai`, `gemini`, `ollama`, `deepseek`,
`opencode`, `nvidia`, `openrouter` (`bedrock` signs with an AWS profile
instead, below). Both openai kinds
(`openai-responses` and `openai-compat`) share the ONE `openai` name,
because routectl's own conventional-env-var table gives them one variable:
an `openai-responses.toml` lane and an `openai-compat.toml` lane both
resolve `ROUTECTL_DRIVER_OPENAI_API_KEY`. A per-lane spelling would
multiply the names a contributor has to know by the number of lanes, and
would make two lanes on one credential look like two credentials.

**Do not confuse these with the client placeholders.** They are one letter
apart in intent, and this is the confusion that costs an afternoon:

| Variable | What it is |
|---|---|
| `ROUTECTL_DRIVER_CLIENT_API_KEY`, `ROUTECTL_DRIVER_CLIENT_BEARER` | PLACEHOLDERS. What the driven CLIENT presents to the LOCAL daemon; never reaches an upstream. Defaulted to obviously-fake values in `scripts/drivers/lib/common.sh`, and correctly so -- the MITM seam only checks that a bearer is PRESENT. |
| `ROUTECTL_DRIVER_<PROVIDER>_API_KEY` | The REAL upstream credential routectl injects on egress. A lane config names it as `credential = "env://..."`, except the Claude seat lanes (see "The Claude seat lanes" below). Never defaulted, never placeheld: an absent one refuses the run. |

A provider whose egress needs more than a bearer gets one additional
variable per extra field, same keying:
`ROUTECTL_DRIVER_<PROVIDER>_ACCOUNT_ID`. Today exactly one provider needs
it -- an `openai-responses` entry on the `chatgpt.com` Codex host with a
static credential REQUIRES the seat's ChatGPT account id, so a codex lane
config pairs `credential = "env://ROUTECTL_DRIVER_OPENAI_API_KEY"` with
`account_id_ref = "env://ROUTECTL_DRIVER_OPENAI_ACCOUNT_ID"`.

**The Claude seat lanes.** `anthropic-api.toml` and its twin
`anthropic-api.front-proxy.toml` name the managed login
`credential = "oauth://anthropic"`, the way the live service does, because
routectl presents the generated Claude Code identity (and with it the cloak)
only for a managed Anthropic login on `api.anthropic.com`; a static `env://`
credential on the same host presents none of it, and a non-Claude-Code client
on such a lane reaches Anthropic as plain API traffic. Both set
`[usage] poll = false`, so no cell daemon polls the seat's usage endpoint.

The login is not the operator's seat. The wrapper forwards the seat's access
token (`ROUTECTL_DRIVER_ANTHROPIC_API_KEY`) and its expiry
(`ROUTECTL_DRIVER_ANTHROPIC_EXPIRES_AT`, unix seconds, from the seat record's
`expires_at_unix`) by name, from the same source: an exported token needs an
exported expiry, never the seat's. Inside the cell, before `routectl serve`
starts, `capture_driver.sh` writes the cell login: one file,
`$XDG_CONFIG_HOME/routectl/credentials.json` under the daemon's throwaway
config root, mode 0600, holding the one seat `anthropic` with that token,
that expiry and an EMPTY refresh token. The driven client runs on a separate,
empty config root, so the file is not in its own config tree. It is never
logged or put on an argument vector, and it is removed with the run workspace
when the run exits (even under `--keep`). That removal is an exit trap, which
SIGKILL skips: in the capture cell's default workspace the file still dies
with the container (its /tmp is a tmpfs and the container runs with `--rm`),
but a SIGKILLed run whose `--work` is under `/scratch`, or one of
`capture_driver.sh` directly on a host, leaves it in the 0700 run workspace
until someone deletes it. The refresh token never enters the container, so
nothing a cell runs can rotate the seat's grant or sign it out. The token and
its expiry are taken from one read of the seat record.

The wrapper refuses the cell (exit 20, by name) when the expiry is missing or
not a unix time. It refuses it with exit 21 when the token expires before the
cell's whole possible life is over: a 60 s start margin, the wall-clock bound
(`--max-seconds`), the 120 s kill-after grace, and the last 300 seconds
before expiry, the earliest routectl refreshes a managed login. No refresh can fall due
inside a cell. Renew the seat on the host and rerun. The wire-watch rig reads
the same expiry before its first cell: it shortens its deadline so every seat
cell it admits can finish inside the token's life, refuses the whole run
(exit 6) when the token cannot cover one cell, and records a cell that still
hits exit 21 as `CAP_REACHED(seat-expiry)`, which leaves the run INCOMPLETE.
The runner itself refuses (exit 2) a seat lane started without either value. An upstream 401
inside a cell that names the credential invalid sets the seat aside with no
refresh attempt, because the refresh token is empty. Any other 401 still makes
routectl attempt one refresh; the token endpoint refuses it, it cannot touch
the seat, and the request fails as an auth failure.

**Residual credential exposure in a cell.** The runner strips every
upstream credential from the driven client's own environment, so no
client picks a provider key up natively and puts it on the daemon's wire
or into a fixture. That strip is not an isolation boundary against a
client that deliberately looks. The runner (PID 1 in the cell) and the
daemon run under the same uid in the same container as the client, so
their `/proc/<pid>/environ` still holds every forwarded
`ROUTECTL_DRIVER_<PROVIDER>_*` value, including the seat access token on
anthropic and openai cells, and a shell tool in the driven agent can
read it. The same goes for the cell login on a managed-login lane: it is in
the daemon's config root, not the client's, but the client shares the uid
and can open it by absolute path under `ROUTECTL_DRIVER_RUN`. This is
accepted: a cell runs the project's fixed prompts, and
the agent has the access the operator's own client already has. Stronger
isolation would need a separate uid for the client, or key delivery that
never enters a process environment. `scripts/container/run_capture.test.sh`
pins both sides: the key is absent from the client's environment and
present in `/proc/1/environ`.

`--provider <name>` (repeatable, default `anthropic`) selects which
credentials cross the boundary. How each one is obtained depends on whether
it is an OAuth provider on this box, and the wrapper decides that per
provider:

- **the env var is set** -- passed straight through. The explicit act wins,
  and it is the only way to reach the api-key surface of a provider whose
  seat holds an OAuth credential.
- **no env var, a seat entry exists** -- extracted on the HOST from the seat
  file. Note the seat is keyed by OAUTH ID, not by provider name: the
  `openai` credential lives under `codex`. With
  `ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=<label>` set, the anthropic
  credential is read from the labelled seat `anthropic#<label>` (the key
  `routectl login anthropic --label <label>` writes) instead of the default
  `anthropic` one. The label is one or more of `[A-Za-z0-9._-]`; a set value
  outside that, empty included, is refused with exit 2 before docker, naming
  the variable. A labelled seat with no token is exit 20: the default seat
  is never read in its place. `openai` keeps its `codex` seat.
- **neither** -- REFUSED BY NAME, exit 20. An empty credential would 401 at
  the upstream and surface as the runner's retryable exit 7, which is
  indistinguishable from a case that produced no request. `gemini`,
  `ollama`, `deepseek`, `opencode`, `nvidia` and `openrouter` are not OAuth
  providers, so their credentials (`ROUTECTL_DRIVER_<PROVIDER>_API_KEY`,
  e.g. `ROUTECTL_DRIVER_GEMINI_API_KEY`) can only arrive as an env
  passthrough.
- **`bedrock` is an AWS profile**, never a forwarded key. The Bedrock lane
  configs use `credential = "aws://profile/routectl-cell"` with
  `auth = "aws-sigv4"`, a fixed placeholder. `--provider bedrock`
  requires `--aws-profile <name> --aws-config <file>
  --aws-credential-file <file>`: the wrapper parses the
  operator's whole config and emits only that profile's allowlisted keys
  (`scripts/container/aws_profile.py`, strict, fails closed on duplicates,
  ambiguity, keys outside `credential_process` / `region` / `output`, or any
  credential_process other than `/bin/cat <absolute path>`), writes
  `[profile routectl-cell]` with the credential_process pointed at
  `/etc/routectl-aws/credential`, and mounts that file and the credential
  file read-only. The runner sets `AWS_CONFIG_FILE` (and
  `AWS_SHARED_CREDENTIALS_FILE=/dev/null`) for the daemon alone; the driven
  client's environment carries no `AWS_*` name. Missing or refused inputs
  are exit 20, naming the profile and the problem, never a value.

- **The read-only repo is load-bearing**, not tidiness. A driven agent runs
  with file tools and permission prompts disabled; a writable repo mount
  would let the thing under capture edit tracked source, and a capture is
  evidence only if the tree that produced it did not move under it. That is
  also why `--scratch` is required and must be outside the repo: with the
  repo read-only there is nowhere inside it a fixture could be written. The
  wrapper passes `--out /scratch` and `--out-root /scratch` to the runner and
  sets `ROUTECTL_DRIVER_OUT_ROOT` so `/scratch` is a member of the runner's
  closed set of allowed landing roots.
- **NO SEAT FILE IS MOUNTED**, and no copy of it exists inside the
  container; the only login file a cell holds is the cell login above,
  written inside the cell from forwarded values and holding no refresh
  token. For a seat-backed provider the wrapper reads the access token on
  the HOST and forwards it by environment variable NAME rather than as a
  value in an argument vector. Nothing in the container can refresh,
  rewrite, or perturb the operator's seat store. Mounting the seat
  read-only was measured to be worse than not mounting it, so do not
  reintroduce a mount for it.
  `ROUTECTL_CAPTURE_CELL_SEAT` overrides which seat file is read, and
  `ROUTECTL_BIN` which host binary is mounted; both exist so the self-test
  can drive this script end to end with no credential and no daemon.
- **No other host environment is forwarded.** That is a property, not an
  omission: an inherited `ANTHROPIC_BASE_URL` is how a capture once recorded
  a daemon nobody meant to capture, and a container starting from an empty
  environment cannot inherit one. Only the credential variables of the
  providers the run asked for cross -- a run that did not name a provider
  forwards nothing for it, even when the seat holds one.
- **Default bridge networking, stated explicitly** even though it is
  docker's default. The isolation the cell provides rests on the container
  NOT being on the host's loopback, and a daemon whose default network had
  been reconfigured would change that property while every assertion about
  it still passed.
- `--user` carries the host uid/gid, so the fixture lands owned by you. A
  root-owned fixture could not be promoted or scrubbed without sudo.

**The wrapper's exit code is the runner's, verbatim.** 0 through 9
mean exactly what they mean on the host path, so a caller reads one contract
either way. The wrapper's own refusals occupy a disjoint range, one code
each, and every one of them fires before docker is consulted at all -- so a
refusal reads identically on a box with no docker installed:

| Code | Refusal |
|---|---|
| 10 | `--network host` or `--network=host` in the caller's argv |
| 11 | `--net host` or `--net=host` |
| 12 | `--privileged` |
| 13 | `--pid host` or `--pid=host` |
| 14 | any caller-added mount flag (`-v`, `--volume`, `--mount`, `--tmpfs`, `--volumes-from`) |
| 15 | the host routectl binary is missing or not executable |
| 16 | the scratch root is inside this repo |
| 17 | docker is not installed or not on PATH |
| 18 | the image is not present locally |
| 19 | the seat file is unreadable (only when a seat-backed provider was asked for) |
| 20 | an asked-for provider has neither a seat entry nor its env var, or (bedrock) its AWS profile inputs are absent or refused, or (anthropic) the token's expiry is missing or not a unix time |
| 21 | (anthropic) the token expires too soon to outlast the cell; renew the seat on the host |

The first four get their own codes rather than sharing one because each
independently dissolves the isolation the cell exists for, and a caller who
reads only the number must be able to tell them apart. The mount refusal is
deliberately an over-approximation: those tokens are refused anywhere in the
argv, including after the driver separator. The image is never pulled from a
registry (18 rather than a pull), because a run against a registry image
would capture under a layer set nobody in this repo committed.

The scripts have shell self-tests in the same directory, which skip BY NAME
when docker is absent rather than silently:

```
bash scripts/container/run_capture.test.sh
bash scripts/container/image_scan.test.sh
```

`run_capture.test.sh` sources `run_capture_aws.test.sh`, the bedrock AWS
profile legs: a synthetic AWS directory with a second profile, a
`[default]` and a shared-credentials file planted as markers, the exact
bytes the cell config must carry, and one refusal row per ambiguity or
foreign shape the reader must reject.

The wrapper's refusal legs need no docker at all -- the wrapper decides every
one of them from its argv and the host filesystem -- so they run everywhere;
only the legs that actually start a container skip. Each property the
refusals protect is then asserted from INSIDE a container by a driver stub
that attempts the write and reports what happened, which is the only honest
place to assert it. The layer scan runs this repo's own
`scripts/scrub-fixture.sh` over the extracted content of every image layer,
so credential vocabulary keeps exactly one owner, and it carries a positive
control proving the scan can fail. Vendored client content that matches a
gate rule (base64-embedded binaries, an SDK's documented example key,
placeholder keys in templates) is accounted file by file and class by class
in the scan's own list; an entry the scan no longer finds fails the run, so a
client re-pin forces that list to be re-read.

## Capturing an upstream rejection fixture

Capability-learning parsers are tested against real upstream rejection
envelopes committed under
`crates/routectl-router/tests/fixtures/rejections/<dialect>/<case>.json`.
`scripts/capture-rejection.sh` turns one rejection the daemon already
logged into such a file. Its source is the DEBUG `upstream error body`
line, which is redacted and capped in-process, so the script never
handles a raw upstream body.

1. Run the daemon with a file sink and the DEBUG line enabled:

   ```
   ROUTECTL_LOG=routectl=info,routectl_core::log_safe=debug,routectl_router::router::dispatch=debug \
     routectl serve 2>/tmp/routectl-debug.log
   ```

   The `dispatch=debug` directive enables the router's class-decision
   line, the only per-attempt record of the lifted error type; without it
   the fixture carries no `lifted_type`.

   Leave `ROUTECTL_LOG_REDACT_PROMPTS` unset: with it on, the line holds
   the length of the provider's message in place of the text.

   Use a scratch `XDG_CONFIG_HOME` for a one-off capture daemon.

2. Send the request that draws the rejection and note its request id
   (the `x-request-id` response header).

3. Capture it:

   ```
   bash scripts/capture-rejection.sh --log /tmp/routectl-debug.log \
     --request-id <id> --dialect anthropic-api --case thinking-display \
     --note "Captured on anthropic-api, <model>, <date>. Tier 1."
   ```

`--dialect` is one of `anthropic-api`, `bedrock`, `openai-compat`,
`openai-responses`, and must match the line's `provider_kind`. The fixture
is `{note, status, lifted_type, body}`; `lifted_type` appears only when
the same request logged a non-empty `upstream_type` (the discriminator
lifted onto the upstream error), and `body` is the logged body verbatim --
a JSON envelope as serde_json re-serialized it. The note is yours to
write: what was captured, on what, when, and its evidence tier; no
request ids, hostnames or account identifiers.

The script refuses, writing nothing, on an unknown dialect, no matching
line, two differing lines for the id, a body carrying a cap, elision or
redaction marker (`[truncated at`, `(json body, N bytes, not excerpted)`, an
HTML page marker, a value that is `<redacted len=N>` or
`{"redacted": true}`), a `scrub-fixture.sh --check` finding on the staged file, or
an existing fixture without `--force`. Exit codes: 0 written, 1 refused,
2 usage or a missing prerequisite. `scripts/capture-rejection.test.sh`
is its self-test (CI runs it).


## Style notes

- ASCII-only in code, comments, and commit messages. No em-dashes,
  curly quotes, emoji, or arrows. `--`, `->`, straight quotes.
- A script under `scripts/` that the docs invoke as a command
  (`scripts/<name>.sh ...`) carries a shebang and the executable bit
  (`git update-index --chmod=+x`); a library that is only sourced, such
  as those under `scripts/drivers/lib/`, does not.
- Keep functions under 50 lines, files under 800.
- Prefer one file per dialect / one row per quirk. The matrix proves
  the wiring; tight files keep edits surgical.
- Don't add backwards-compatibility shims. If a schema changes,
  change it; the live matrix catches regressions.
- Inline `#[cfg(test)] mod tests` for unit tests; `tests/*.rs` for
  integration tests that need the crate's public API or external
  services.
- Extract a sidecar test file (`*_tests.rs` imported from the parent)
  when inline tests exceed ~200 LOC.
- Feature-gate tests that depend on optional features with
  `#[cfg(feature = "X")]` at the module level, not per-function.

## Provider internal convention

Every provider follows the same seam layout:

| Seam | Name | File |
|---|---|---|
| Request entry (trait) | `normalize_request` | `mod.rs` |
| Per-shape request mappers | `translate_*` | `request.rs` |
| Response entry (trait) | `normalize_response` | `mod.rs` |
| Per-shape response mappers | `translate_*` | `response.rs` |
| SSE decoder entry | `parse_event` | `sse.rs` |
| Auth/signing attach | `apply` | `auth.rs` or `signing.rs` |
| Header construction (returns HeaderMap) | `build_headers` | `mod.rs` |

Two naming layers:
- Contract layer (trait + error variants): `normalize_*`
- Structural layer (per-shape canonical<->wire): `translate_*`

Providers with two API surfaces (e.g. Bedrock invoke/converse): each
sub-module exposes the same seam names; the parent `mod.rs` dispatches.
Dialects (e.g. openai_compat DeepSeek/vLLM reasoning quirks) are a
separate `Dialect` strategy trait, not a request/response fork.
