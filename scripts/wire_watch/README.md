# Wire watch

The wire-watch release run drives the installed harnesses on the lanes
`cells.tsv` names (every harness on a depth lane, the two Claude Code
drivers on the front-proxy lane, one driver per client family on a
vendor-set lane), through the hermetic driver runner
(`scripts/capture_driver.sh`), and reports what each cell found. Everything here is stdlib Python; none of
it needs a routectl binary, a network, or a credential to test.

| File | Role |
|---|---|
| `cells.tsv` | The committed denominator: one row per (driver, lane, connection mode) the run owes a result for |
| `models.tsv` | The models each `cells.tsv` lane runs: `lane, nickname, upstream, tier, family, thinking`, tier `primary`, `extra` (at most six per lane) or `listed` (not run), family the vendor's product line (welded to the lane configs by `lane_configs.check_weld`, which `scripts/drivers/config/lane_configs.test.sh`, `matrix.py validate` and every plan and run apply) |
| `model_sources.tsv` | Where each `models.tsv` lane's list came from, one row per lane: `lane, state, as_of, source, window`; state `refreshed` (from a lookup) or `hand` (not; shown NOT REFRESHED), window the support-window rule (`bedrock-lifecycle-active`, `vendor-list`, `codex-client-endpoint`, or `hand-unverified` for every `hand` row). Read only by `lane_configs.read_model_sources`; `matrix.py validate` and the lane config weld refuse a missing, extra, duplicate or malformed row |
| `matrix.py` | Validates `cells.tsv`, expands it into cells, preflights them |
| `held_lanes.tsv` | Lanes held out of a run: each is planned and recorded `NOT_RUN(held)` with its detail, never launched (see Holds) |
| `paid_lanes.tsv`, `paid_lanes.py` | Which lanes bill per token and at what price; the loader and the dollar function (see Paid lanes) |
| `ledger.py` | Cell vocabulary, state machine, atomic `run.json` and the inputs it records |
| `budget.py` | The `--token-budget` flags and paid-lane launch admission: one paid cell in flight per lane, and the budget stop (see Token budgets) |
| `estimate.py` | Renders `run.py --plan`: the recorded inputs (image, harness pins, compiled lines, model sources), cells per lane and, from an earlier `run.json`, each lane's estimated requests, tokens and paid-lane dollars (see Plan) |
| `lane_use.py` | Per lane: cells planned, cells exited with usage, cells that ran without usage, requests and tokens summed, billed tokens, per-cell averages (see Use per lane) |
| `evidence.py` | Reads a cell's `.cell-evidence/` into a typed result or INCOMPLETE |
| `run.py` | Runs the matrix, one capture container per cell, under bounds |
| `cell_process.py` | Stops and reaps one cell's process group and removes its container |
| `compiled_clients.py` | Reads the Claude Code and Codex CLI versions routectl presents, from the identity constants in a routectl source tree (`unknown` with a warning when a constant is not found; two declarations refuse) |
| `harness_pins.py` | Reads the harness versions the capture image builds (claude, codex, pi, hermes, hermes commit) and their `PINS_AS_OF` date from a routectl source tree, from the same Dockerfile ARG defaults and pi lock `scripts/container/build.sh` reads (a missing or malformed pin refuses) |
| `launch_key.py` | Reads one cell's key at launch from the descriptor `matrix.open_key_file` checked |
| `scratch_size.py` | Measures a cell's scratch tree without trusting it: walked by descriptor, never through a link, each inode once, by allocated blocks |
| `seat_horizon.py` | Reads the Claude seat token's expiry on the host (never the token) and the time one seat cell needs, so `run.py` can shorten its deadline or refuse the run |
| `report.py` | Turns a run into a dated report dir: `report.md`, `cells.jsonl` and a byte copy of `run.json` (see Report) |
| `harness_summary.py` | The five harness pins with labels, and per client routectl presents (Claude Code, Codex) the compiled version, the harness version and the gap (`same`, `differs`, `not compared`); the one definition the report header and the plan both render |
| `cells_record.py` | Writes and strictly loads `cells.jsonl`, one record per cell of a run (outcome, reason, driver exit, findings with their source, markers, learned verdicts), kept with a report so a later run can be compared cell by cell (see Cells record) |
| `compare.py` | What changed between a run and a baseline run: models new, gone, tier changed and upstream changed by (lane, nickname), and each harness pin and compiled client version changed, old -> new; a nickname whose upstream changed gets no baseline |
| `left_out.py` | Which planned cells are missing from `run.json` without an `--only` glob leaving them out, and the header lines for a run or a baseline whose `run.json` records neither globs nor file digests |
| `set_apart.py` | Which findings the report shows apart and never counts new: the tool-sort class and an overflow beside detailed rows (see Report) |
| `sources_summary.py` | Per lane: model list state, as_of, source, window, primary, extras, listed count, and "models refreshed: N of M lanes"; the one definition the report's sources table and the plan both render |
| `lane_verdict.py`, `decide_md.py` | The per-lane verdict over the full planned matrix, and its report section |
| `traffic.py`, `traffic_md.py` | What a cell's evidence says about its requests and attempts (the counts that decide nothing, the failed attempts, who answered), and the report text for it (see Report) |
| `wire_dialects.py` | Which wire lanes are untranslated: client and upstream speak the same dialect. A replica of the daemon's rule, checked against the Rust source by the tests |
| `classify.py`, `legs.py`, `refusal.py`, `refusal_rules.tsv`, `mdtext.py` | The report's per-cell outcome, leg coverage, upstream refusal rules, and Markdown escaper |
| `wire_watch.test.sh` | Self-test (`python3 -m unittest` over `tests/`), run in CI |

## The denominator

A cell is one (driver, lane, connection mode, model, case). `matrix.py`
expands every `cells.tsv` row across every case in `scripts/drivers/cases/`
before anything runs, so a cell absent from a report is a row absent from
`cells.tsv`, never a silent omission. Each row is checked against closed
vocabularies and refused, naming its line, when the expected ingress is not
in `scripts/drivers/lib/ingress_kinds.sh`, the lane config does not exist,
the connection mode disagrees with the config's `[mitm]` block, or the
providers column disagrees with the config's credential refs.

Every lane a `cells.tsv` row names has its models in `models.tsv`; a lane
with no primary row there is refused, naming it. Every row runs the lane's
primary model on every case. Each `extra`-tier model runs the sweep set --
plain turn, one tool case, and a thinking case where the model supports
it -- on ONE row per lane provider table (the cells.tsv `sweep` column),
so each candidate is covered once instead of once per harness. Cells carry
tier `primary` or `extra` in `run.json`; a schema 1 run.json spelled
`extra` as `sweep` and had a `lane-default` tier (the lane's `[aliases]
default`, read as `primary`), and both still load there only. A `listed`
model is never expanded. Any lane may have extras; a lane with none runs
only its primary, the model its `[aliases] default` names. A model the
lane's endpoint refused on its provider table's route is kept `listed`
(the `models.tsv` header names each one and why) until a model list or a
capture shows a route that serves it, so the run spends no cell on a
known refusal.

A case with `switch_model` true is the one exception to "every case": it
runs only on the primary rows of a lane whose `[aliases]` define both
`switch-from` and `switch-target`, never in a sweep set, and never for a
driver in `matrix.SWITCH_EXCLUDED_DRIVERS` (`claude-code.sh`, which keeps
one interactive client across turns, and the three hermes drivers, whose
client refuses a resumed session on another model). The conversation
starts on the lane's `switch-from` alias and continues on its
`switch-target` alias: two run-tier models on providers of different
request formats, both named in the lane config. Neither need be the
primary; the cell runs on the lane's primary rows and its id keeps the
primary nickname. The committed switch lanes are `bedrock-mantle` (an
extra-tier Claude model on Messages, then an extra on Chat Completions)
and the two DeepSeek lanes (the primary, then an extra on the other
format).

```
python3 scripts/wire_watch/matrix.py validate
python3 scripts/wire_watch/matrix.py expand --key-dir <dir>   # run.json to stdout
```

## Key files

Each `cells.tsv` row names its own key file (or `-` for an OAuth seat or an
AWS profile) in a key directory given as an argument; no path to it is
committed. Preflight
only `stat`s and opens the file -- it never reads the key -- and marks the
row's cells `NOT_RUN(credential)` when the file is missing, unreadable,
empty, not a regular file, or has any group/other permission bit
(`chmod 600` it). A missing or non-executable driver is `NOT_RUN(driver)`.

## Paid lanes

`paid_lanes.tsv` marks a lane paid and prices it: one row per paid lane,
keyed by a lane `cells.tsv` names, with its `admission` (`required` or
`opt-in`, see Token budgets), US dollars per million input, output and
cache-read tokens, the `source` the prices were read from, and the `as_of`
date (`YYYY-MM-DD`) they were read. A lane with no row is free. The
committed table holds the two direct DeepSeek lanes, `openai-compat.deepseek`
and `anthropic-api.deepseek`, both `required`. Each runs two models at
different prices, so its row carries the costlier model's peak rate and the
dollar figure is an upper bound. It also holds `openai-compat.opencode` as
`opt-in`, priced at its primary's pay-as-you-go rate (its extras cost no
more): opencode's free models refuse clients other than opencode, so a
default run reads every opencode cell `NOT_RUN(token-budget)` with detail
`not-opted-in`, and a `--token-budget` for the lane runs it. The paid
OpenRouter lane, `openai-compat.openrouter-paid`, is `opt-in` the same way.
It runs one model, priced at the highest rate any OpenRouter host lists for
it, since OpenRouter may route a request to any of them.

OpenRouter's free lane, `openai-compat.openrouter`, is not in the table, so
the lane weld refuses any model on it whose OpenRouter id is not a
non-empty id followed by `:free`. On a lane outside the table the weld also
refuses a provider whose `base_url` host it cannot read plainly (a TOML
escape, a literal string, a character outside letters, digits, `.` and
`-`), rather than taking it for a host other than OpenRouter. Both
OpenRouter lanes read the `openrouter-api-key` key file; with
none in the key directory their cells read `NOT_RUN(credential)` with
detail `missing`.

The Gemini lane, `gemini-cloud-code`, runs every driver on routectl's
Cloud Code format with one hand-picked model (NOT REFRESHED). routectl
accepts only a managed `oauth://antigravity` login for that format, so the
lane has no key file: `matrix.py` reads that credential as the `gemini`
provider, and a `gemini` row with a key file is refused. The lane is held
in `held_lanes.tsv`, so every one of its cells reads `NOT_RUN(held)` with
detail `account-on-hold` and none is launched.

NVIDIA NIM (`openai-compat.nim`) is free and its rows are the last rows of
`cells.tsv`, so its cells start after every other free lane's cells have
started. A paid lane is not a barrier: NIM cells may start while a paid
lane's one-at-a-time chain is still waiting.

`paid_lanes.load` refuses the table, naming each bad line, when a row names
a lane `cells.tsv` does not, repeats a lane, has an `admission` other than
`required` or `opt-in`, has a price that is not a
plain non-negative decimal (negative, `nan`, `inf`, an exponent) or `-`,
has an empty `source` or an `as_of` that is not a calendar date, or when
the header or a column count is wrong.

`paid_lanes.dollars(input_tokens, output_tokens, cache_read_billed, row)` is
the sum of tokens times price over one million across those three
dimensions. Reasoning tokens are not priced on their own: they are already
inside the output count. A price written `-` means the source names none;
a cell that used that dimension has no dollar figure (`None`), never `$0`.

## Use per lane

`lane_use.use_by_lane(ledger)` returns, for every lane the ledger plans,
the cells planned, the cells that exited with usage, the cells that ran
without usage (counted apart, never as zero use: a cell that exited but
whose usage snapshot could not be read, or one that started and then timed
out, reached its size cap or was interrupted; a cell that never started is
in neither count), and the request and token counts of the cells with
usage, summed. `lane_use.lane_use(ledger, lane)` returns one lane. This is
the only place the rig sums request or token counts.

`requests` is `None` when it is unknown: every lane of a schema 1
`run.json`, which did not record it. It is never read as zero. Billed
tokens are input + output + cache-read; reasoning is never added, since it
is already inside the output count. `per_cell(field)` is the exact
average (a `Fraction`) over the cells with usage, and `None` when no cell
has usage or the sum is unknown.

## Cell states

`run.json` records each cell's run state: `PENDING -> RUNNING ->
EXITED(rc) | TIMEOUT | CAP_REACHED(reason) | INTERRUPTED`, or `NOT_RUN(reason)`
from either non-terminal state; any other move raises. The report's final
vocabulary is `PASS | FINDING | NOT_RUN(reason) | FAILED | TIMEOUT |
CAP_REACHED | INTERRUPTED | INCOMPLETE`; `NOT_RUN` is never `PASS`, and an
exited cell's outcome comes from its evidence. `run.json` is replaced
atomically (temp file, fsync, rename), and its bytes depend only on its
content, so the same inputs give the same file.

`run.json` is schema `routectl-wire-watch-run/3`. Beside `inputs`, `cells`
and `run_stop` it carries:

| Field | Meaning |
|---|---|
| `identity` | `{commit, binary_sha256, seat_label}`: the commit under test (40 lowercase hex), the sha256 of the binary its cells ran (64 lowercase hex), and the named login seat (`[A-Za-z0-9._-]+`) or `null` for the default seat. The whole object is `null` when nothing recorded which binary ran, as in `matrix.py expand` output. |
| `token_budgets` | `{lane: tokens}`, a positive token count per lane; `{}` when none |
| `cell_timeout_s` | the seconds one cell may run before it is stopped (`run.py --cell-timeout`, default 600), a positive number written as an integer when whole; `null` only in `matrix.py expand` output, which runs nothing |

`inputs` records what the cells were expanded from and run with, so two
kept runs can be compared: tables as content, files by digest only:

| Field | Meaning |
|---|---|
| `cells_sha256`, `models_sha256` | sha256 of `cells.tsv` and `models.tsv` as expanded |
| `cases` | the case ids, in order |
| `harness` | `{claude, codex, pi, hermes, hermes_commit, as_of}`: the harness versions the capture image builds and the date they were last refreshed, as `harness_pins.py` reads them |
| `compiled_clients` | `{claude, codex}`: the Claude Code and Codex CLI versions routectl presents, as `compiled_clients.py` reads them (`unknown` when a constant is not found) |
| `models` | every `models.tsv` row in file order, `listed` rows included, as `{lane, nickname, upstream, tier, family, thinking}` |
| `model_sources` | every `model_sources.tsv` row in file order, as `{lane, state, as_of, source, window}`; exactly one per `models` lane |
| `image` | the capture image tag the cells ran (`run.py --image`, default `routectl-capture:default`); `null` only in `matrix.py expand` output, which runs nothing |
| `only` | the `--only` globs in the order given; `[]` when the run planned the whole matrix |
| `case_files` | `{file name: sha256}` of every case file a planned cell names, for example `plain-turn-01.json` |
| `lane_configs` | `{file name: sha256}` of the config file of every lane a planned cell runs on; a variant lane has its own, for example `anthropic-api.front-proxy.toml` |

The digests are taken when the run is planned, with `cells_sha256` and
`models_sha256`, never when the report is made. They cover the cells kept
by `--only`, a held or otherwise `NOT_RUN` cell included. A file edited
while the run is going is not noticed.

A list is kept rather than a lane-keyed object for `model_sources` so it
has the same shape as `models` and as the file: one object per row, in
file order. Every field is required and checked on load (an unknown or
missing key, a wrong type, an empty version, a source lane without
models rows), and the ledger refuses to write a file without
them.

`NOT_RUN` reasons are `driver`, `credential`, `ingress`, `model-access`,
`token-budget` and `held`. The ledger writes only schema 3. It still loads a schema 2
`run.json`, whose `inputs` have no `only`, `case_files` or `lane_configs`:
all three load as `None`, which means not known, never as empty. It also
loads a schema 1
`run.json` (no `token-budget` or `held` reason, no `identity`, no `token_budgets`, no `requests`, and `inputs`
holding only the digests and cases): such a ledger reports version 1, no
identity, no budgets, every request count unknown and no recorded harness,
compiled clients, models, sources, image, globs or file digests. Neither
can be written back, and a key of a later schema is refused in both.

## Evidence

`evidence.py` reads the `.cell-evidence/` directory the driver runner
writes (layout: `docs/DEVELOPMENT.md` "Per-cell evidence"), taking the
layout marker and artifact names from the writer itself. A missing
artifact, a truncated or unparseable file, an unknown layout marker, or a
snapshot at an unknown `schema_version` is INCOMPLETE with a distinct
reason -- never an empty, clean-looking result.

## Running

```
python3 scripts/wire_watch/run.py --report-dir <dir> \
    --commit <40 hex> --binary-sha256 <64 hex> [--seat-label <label>] [--key-dir <dir>] \
    [--image <tag>] [--concurrency 2] [--cell-timeout <s>] [--deadline <s>] \
    [--cell-cap-bytes <n>] [--run-cap-bytes <n>] [--seat <file>] [--only <glob>]... \
    [--paid-lanes <file>] [--token-budget <lane>=<tokens>]... [--hold <lane>=<token>]... \
    [--aws-profile <name> --aws-config <file> --aws-credential-file <file>]
```

`--commit` (the commit under test, 40 lowercase hex digits) and
`--binary-sha256` (the `sha256sum` of the routectl binary built from it, 64
lowercase hex digits) are required. Before `run.json` is written and before
any cell starts, `run.py` resolves the binary as `run_capture.sh` does
(`ROUTECTL_BIN`, else `<repo>/target/release/routectl`), opens it once and
copies it through that one descriptor to `<report-dir>/routectl.bin` (mode
0500, at most 256 MiB) while hashing the bytes it copies. A hash other than
`--binary-sha256`, or a binary that is missing, not a regular file or over
the cap, exits 5 and leaves no `run.json`, no `cells/` and no
`routectl.bin`. Every cell mounts that snapshot, so rebuilding the source
binary during a run does not change what a later cell tests; the snapshot
goes when the run dir is pruned. `--seat-label <label>`
(`[A-Za-z0-9._-]+`) makes every cell read the Claude login seat
`anthropic#<label>` instead of the default one. `run.json`'s `identity`
records the commit, the hash and the label (`null` without one).

## Token budgets

A paid lane (a row in `paid_lanes.tsv`; `--paid-lanes <file>` reads another
table) never runs without a budget for this run:
`--token-budget <lane>=<tokens>`, repeatable, one per lane, `<tokens>` a
positive integer of billed tokens (input + output + cache read, as
`lane_use` counts them). The run exits 2 before `run.json` when a
`required` paid lane it plans has no budget, a budget names a lane that is
not paid, a flag is not `<lane>=<positive integer>`, a lane is given twice,
or the table is refused. A paid lane that `--only` leaves out, or that is
held (see Holds), needs no budget; a budget given for a held paid lane is
still accepted.

An `opt-in` paid lane without a budget does not refuse the run: every cell
of it is `NOT_RUN(token-budget)` with detail `not-opted-in`, it stays in
the plan and in `run.json`, and none of its cells launches. A budget is the
opt-in: with one, the lane runs like a `required` lane under the rules
below.
`run.json`'s `token_budgets` records the budgets with `identity`, before
the first cell.

A paid lane runs one cell at a time: its next cell waits while one is in
flight, and free lanes keep `--concurrency`. Right before a paid cell
launches, `run.py` reads the lane's billed use so far from `lane_use`. At
or over the budget, that cell and every unstarted cell of the lane are
`NOT_RUN(token-budget)` with detail `budget-reached`. When a cell of the
lane started and ended with no usage record (it exited without one, timed
out, reached its size cap or was interrupted), the lane's use is unknown,
never zero, and they are stopped the same way with detail
`lane-use-unknown`. The budget
stops launches; it is not a ceiling: a lane spends at most its budget plus
the one cell that crossed it.

## Holds

A held lane stays in the plan and in `run.json`, but none of its cells
launches: every cell of the lane is `NOT_RUN(held)` with the hold's detail
token. A lane is held by a row in the committed `held_lanes.tsv` or, for
one run, by `run.py --hold <lane>=<token>` (repeatable, one per lane).

`held_lanes.tsv` is tab-separated with `#` comments and the header
`lane, detail, note`: `lane` is a `cells.tsv` lane, at most one row each;
`detail` is the `NOT_RUN` detail, lowercase letters and digits in
`-`-separated words, at most 64 characters (`account-on-hold`); `note` says
why, one nonempty line. A row naming a lane `cells.tsv` does not name, a
repeated lane, a detail that is not such a token, an empty note, or a bad
header or column count refuses the run (exit 2) naming each bad line, and
`matrix.py expand` refuses it too. The committed table holds one lane,
`gemini-cloud-code`, with detail `account-on-hold`.

`--hold <lane>=<token>` takes the same detail token. A malformed flag, a
lane given twice, or a lane `cells.tsv` does not name exits 2 before
`run.json`. A `--hold` on a lane `held_lanes.tsv` already holds leaves the
committed detail as it is: no flag changes or lifts a committed hold. The
release runbook's use is `--hold <lane>=smoke-failed` for a lane whose
smoke cell failed.

After `--only`, the cells that will not launch are marked in this order,
each step over the cells the earlier ones left `PENDING`:

1. holds: every cell of a held lane is `NOT_RUN(held)`;
2. the token-budget refusal, over the lanes that still have a cell to
   launch, so a held paid lane needs no `--token-budget`;
3. every cell of an `opt-in` paid lane without a budget is
   `NOT_RUN(token-budget)`, detail `not-opted-in`;
4. preflight: a missing driver (`NOT_RUN(driver)`), then a key file that
   fails its checks (`NOT_RUN(credential)`);
5. without the AWS profile inputs, the Bedrock cells
   (`NOT_RUN(credential)`, detail `no-aws-profile`).

So a held lane reads `held` whatever its admission, key, driver or AWS
inputs, a not-opted-in lane reads `not-opted-in` whatever its key, driver
or AWS inputs, and the driver and key file of neither are looked at. Held cells are recorded, so a
run that holds a lane is not partial (its cell ids are the planned
matrix) and stays usable as a baseline. In the report a held cell shows as
`NOT_RUN(held)` with its detail, never covers its row, and a lane whose
every cell is held reads `not-tested`.

## Plan

```
python3 scripts/wire_watch/run.py --plan [--estimate-from <earlier run.json>] \
    --commit <40 hex> --binary-sha256 <64 hex> [the run's other flags]
```

`--plan` shows what a run with the same flags would do, before any cell
starts. `--report-dir` is optional with it (a run still requires it). It
builds the run exactly as a run would (`--only`, then the steps in Holds:
holds, the token-budget refusal, preflight and the AWS profile check, each
refusal exiting 2 as a run does) and
hashes the binary (`ROUTECTL_BIN`, else `target/release/routectl`)
without copying it: a hash other than `--binary-sha256` exits 5 and prints
no plan. It then prints, on stdout, what the run would record and the
report would show, as plain text: the image, the harness pins with their
as_of, one "routectl presents <client> X / harness Y (same|differs|not
compared)" line each for Claude Code and Codex (`harness_summary.py`),
"models refreshed: N of M lanes" and one `sources <lane>:` row per lane
with its state (`NOT REFRESHED` on a lane that is not refreshed), as_of,
source, window, primary, extras and listed count (`sources_summary.py`).
After those, the cell totals, the line `Cell time limit: <s> s` (the
`--cell-timeout` the run would record as `cell_timeout_s`), then each
lane's cells planned and cells to launch (those
the steps above did not already mark `NOT_RUN`; a held or not-opted-in
lane shows 0 to launch). Under each lane, one line per reason and detail
counts the cells those steps marked `NOT_RUN`, as
`not run: N <reason> (<detail>)` (for example `not run: 8 credential
(missing)`, `not run: 8 held (account-on-hold)` or `not run: 8
token-budget (not-opted-in)`), reasons in the order driver, credential,
ingress, model-access, token-budget, held and details sorted within a
reason; a lane with every cell to launch prints none. It exits 0. It
creates nothing: no report dir, no `run.lock`, no `run.json`, no
`routectl.bin`, and no cell starts.

`--estimate-from <run.json>` (schema 1, 2 or 3, only with `--plan`) adds an
estimate line per lane: that run's per-cell average (from `lane_use`, over
its cells that exited with usage) times the cells this plan holds for the
lane, rounded half up, for requests, input, output, reasoning and cache
read; billed is the estimated input + output + cache read. Every planned
cell counts, so the estimate errs high. Requests read `unknown`, never 0,
from a schema 1 run, which did not record them. A lane on which that run
has no cell with usage prints `no estimate`. A paid lane also shows its
admission (`required` or `opt-in`), its `--token-budget` and, with an
estimate, its estimated dollars (`paid_lanes.dollars` over the estimated
billed tokens; `unavailable` when a used dimension has no price), and a `WARNING` line when the estimated
billed tokens exceed the budget. A free lane shows no budget and no dollar
figure. An `--estimate-from` file that cannot be read or is refused by the
ledger exits 2 with no plan.

## AWS profile (Bedrock and Mantle lanes)

The `bedrock-invoke`, `bedrock-converse` and `bedrock-mantle` lanes sign
with an AWS shared-config profile, not a forwarded key. Their committed
configs name the placeholder profile `routectl-cell`; the operator's own
profile name and files are run inputs, never committed:

```
python3 scripts/wire_watch/run.py --report-dir <dir> ... \
    --aws-profile <name> --aws-config <path to the AWS config file> \
    --aws-credential-file <path to the file the profile's credential_process reads>
```

All three or none (a partial set exits 2). Without them every cell whose
providers include `bedrock` is `NOT_RUN(credential)`, detail
`no-aws-profile`, and is never launched. With them, `run_capture.sh` gets
the three for those cells only and, per cell:

- parses the whole config with a strict parser
  (`scripts/container/aws_profile.py`) and emits only the named profile's
  allowlisted keys. Any parse problem anywhere in the file refuses the
  cell. It refuses a missing,
  repeated or whitespace-ambiguous profile header, a bare section of the
  same name, repeated keys, keys other than `credential_process`, `region`
  and `output` (`role_arn`, `source_profile`, `sso_*` and the rest change
  what the profile means), and any credential_process other than
  `/bin/cat <absolute path>`; that path must be the same file
  `--aws-credential-file` names, a regular file owned by you with no group
  or other bits (`chmod 600`). The credential file is never opened on the
  host. Every refusal is the runner's exit 20 (`NOT_RUN(credential)`), and
  its message names the profile and the problem only;
- writes `[profile routectl-cell]` with `credential_process = /bin/cat
  /etc/routectl-aws/credential` (and the profile's `region`, if set) to a
  0700 directory beside the cell's scratch, `cells/<id>.aws.<random>/`,
  removed when the cell's runner exits; it holds no secret;
- mounts that file and the credential file read-only at
  `/etc/routectl-aws/config` and `/etc/routectl-aws/credential`. No other
  file from the operator's AWS directory, no other profile and no
  shared-credentials file crosses;
- sets `AWS_CONFIG_FILE=/etc/routectl-aws/config` and
  `AWS_SHARED_CREDENTIALS_FILE=/dev/null` for the in-cell daemon only. The
  driven client's environment carries no `AWS_*` name
  (`capture_driver.sh` strips every one).

The daemon resolves the profile when it builds its providers, so a profile
it cannot resolve (an unreadable or malformed credential file) keeps it from
becoming healthy: the cell exits 3, never a silent fallback. A key-expiry
check (`--key-dir`, below) has nothing to read on these lanes; an expired
credential reaches the report as the upstream's own refusal.

Accepted limits: the credential file is readable inside the cell by the
client's uid, the same residual as a forwarded key in `/proc/<pid>/environ`
(see `capture_driver.sh` "Drive"). The mount is of one file, so a refresh
that replaces the file by rename reaches the next cell, not a running one.

`run.py` takes a lock on `<report-dir>/run.lock` for the whole run (a
second run on the same dir exits 3 and touches nothing), refuses a report
dir that already holds a run or a `routectl.bin` (a paid cell is never
re-run), expands the matrix, checks and snapshots the binary, and writes
`run.json` before the first cell starts. The key
directory defaults to `$XDG_CONFIG_HOME/routectl-wire-watch` (`~/.config`
when `XDG_CONFIG_HOME` is unset). `--only` keeps the cells whose id
matches a glob, e.g. `--only 'codex.openai-responses.*'`. The globs are
recorded in `inputs.only`; an empty one exits 2.

Each cell runs `scripts/container/run_capture.sh` with its own scratch
directory, `<report-dir>/cells/<cell-id>/` (mode 0700; its
`.cell-evidence/` is what the report reads; the runner's own stdout and
stderr go to `<report-dir>/cells/<cell-id>.runner.log`, mode 0600, beside
the scratch rather than in it, and never to the terminal), a container named
`routectl-cell-<run-id>-<n>`, and the driver command
`env ROUTECTL_DRIVER_REQUEST_MODEL=<model> /workspace/scripts/drivers/<driver>`.
A landed fixture sits at
`cells/<cell-id>/<lane>/<case_id>__<driver>__<config_variant>/`. Each cell
also gets its own wall-clock bound: `run_capture.sh --max-seconds` set to
`ceil(--cell-timeout + --kill-grace + 180)`, enforced by `timeout` as the
container's PID 1, so the cell ends even if `run.py` is killed, while
`run.py`'s own `--cell-timeout` stop always fires first.
A cell with a key file has the key re-checked and read at launch and
exported to that one child as `ROUTECTL_DRIVER_<PROVIDER>_API_KEY`; the
child's environment is otherwise an allowlist (PATH, HOME, XDG and docker
client settings), so no other credential reaches it. Every child also gets
`ROUTECTL_BIN=<report-dir>/routectl.bin` (the caller's own `ROUTECTL_BIN`
never reaches a cell) and, only when `--seat-label` is given,
`ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL=<label>`. The key
is never put on a command line or in `run.py`'s own log output.

`cells/<cell-id>.runner.log` is untrusted container output and may contain
the cell's key: it is created 0600, must not be shared, and must not be
printed to a terminal (it can carry terminal escape sequences).

Bounds:

| Bound | Effect |
|---|---|
| `--concurrency` | at most this many cells run at once |
| `--cell-timeout` (default 600 s) | SIGTERM to the cell's process group, a grace period (`--kill-grace`, default 120 s), SIGKILL, `docker rm -f <name>`, then a bounded reap -> `TIMEOUT` |
| `--deadline` | no cell starts after it; the rest are `CAP_REACHED(deadline)`. With a Claude seat cell pending, it is shortened, before any cell, to what the seat token's expiry can cover (one `deadline-shortened` log line names the new value); a token that cannot cover one seat cell exits 6 (see `run.py`, The seat token) |
| `--cell-cap-bytes` | a cell whose scratch tree plus `cells/<cell-id>.runner.log` grows past it, or whose tree has more than 20000 entries, is stopped the same way -> `CAP_REACHED(size)` |
| `--run-cap-bytes` | once every cell's scratch tree plus `runner.log` together reach it (measured afresh before every launch), no cell starts; the rest are `CAP_REACHED(run-size)` |

A stopped cell (time limit, size cap or signal) uses the grace to leave its
evidence: its runner ends the client, takes the daemon's snapshots, stops
the daemon, writes `.cell-evidence/` and keeps the end of the daemon's trace as
`cells/<cell-id>/.cell-evidence/stopped_trace.log`. Its own bounds add up to
117 s at most, normally a few seconds, and the cell ends as soon as it is done;
after the grace, `docker rm -f` (30 s bound) and the reap (5 s) follow, so a stop
takes at most 155 s. Other cells go on meanwhile, and a signal asks every running
cell at once. The kept trace is owner-only, at most 16 MiB, counts toward
`--run-cap-bytes` and not toward `--cell-cap-bytes`, and never reaches a
published report. It holds the bodies of the test prompts and replies; it is
dropped, with one line that says so, when it holds a credential the cell held
(`docs/DEVELOPMENT.md` "Per-cell evidence"). It goes when the run dir goes.

Sizes are polled every `--size-poll-seconds`, not enforced per write, so a
cell can overshoot either cap by about its write rate times --size-poll-seconds.

The runner's exit code becomes the cell's state: 9 (the daemon outlived
SIGKILL) is always `EXITED(9)`; a stop made by `run.py` is `TIMEOUT`,
`CAP_REACHED(size)` or `INTERRUPTED`; 20 (a credential refused by name) is
`NOT_RUN(credential)`; 21 (the seat token expires too soon for the cell)
is `CAP_REACHED(seat-expiry)`, which makes the run and its report
INCOMPLETE; 129 / 130 / 143 are `INTERRUPTED`; anything else is
`EXITED(rc)` as is. A cell that ended any way but a clean exit (0 or 2-21)
also has its container removed with `docker rm -f`, so a runner killed from
outside leaves no container behind; `rm -f` also removes a container that
was created but never started, which still holds the key in its
environment. However the run ends (normally, on a signal, or on an
exception), one sweep removes any container named `routectl-cell-<run-id>-*`
that is still present (by full id), lists again to confirm, and records
`leftover-containers` as `run_stop`; when docker cannot answer, a removal
fails, or a container is still listed afterwards, it records `sweep-failed`.
The run is then INCOMPLETE. A
signal received at any point, during the sweep included, gives that
signal's exit code. A
leader that cannot be reaped is logged and left; its cell is
`INTERRUPTED` with detail `unreaped`. An `EXITED(5)` cell whose traced ingress tokens lack
its expected ingress marks the unstarted cells of the same (driver, lane,
connection mode) `NOT_RUN(ingress)`. An exited cell's `tokens` in run.json
are its usage snapshot's input, output, reasoning and billed cache-read
counts and its `requests` count, or null when its evidence is incomplete. Nothing is retried.

SIGHUP, SIGINT, SIGQUIT, SIGUSR1, SIGUSR2, SIGALRM or SIGTERM stops every
running cell the same way, marks it and every unstarted cell
`INTERRUPTED` (an unstarted one with detail `unstarted`), sweeps, leaves `run.json` valid, and exits 128 + the signal
number (e.g. 129 / 130 / 131 / 143).
Otherwise the exit is 0 only when every cell is terminal and none was
stopped by a bound (a cell with detail `run-size` marks a run that
crossed the aggregate cap with nothing left unstarted); 1 when the run finished with a bound-stopped cell; 2
usage (a missing or malformed `--commit`, `--binary-sha256` or
`--seat-label`, and a refused `--token-budget` or paid-lanes table,
included); 3 another run holds the lock; 4 a refused report
dir; 5 a refused binary (its sha256 is not `--binary-sha256`, or it cannot
be snapshot), before `run.json` and before any cell; 6 the Claude seat
token cannot outlast even one seat cell, before `run.json` and before any
cell.

`run.json` carries a top-level `run_stop`: `null`, or the first reason the
run as a whole is INCOMPLETE whatever its cells say. Later reasons are
logged, not recorded.

| `run_stop` | Meaning |
|---|---|
| `run-size` | the cells' scratch trees and runner logs together reached `--run-cap-bytes` |
| `leftover-containers` | the end-of-run sweep found (and removed) a container of this run |
| `sweep-failed` | the end-of-run sweep could not ask docker, could not read its answer, failed to remove a container, or still saw one after removing |

## Report

```
python3 scripts/wire_watch/report.py --report-dir <dir> [--key-dir <dir>] [--root <repo>] [--baseline <kept report dir>]
```

`--root` names the checkout whose `cells.tsv` and `models.tsv` the run was expanded
from; it defaults to the checkout holding the script.

`--baseline` names the kept report dir this run is compared with (see
Baseline); it is never looked up. It is loaded and checked against the
run before anything is classified or staged. A refused baseline logs
`event=baseline-refused reason=<token>`, exits 2 and publishes nothing:
re-run with a right baseline or none. Without `--baseline` the header
reads `Baseline: none (every finding not set apart is new)`; with one it reads
`Baseline: report-<stamp> (commit <c>)`, never a path. Under a baseline
whose `cells.jsonl` has an earlier schema the header also says what that
schema could not record. When the `run.json` of the run or of the baseline
is schema 2, which records neither the `--only` globs nor file digests, one
header line per such side says that the report cannot tell a missing test
from one left out on purpose, or see an edited prompt or config. That alone
never makes a run INCOMPLETE.

`report.md` leads with `## Changes`: newly broken cells (a finding key
the baseline cell lacks, or covered in the baseline and now `FAILED`,
`TIMEOUT`, `CAP_REACHED`, `INTERRUPTED`, `INCOMPLETE` or a `FINDING` that
does not cover its row, even when the finding itself is standing), newly
fixed cells (a baseline `FINDING` or `FAILED` now `PASS`), cells new and gone,
the covered cells now `NOT_RUN`, each with its reason, and their count (and
how many it leaves out because the baseline's coverage of them is not
known), the failing cells the baseline did not cover, models new, gone and
changed, harness and compiled-client versions changed, and the case files
and lane configs edited. A failing cell is one that ran now, does not cover
its row and is not already under newly broken: the baseline did not cover it
either, did not hold it, or ran another model under its nickname, so no
coverage was lost. A file is edited when both runs recorded it
with another digest; a run records only the files its own cells use, so a
name only one run has is not listed. When either run recorded no digests
the two lists read `not known`. A harness pin change
never splits a cell; a model whose upstream changed under the same
nickname is a different model, and its cells have no baseline. Cells are
matched by cell id, and findings by (cell id, wire lane, leg, path class,
path with array indexes as `N`, and for a rejection its source), plus the
row-less FINDING markers and the learned verdicts (capability, value and
verdict), so a finding standing in one cell never hides the same finding
new in another. A rejection at the same place with another source, or
another value or verdict for the same capability, is therefore new, and its
row names what the baseline held. `## New findings` then has one row per new finding, with the
cell, lane, harness and version, model, case, outcome, the finding, its
source, what the client saw and how it stands against the baseline. A
cell that lost coverage has its own row, whose source is `harness failed`
only for `FAILED(driver)` and `FAILED(ingress)`. A `FINDING` whose session
did not complete reads `session did not complete`: the exit alone does not
say whether the harness, routectl or the upstream caused it. With exit 0,
a `FINDING` that does not cover takes the first source that applies: `the
reply was cut off or never arrived` (a `network-error` request), `a wire
check had no whole reply to compare` (a check that ended `incomplete`), `a
wire check stopped at its size limit` (`budget`), `no request of the session
was answered` (`no-request-answered`). Any other request error
reads `a request failed at the client (<class>)`, and the marker
`request-not-sent` reads `a request was not sent to a provider`. Each
newly broken cell and each of its rows carries one label, and the rows of
one cell can carry different ones:

- `regression`: the baseline covered the cell and did not record this
  finding, or covered it where this run did not. It does not show that
  the finding was absent: a baseline that recorded only an overflow count
  has no paths to compare with. A changed cause is a `regression` too,
  whichever run covered the cell and whatever the baseline's schema: the
  baseline recorded the same place or capability with another cause, and
  the row names it.
- `first coverage`: the baseline did not cover the cell, or did not hold
  it, and this run covers it.
- `not covered in the baseline or now`: neither.
- `baseline completion not known`: the baseline cell is a `FINDING` with
  driver exit 0 in a `routectl-wire-watch-cells/1` record, which does not
  say whether a wire check ended `incomplete`. The baseline neither covered
  the cell nor failed to, so a new finding takes this label unless its
  cause changed or the baseline could not record it, and a cell not
  covered now is listed as `not covered now`, never as lost coverage. The
  report header says when the baseline is such a record.
- `the baseline could not record this`: the schema of the baseline's record
  has no place for this finding (see Cells record), so it may have been
  there unseen, whatever the baseline's coverage of the cell. A cell that
  only such markers keep from covering is listed as `not covered now`,
  never as lost coverage.
- `no baseline to compare with`: no `--baseline`, or a model whose
  upstream changed.

`## Standing findings` (findings the same
baseline cell held) sits below the verdict tables, never mixed in. No
block or pass is computed: whether a new finding matters is the
operator's call.

`## Findings set apart` follows the standing findings. A set-apart
finding stays in its cell's record and outcome (the cell is still a
`FINDING`), but it is never a comparison key, so it never makes a cell
newly broken or adds a new finding to a lane verdict; a cell whose every
other key is standing, or that has no other key, reads as carrying no new
key. Two classes (`set_apart.py`):

- `tool sort`: on a lane whose config presents the Claude Code identity
  (the `oauth://anthropic` login on `api.anthropic.com`, `cloak_mode` not
  `never`) with `[cache] normalize_tools` on (`matrix.tool_sort_lanes`),
  the egress renames a non-Claude-Code client's tools and sorts the
  array; the daemon's comparer pairs array entries only when they are
  equal, so it compares different tools by index. The class is a
  `missing`, `added` or `changed` loss on the request leg of an
  `<ingress>->anthropic-api` wire lane, at a path inside one tool
  (`/tools/<i>/...`), in a cell on such a lane whose driver is not a
  Claude Code driver. One row per cell gives the count. A real change
  inside a tool on such a cell is shown here too: the evidence cannot
  tell it apart (the landed fixture holds one request, the rows cover
  every turn, and a refused capture lands none).
- `overflow beside detailed rows`: an overflow finding (leg `unknown`,
  no path) whose (wire lane, path_class) also has a retained row in the
  same cell, shown with the cell's `<retained> of <counted> losses
  detailed` detail. Its losses are real; their paths are gone. An
  overflow on a class with no retained row stays a new finding. A cell
  that starts overflowing on a class it already reports does not read
  newly broken on the overflow alone.

`## Findings kept from stopped or refused sessions` comes next. A cell
that started and then timed out, was interrupted or hit a size cap, one an
upstream refusal decided, and a `FAILED(ingress)` one keep the findings,
markers and learned verdicts their evidence holds, one row each with the cell's outcome. When a
stopped cell's evidence cannot be read the row says so and why, so the
section never implies there was nothing. These findings change no outcome,
reason or run status, and never reach `cells.jsonl`, a comparison, a
new-finding count or coverage. Tool-sort and overflow rows are not separated
in this section, so a row there can be known noise. `INCOMPLETE` cells are
not part of it.

`## Failed attempts` has one row per cell whose `upstream_errors.jsonl` holds
an upstream answer with an error status, a stopped cell with readable
evidence included: the statuses with the kind of provider that failed and how
often, whether every request of the cell was answered, which provider and
model answered, and the cell's field repairs. It changes no result. When a
request ended in an error, was cancelled, lost its client or was never sent to a
provider, the row says that
the evidence does not link a failed attempt to its request, so no attempt is
called recovered. The evidence does not hold the name of the provider that
failed or what routectl did next (a retry, another target, a repair), so the
section names neither. A failure without an HTTP status leaves no row, and a
token-count request can leave one although it is not among the counted
requests; the section says both.

`## Refused replies` has one row per cell and reason for the provider replies
routectl could not accept, a stopped cell and one with other evidence missing
included: the member at fault and what is wrong with it, as the daemon logged
it, and how many replies. A refusal is there whether or not another target then
answered the request, and changes no result: such a cell is `PASS` when all else
is clean, and a refusal that reached the client still shows as the request error
it was. Reasons past the writer's 16 rows are one row, `further reasons, not
listed`. A cell whose evidence does not say, such as one of a run made before
the writer recorded refusals, is not listed.

`## Counts shown only` has one row per count of `usage.json` `totals` and
`observation` that decides nothing and is not a token column, always all of
them in the same order: its total, how many cells have it above zero and the
lanes of those cells. `traffic.py` holds the list, and the tests check it
against the daemon's structs, so a new field fails there until it is placed.
The section names the cells it leaves out because they were stopped or have
no readable evidence, and counts those that did not run. `missing_terminals`
counts every attempt, so it can include one that a fallback recovered. A
count or a `groups` row that is missing, malformed or does not add up to the
totals makes the cell `INCOMPLETE(snapshot-shape)`.

`report.py` reads the run `run.py` left in `<dir>` (`run.json` and
`cells/<cell-id>/`) and publishes `<dir>/report-<UTC stamp>/` with
exactly three files: `report.md`, `cells.jsonl` (see Cells record) and
`run.json`, the bytes of `<dir>/run.json` as read. Those bytes are read
once: the ledger is parsed from them, they are staged as the copy, and the
`cells.jsonl` header's `run_json_sha256` is taken over them, so the copy
always matches its record. The header's `complete` is the report's own
status, and `partial` is true when the ledger's cell ids are not exactly
the cells the matrix plans (an `--only` run), or the matrix cannot be
expanded. A `run.json` that cannot be read, holds a non-ASCII byte (the
ledger writes only ASCII), or is not rendered (malformed, or refused as
below) publishes `report.md` alone, INCOMPLETE with the reason, so a
kept `cells.jsonl` always sits beside a `run.json` that loads. It exits 0 when the run is COMPLETE, 1
when the report says INCOMPLETE, 2 on a usage error or a driver with no
harness family (below; nothing is published) and 3 when nothing could be
published. A non-null `run_stop` in `run.json` makes the run INCOMPLETE
and is named in the header. `cells/<cell-id>.runner.log` is never opened.

Only a schema 2 or 3 `run.json` with an `identity`, an `image` and a
`cell_timeout_s` is rendered. A schema 1 file, or one whose `identity`,
`inputs.image` or `cell_timeout_s` is null (as `matrix.py expand` writes),
publishes INCOMPLETE with the reason. The header shows the run's commit,
binary sha256 and seat label (`default` when the label is null), the cell
time limit (`Cell time limit: <s> s`), the image, the five harness pins with their
as_of, and one line per client, "routectl presents Claude Code X /
harness Y" and the same for Codex, marked `(same)`, `(differs)` or, when
the compiled value is `unknown`, `(not compared)`. The gap is shown only:
it never changes an outcome or the status.

A "Model sources" table follows: one row per `inputs.model_sources` lane
with its state, as_of, source, window, primary, extras and listed count;
a lane whose state is not `refreshed` reads `NOT REFRESHED`, and the line
"models refreshed: N of M lanes" sits above it. Rows and count come from
`sources_summary.summarize`. Every header and table value is the string
`run.json` recorded, rendered through `mdtext.esc` and included in the
scrub check; nothing is re-read from disk except the `cells.tsv` and
`models.tsv` digests.

The report holds two results and keeps them apart. The run's status,
`COMPLETE` or `INCOMPLETE`, says only whether Wire Watch itself worked:
whether the tests ran to their end and left evidence it can read. A cell's
outcome says what routectl or the provider did in that test. A cut reply or
a failed request is a `FINDING` and leaves the run `COMPLETE`.

Each cell gets exactly one outcome, decided from its evidence and never from
the runner's exit code:

| Outcome | When |
|---|---|
| `NOT_RUN(reason)`, `TIMEOUT`, `CAP_REACHED`, `INTERRUPTED` | the ledger already says so (an `EXITED` cell whose detail is a stop, `ledger.STOP_DETAILS`, reads as that stop) |
| `INCOMPLETE(reason)` | the cell never finished, or its evidence is missing, truncated, at an unknown schema, or holds a row or a request count the report cannot read; or it retains loss findings for a (lane, path_class) whose loss counter is absent, zero or below them, so the rows disagree (`findings-truncated`); or, with no finding and a driver exit of 0, no clean wire check was counted or a check ended in any other way (`wire-check`) |
| `NOT_RUN(model-access)`, `FAILED(credential)`, `FAILED(permission)` | an upstream refusal matched `refusal_rules.tsv` (below); its wire rows are shown apart, never counted |
| `FAILED(ingress)` | the traced ingress dialect is not the one the row expects |
| `FINDING` | any loss row or finding, unrepaired rejection, local refusal (its `reason` one of the daemon's `RefusalReason` tokens), learned verdict that is not `verified`, nonzero `rc_parser_unlocalized_total` or nonzero `rc_field_verdicts_learned_total`; a wire check that started and did not finish (`incomplete` or `budget`), whatever the driver's exit; a request that ended in an error at the client, a request never sent to a provider, or no request answered at all, when at least one wire check ran; when every (lane, path_class) with retained loss findings has a counter at or above them and at least one counter runs past its retained findings (the daemon's 128-entry finding ring per kind dropped the oldest, or the status window hid them), the cell's findings add one row per short (lane, path_class) at leg `unknown` with no path, counting the difference, and its detail reads `<retained> of <counted> losses detailed (finding ring or status window)` |
| `FAILED(driver)` | the driver exited nonzero with nothing else to report |
| `PASS` | everything above is clean and at least one clean check was counted |

Besides the outcome, each result keeps the driver's and the capture
rig's exits from `client_result.json` (absent on a cell the ledger decided
or whose evidence was refused); the rig's exit is shown only, below the
lane verdict, and never decides an outcome. A session completed only when
its recorded driver exit is 0. An exit of 0 does not show that every reply
was complete.

Request errors come from `usage.json` `errors` and `errors_by_class`. They
count client requests that ended in an error, not attempts: one that
routectl's own retry or fallback served is not among them. A request the
client sent again is a second request, and nothing links the two, so the
cell's detail says how many requests were answered and how many ended in an
error, never that one was recovered. `client_disconnect` and `cancelled`
requests are counted apart and are no error. A request that routectl never
sent to a provider (a rate limit, an open circuit or an unusable login held it
back, or every model refused it first) is no error either: `not_sent_total`
counts it, and the cell has the marker `request-not-sent`, a `FINDING` under
the same condition as a request error. Where no wire check ran, neither makes a
`FINDING`: the cell stays `INCOMPLETE(wire-check)`, or
`FAILED(driver)` on a nonzero exit, and its detail still counts them. Counts
that are missing or malformed, name an unknown class or do not add up to
`errors` make the cell `INCOMPLETE(snapshot-shape)`.

A session in which no request was answered (`totals.ok` is 0) has the marker
`no-request-answered`. By itself it is a `FINDING` under the same condition as
a request error, whatever the driver's exit, and it is added beside any other
cause: a client that left before any answer is a `FINDING` too. An `ok` that is
missing or malformed is never read as 0: the cell is
`INCOMPLETE(snapshot-shape)`. `ok` counts inference requests that ended `ok`.
Token-count requests are left out of it, and model lists and health checks are
not recorded as requests. A client's own availability check, a request for one
output token, is counted, because `usage.json` does not tell it apart. One that
was answered therefore hides this marker, even when no other request of the
session was answered.

A `FINDING` does not cover its row when its driver exit is not 0, when a
request ended in `network-error` (the reply was cut off or never arrived:
the evidence does not tell the two apart), when a wire check ended
`incomplete` (it had no whole reply to compare) or `budget` (it stopped at
its size limit), or when no request was answered. The cell keeps its outcome
and findings, and the Cells table says why it is not covered; for an
unfinished check it also counts the requests whose client disconnected and
those cancelled. A request error of any other class beside an answered
request, and a check that ended `loss`, remove no coverage from a `FINDING`. A
`loss` check on a cell with no finding is never `PASS`, which needs every
check clean.

An unrepaired-rejection finding keeps the daemon's
provenance label (`client_unchanged`, `client_changed`, `routectl_added`,
`unlocalized`, `n_a`): whether the rejected path came from the client or
from routectl. A `FINDING` lists its causes that have no finding row as
markers, on every `FINDING` including a ring overflow: `local-refusal:<reason>`
for each refusal reason with a positive count, `parser-unlocalized`,
`verdicts-learned`, `check-incomplete`, `check-budget`,
`request-error:<class>` for each class of request error,
`request-not-sent`, and `no-request-answered`. A request that a local refusal
kept from every provider has both `local-refusal:<reason>` and
`request-not-sent`. A check that ended
`loss` is no marker: its losses are counted and stand as loss rows. A
`FINDING` also keeps each distinct learned verdict that is not `verified`:
its capability, value and verdict. A provenance, refusal reason or request
error class outside the daemon's vocabulary, or a learned text that is not
printable ASCII without spaces, is a row the report cannot read
(`INCOMPLETE(snapshot-shape)`); the three vocabularies are checked against
the Rust source by the tests.

A `PASS` with a wire check on a translated route (client and upstream speak
different dialects) says in its detail that `PASS` does not prove that the
content is right. The daemon compares only the request's extra fields there
and never the reply. A cell checked on both kinds of route carries the note; a
wire lane `wire_dialects.py` does not know counts as translated. The lane
verdict legend states the limit too, since it holds for a `clean` lane, and
adds that a reply cut after its finish reason leaves no trace on such a route.

When an upstream refusal decided a cell (below) and its session was answered
all the same, the detail says so beside the refusal and names the provider and
model that answered. The outcome and the refusal stay, so an expired login
stays visible behind a fallback. When some requests of the cell were not answered, the detail says
only that others were.

`refusal_rules.tsv` is read top to bottom; the first row that matches one of
the cell's upstream error rows wins, and each row cites where its status or
message is documented or recorded. On a Bedrock lane (a lane whose
`cells.tsv` rows name the `bedrock` provider, i.e. whose config signs with
an AWS profile) a 401 is `FAILED(credential)`. A 403 reaches the evidence as
routectl's own `bedrock access denied (<AwsType>)[: <reason>]...` string: a
`credential-expired` or `credential-invalid` reason is `FAILED(credential)`,
an `AccessDeniedException` without one (an IAM or model-access deny) is
`NOT_RUN(model-access)`, and a 403 with no recognizable type is
`FAILED(permission)`. A 404 is `NOT_RUN(model-access)`, and so is a 400
whose message is one of the recorded model-access texts: an invalid model
id, a model the account's data retention mode does not allow
(`data retention mode 'default' is not available for this model`), or a
model the Mantle route does not serve (`isn't supported on this route`,
on the `bedrock-mantle` lane only: the table's `bedrock-mantle` egress
limits a row to that lane, where `bedrock` means any Bedrock lane).
Any other 400 is a wire result. A Bedrock row cites a docs.aws.amazon.com
page, or for a phrase row a recorded Bedrock fixture that holds the phrase
(a `bedrock_*.json` fixture or a capture under
`crates/routectl-router/tests/fixtures/rejections/bedrock/`); the tests
check each recording holds its row's phrase. With
`--key-dir`, a cell with a key file holding a short-term Bedrock key that had
passed the expiry encoded in the key (its presigned `X-Amz-Date` plus
`X-Amz-Expires`) when the cell ended is `FAILED(credential)` whatever the
upstream answered (the committed Bedrock rows sign with an AWS profile and
carry no key file, so this applies only to a row that does); the key is read
through the same descriptor checks as the runner and never printed. A
`--key-dir` those checks refuse (missing, a symlink, not owned by you, group
or other writable) exits 2 with the reason logged. Off
Bedrock, a 401 is `FAILED(credential)` and a 403 is `FAILED(permission)`.
A rate limit (429) and a content screening rejection have no row, on
either egress. A row matches any one error row of the cell, so a 429 the
client retried past would hide the wire rows of a session that went on;
a 429 that reached the client is a `FINDING` with the marker
`request-error:rate-limited` when a wire check ran. A content
screening 422 can follow from the shape of the request routectl sent, so
it stays a wire result.

The header is `COMPLETE` only when `run.json`, `cells.tsv` and `paid_lanes.tsv` load, `run.json`
was expanded from the `cells.tsv` and `models.tsv` on disk (a digest that
differs is named in the header), no planned cell is missing from `run.json`,
and no cell is `INCOMPLETE`,
`TIMEOUT`, `CAP_REACHED`, `INTERRUPTED` or unfinished; otherwise it lists
every reason. A missing cell (`left_out.py`) is one the on-disk matrix plans
and the run's `--only` globs did not leave out, with no record in
`run.json`; each is named. A cell that `--only` left out is not missing, and
neither is a held, over-budget or otherwise `NOT_RUN` one, which has a
record. When `cells.tsv` or `models.tsv` changed since the run, that is the
one reason given and no cell is named, and a `run.json` with no cells gives
only that reason. The plan comes from the checkout: a case added, or a case
or lane config edited so that more cells are planned, after the run makes
those cells read as missing, so report from the checkout the run used. `COMPLETE` does not say that every reply arrived whole: such a
run can hold a `FINDING` cell whose reply was cut off. The lane
verdict table has one row per `cells.tsv` lane. Its
rows are every cell `matrix.expand` plans for that lane from the on-disk
`cells.tsv`, `models.tsv`, lane configs and cases, matched to `run.json`
by exact cell id; a planned cell missing from `run.json` counts as
`absent`. Only a `PASS` or `FINDING` cell whose session completed (a
recorded driver exit of 0), in which every wire check that started finished,
at least one request was answered and none ended in `network-error`, covers
its row, the one rule (`classify.covers`) the comparison uses too: a `FINDING`
that fails any part of it, `FAILED`,
`NOT_RUN` (token-budget and held included), `TIMEOUT`, `CAP_REACHED`,
`INTERRUPTED`, `INCOMPLETE` and absent never do, and one lane passing never
covers another lane of the same harness. A lane reads `not-tested` (no row
covered), `partial` (some rows), `new-findings` (every row, at least one
finding new), `no-new-findings` (every row, at least one finding, all of
them standing or set apart) or `clean` (every row, no finding of any kind).
No state means that a finding was accepted: the report does not read
`triage.md`. With no baseline every finding that is not set apart is new.
Each row shows covered N of M and the count per outcome, both in cells, and
then three counts of findings, not cells: new, standing, and set apart but
not held by the same baseline cell (with no baseline, none was held). A
set-apart finding that cell did hold is in none of the three. A marker and
a learned verdict count as one finding each. The outcome and
finding counts are raw, so a `FINDING` that does not cover its row still
shows there, on a `partial` row too. A `run.json` cell outside the
planned matrix (a drifted case or lane config) is listed under the table
and never counts as coverage. The verdict is not run health: a `COMPLETE`
run can hold a `not-tested` lane. When the planned matrix cannot be
expanded the section says so with no rows and the run is `INCOMPLETE`.

Below the verdict, "Wire shape not verified" shows, per lane, how many
cells ended `PASS` or `FINDING` and how many of those carry a non-zero
`rig_rc` in `client_result.json`: the capture rig refused the fixture
the cell produced (capture exit 5), so its outcome stands, but the
case's shape on the wire was not checked. A refused or skipped shape check
is not a failed session. The counts are by outcome and say nothing about
coverage; they are shown only and change no outcome, verdict, status or
`cells.jsonl` byte. A cell with any other outcome is never counted as refused, nor is a cell whose
`rig_rc` is null (the rig never ran). A fourth column, "Shape not
applicable", counts the `PASS` or `FINDING` cells whose `client_result.json` carries a
`rig_skipped` reason: the case claims a pattern that the cell's dialect or
driver cannot put on the wire (`scripts/drivers/lib/pattern_applicability.tsv`),
so the rig did not check it. Those are neither refused nor verified. A
`rig_skipped` other than `pattern-not-applicable:<pattern>/<dialect>/<driver>`
(each part lowercase letters, digits, `.` and `-`), or one beside a
non-null `rig_rc`, makes the cell `INCOMPLETE(result-corrupt)`.

The "Tested harness x lane" table applies the same verdict to each
harness family's planned cells on each lane. A driver's family is fixed by
its name: `claude-code*` is `claude`, `codex` is `codex`, `hermes-*` is
`hermes` and `pi-*` is `pi`. A `cells.tsv` row or `run.json` cell naming
any other driver (such as `external-agent-cli.sh`) makes `report.py` exit
2 with `event=unmapped-driver` and publish nothing, so no harness drops out
of the table. Each row shows the harness, its pin from `run.json`
(Hermes with its exact commit), the client version routectl presents
upstream (`compiled_clients`; Claude Code and Codex only, `-` for pi and
Hermes), the lane, the verdict, covered N of M, the same three finding
counts, the run commit and the date the report was generated. Versions,
commits and the date render as code spans, and only values the ledger's version and commit rules accept
reach them. Each
cell row shows its tokens (from `run.json`) and which of the four legs the
capture landed -- client request, upstream request, upstream response,
client response -- so a leg no trace captured (a refused capture, or a stream
egress that traces no body) reads as `no`, never as clean. A
`NOT_RUN(token-budget)` or `NOT_RUN(held)` cell shows in the cells table
with its reason and detail and, like any `NOT_RUN`, does not make the run
INCOMPLETE.

The "Use per lane" table is `lane_use.use_by_lane` over `run.json`, one row
per lane: cells planned, exited with usage, ran without usage, requests
(`unknown` when the run did not record it, never 0) and input, output,
reasoning and cache-read tokens. A lane with a row in `--root`'s
`scripts/wire_watch/paid_lanes.tsv` also shows its budget from
`run.json` `token_budgets` (`none` when the run set none), its billed use
(input + output + cache read), overshoot = max(0, use - budget), and
dollars from `paid_lanes.dollars` (`unavailable` when a used dimension has
no price). Free lanes show `-` in those four columns. The table says the
budget is a stop-launching threshold, not a ceiling: the cell in flight
when use reaches it runs to its end. A `paid_lanes.tsv` that does not load
makes the run INCOMPLETE and shows those columns as `unknown`.

Everything in `report.md` that a capture container wrote (error excerpts,
paths, lane labels, ingress tokens, reader details) goes through
`mdtext.esc`: characters outside printable ASCII and `.`, `:`, `@`, `#`,
`$` become `\xNN`, other Markdown punctuation is backslash-escaped, and
each value is length-capped, so an escape sequence, a pipe, a backtick, a
newline, a domain, a URL or a mail address in an excerpt renders as inert
text. `WIRE_WATCH_GH_RENDER=1` runs an opt-in test that renders the hostile
rows through GitHub's markdown API (`gh api markdown`) and expects no link. The report is staged and checked with `scripts/scrub-fixture.sh
--check` (the raw container strings and the `run.json` copy included)
before it is renamed into place; a key-shaped string anywhere means
nothing is published (exit 3).

## Cells record

`cells_record.py` writes and reads `cells.jsonl`, the record of what every
cell of a run did. It is kept with a published report for good and read
back by a later release's run to compare cell by cell, so its layout is a
versioned contract: the loader accepts exactly what the writer emits.

The file is ASCII, one JSON object per line with sorted keys, every line
ending in a newline. The first line is the header:

```
{"complete": true, "partial": false, "run_json_sha256": "<64 hex>", "schema": "routectl-wire-watch-cells/3"}
```

`complete` is the report's own COMPLETE status, `partial` is true when the
run's cell ids are not the full expansion of the committed matrix (an
`--only` run), and `run_json_sha256` is the sha256 of the `run.json` bytes
kept beside it. Then one line per ledger cell, in ledger order:

```
{"driver_rc": 1, "findings": [{"lane": "chat->openai-compat", "leg": "request", "path": "/tools", "path_class": "unrepaired", "source": "upstream rejected (client_unchanged)"}], "id": "<cell id>", "learned": [{"capability": "field:thinking.enabled.display", "value": null, "verdict": "broken"}], "markers": ["local-refusal:tool-pairing"], "outcome": "FINDING", "reason": null}
```

- `id`: a cell id (`ledger.CELL_ID_RE`), each once.
- `outcome`, `reason`: the cell's outcome (`ledger.Outcome`) and its
  reason, closed per outcome from the producers' own vocabularies: null on
  `PASS`, `FINDING`, `TIMEOUT` and `INTERRUPTED`; on `NOT_RUN` a ledger
  not-run reason; on `FAILED` `ingress`, `driver` or a `FAILED` reason of
  `refusal_rules.tsv`; on `CAP_REACHED` a ledger cap reason; on
  `INCOMPLETE` an evidence reason, `findings-truncated`, `not-terminal`,
  `bound-stopped` or `wire-check`.
- `driver_rc`: the driver's exit from the cell's evidence, or null when
  the ledger decided the cell or its evidence was refused.
  Completion and coverage are derived from it and `markers`, on kept
  baselines too; no field states them.
- `findings`: one object per distinct finding, sorted; the count is not
  kept. `path_class` is a loss class (`missing`, `moved`, `changed`,
  `added`, `translation_unconsumed`) or `unrepaired`; leg `unknown` with a
  null path is a loss the daemon's finding ring dropped. `source` is
  closed: `routectl: undeclared change` on a loss, `upstream rejected
  (<provenance>)` on an unrepaired rejection.
- `markers`: the FINDING causes that carry no finding row, as in Report.
- `learned`: one object per distinct learned verdict that is not `verified`,
  sorted: `capability`, `value` (null when it has none) and `verdict`.

A `FINDING` record holds at least one finding, marker or learned verdict, and
every other outcome holds none: a comparison trusts every key a baseline record
holds, so a finding on a `PASS` record would read a new one as standing.

Strings are JSON-escaped raw values; anything rendering them as Markdown
passes them through `mdtext.esc`. The loader (through `strict_json`)
refuses a non-ASCII byte, a blank line or missing final newline, an
unknown or missing key, a duplicate cell id, an id, outcome, reason,
marker, leg, class or source outside its vocabulary, a reason its outcome
never carries, a finding, marker or learned verdict off a `FINDING` record or
a `FINDING` record with none, a learned text that is not printable ASCII
without spaces, a source that does not fit its class, and a first
line that is not a header. A header naming
any schema other than `routectl-wire-watch-cells/3`, `/2` or `/1` is refused
before the rest is read: a change to what a record means bumps the schema
string.

`/2` and `/1` are read and never written, so a report kept under one stays
usable as a baseline without being rewritten. Each schema accepts exactly
its own keys and markers. Neither earlier one has `learned`; both can hold
two markers `/3` refuses, `learned-negative` (some verdict was learned) and
`check-loss` (written beside a cell's loss rows). `/2` has the key
`check_incomplete`, and a true one on a `FINDING` loads as the marker
`check-incomplete`.

What they could not say is loaded as not known, never as absent: on any
record, a `PASS` included, the request errors, the requests never sent and
whether no request was answered; on a `FINDING`, whether a check stopped at its size
limit and, with `learned-negative`, which verdict was learned; and on a `/1`
`FINDING`, whether a check ended `incomplete`. A `PASS` of any schema needed
every check clean, so it hides no unfinished check.

## Baseline

```
python3 -I scripts/wire_watch/baseline.py --check <kept report dir> [--root <repo>]
```

`baseline.py` loads a kept report dir as the run a later run is compared
against. The dir is named only by the path given; nothing looks for "the
latest" report. A kept dir is `report-<UTC stamp>/` holding `cells.jsonl`
(see Cells record), a byte copy of the run's `run.json`, and `triage.md`,
which the triage step writes after reading the report. `triage.md` is
checked for presence only and its content is never read.

A dir is eligible only when every rule below holds. The first rule that
fails refuses it with its token:

| Token | Refused when |
|---|---|
| `baseline-missing` | the dir is not a directory named `report-<YYYYmmddTHHMMSSZ>` (a symlink at the dir included), or `cells.jsonl` or `run.json` is absent, a symlink or unreadable |
| `baseline-schema` | `cells.jsonl` is refused by its strict loader (an unknown schema included), or `run.json` is refused by the ledger, is schema 1, or has a null identity or image |
| `baseline-hash` | the `run_json_sha256` in `cells.jsonl` is not the sha256 of the `run.json` copy |
| `baseline-incomplete` | the baseline report was not COMPLETE, `run.json` records a `run_stop`, or a cell is `TIMEOUT`, `CAP_REACHED`, `INTERRUPTED` or `INCOMPLETE` |
| `baseline-partial` | the baseline run was not the full expansion of its matrix (an `--only` run) |
| `baseline-ids` | the cell ids in `cells.jsonl` are not the cell ids in `run.json` |
| `baseline-untriaged` | `triage.md` is absent, empty, or not a regular file (a symlink included) |
| `baseline-self` | the `run.json` copy has the same bytes as the run being reported |
| `baseline-no-shared-cells` | no cell id is in both runs |

`--check` runs before a run exists. It checks every rule but
`baseline-self`, and takes the shared cells against the cells
`matrix.expand` plans from `--root`'s on-disk `cells.tsv`, `models.tsv`,
lane configs and cases (default: the checkout holding the script). It
prints `baseline accepted: <stamp> commit <c>` and a line saying
`baseline-self` was not checked, and exits 0; or prints
`baseline refused: <token> (<detail>)` and exits 2. A usage error or a
planned matrix that does not expand also exits 2, with the reason on
stderr only.
