# See usage and cost

This page shows how to read what routectl recorded: how much you used, on which account and model, what it
cost, and whether the provider's prompt cache is being used. Read it once a harness sends requests through
routectl. If no request has been answered yet, start with [Getting started](GETTING-STARTED.md).

routectl records one row for every request in a database on your machine: the model, the provider and the
account that served it, the token counts, the timing and the outcome. It does not record the text of prompts
or answers. The dashboard and `routectl usage` both read that database.

The examples come from a config with three models: `sonnet` and `haiku` on a provider entry named
`anthropic-api` that uses an API key, and `local` on an OpenAI-compatible server on the same machine. Its
aliases send every model name that starts with `claude-haiku-` to `haiku`, every name that starts with
`claude-sonnet-` to `sonnet`, and any other name to `sonnet` through the `default` alias. Your names and
figures differ.

## Before you start

- `routectl serve` is running, and `curl http://127.0.0.1:8787/health` answers.
- At least one request went through routectl.

## 1. Open the dashboard

Open `http://127.0.0.1:8787/` in a browser. The page is read-only and refreshes by itself.

The buttons at the top right choose the range: Today, 24 h, Week, 7 days, Month or All. The range applies to
Now, Accounts and Traffic. Models, Config and Doctor show the current state, and the range buttons are dimmed
there.

| View | What it shows |
|---|---|
| Now | What needs attention. One card for each provider with its cost, its requests and its share of all requests; click a card to limit the figures under it to that provider. Then the figures for the range: Requests, Time to first token, Served by fallback, Busiest hour or day, Tokens, Cache traffic, Cache hit and Estimated cost. |
| Accounts | Every account, by pool: whether its login or key can be used, how much of each usage limit a subscription account has used and when the limit resets, and the requests and cost in the range. |
| Traffic | One table for the range, grouped by Model, Alias, Provider, Seat or Client. A seat is an account; the config and the commands call it that. A client is the program that sent the request; one routectl does not recognize counts as Other. The columns are Requests, Error rate, Input, Output, Cache read, Cache write, Estimated cost and Cache hit. Error rate is errors divided by successes plus errors; it reads `-` when there were neither. Three kinds of request count in Requests but not in Error rate, and a line under the Requests figure counts each: requests that were not sent, requests whose client disconnected, and cancelled requests. A request was not sent to a provider when routectl held it back (a rate limit, a paused provider or an unusable login), refused it (no format could carry it, for instance) or could not prepare it. Its line is red, because it may be the only sign that a limit holds requests back. The usage database records it as `gate_blocked`. A request that was sent and then failed is an error, also when a later model was not tried. Versions up to 0.10.0 counted requests that were not sent as errors; the rates are worked out from the recorded requests each time you look, so the rates of past days can be lower now. Some requests that an older version refused itself are recorded as failed, and those stay errors. Click a row to see more, such as which model an alias sent its requests to, how the cost divides by the credential the requests were served with, and which prices are missing. |
| Models | Each provider model in your config, with its state and what routectl has learned that it accepts or refuses. |
| Config | The config in effect: the file it was loaded from, the routectl version that is running, the aliases, the models with their prices, the providers and the retry rules. |
| Doctor | The findings of the doctor report: what needs fixing first, then the checks that passed, by kind. |

When routectl requires a listener token (see
[What every harness needs](CONNECT-A-HARNESS.md#what-every-harness-needs)), the dashboard answers 401 in a
browser. Use the commands below instead.

## 2. Read usage in a terminal

```bash
routectl usage --today
```

```
== today ==
model   reqs  err  input  output  cache_read  hit%
haiku     11    0  10.5K    3905       34.6K   77%
local      8    0  29.6K    2240           -     -
sonnet    18    0  49.8K    6405      231.1K   82%
total     37    0  89.9K   12.6K      265.7K   81%
cache hit 81%
```

A few more lines and a legend for the columns follow. `reqs` counts requests and `err` the ones that failed
after routectl sent them to a provider or tried to. Requests that were cancelled, whose client disconnected or
that were not sent are in `reqs` only, and are counted under the table: `not sent` counts the ones routectl held
back, refused or could not prepare. The figures of past days follow the same rule; see the note on the Traffic view
above. `input` counts the prompt tokens that were not read from the cache, including the ones written to it, and
`cache_read` counts the ones read from it. The dashboard's Input column leaves the written tokens out and
shows them under Cache write, so it is smaller for the same range.

**Choose the range.** Give one of these flags:

| Flag | Range |
|---|---|
| `--today` | Since midnight today. |
| `--this-week` | Since Monday 00:00. |
| `--this-month` | Since the 1st at 00:00. |
| `--last-24h` | The 24 hours ending now. |
| `--last-7d` | The 7 days ending now. |
| `--all` | Everything recorded. |
| `--since <date>` | From that day, written as `2026-12-01`. Add `--until <date>` to end on a day other than today. |

Days start at midnight in your machine's time zone. With no range flag, `routectl usage` prints four tables:
today, this week, this month and all time. Each time `routectl serve` starts, it deletes rows older than 90
days. `retention_days` changes that; see "Usage accounting" in the
[configuration reference](CONFIGURATION.md#usage-accounting-usage).

**Choose what a row is.** `--by` takes one of five values:

| Flag | One row for each |
|---|---|
| `--by model` | Model entry in your config that answered. This is what you get without `--by`. |
| `--by alias` | Model name the harness asked for. |
| `--by provider` | Provider entry. |
| `--by seat` | Account. |
| `--by client` | Program that sent the request: `claude_code`, `codex_cli`, or `other` for one routectl does not recognize. |

Grouping by client reads more of the ledger than the other groupings do. Over a very large history the
dashboard can run out of time for it; pick a shorter range.

A client's row can show a cost that the total leaves out. Requests that share a model, alias, provider and
account are priced together, and when some of them used something that has no price, such as cache reads with no
rate, the total counts no cost for any of them. By client they are priced apart, so a client that did not use it
keeps its cost. The total is the same in every grouping.

```bash
routectl usage --today --by alias
```

```
== today ==
alias              reqs  err  input  output  cache_read  hit%
claude-haiku-4-5     11    0  10.5K    3905       34.6K   77%
claude-opus-4-6       2    0  14.7K     675       14.2K   49%
claude-sonnet-4-6    16    0  35.1K    5730      216.9K   86%
local                 8    0  29.6K    2240           -     -
total                37    0  89.9K   12.6K      265.7K   81%
```

Each row is a model name that a client asked for. Nothing in this config matches `claude-opus-4-6`, so the
`default` alias sent those two requests to `sonnet`. The Traffic view grouped by Alias shows the same rows;
open one to see the model it went to.

```bash
routectl usage --today --by seat
```

```
== today ==
seat            reqs  err  input  output  cache_read  hit%
#anthropic-api    29    0  60.3K   10.3K      265.7K   81%
#local             8    0  29.6K    2240           -     -
total             37    0  89.9K   12.6K      265.7K   81%
```

An account that is an API key appears as `#` and the name of its provider entry. A subscription account
appears under the name of its login: `anthropic`, or `anthropic#work` for a login made with `--label work`.
Requests that used the client's own credential are grouped as `(client-provided)`, and requests that do not
record which credential served them as `(unattributed)`. These names come from what was recorded with each
request, so changing a provider later does not move its past requests.

## 3. Read the cost

```bash
routectl usage --today --detail
```

```
== today ==
model   reqs  err  input  output  cache_read  hit%            cost
haiku     11    0  10.5K    3905       34.6K   77%          $0.036
local      8    0  29.6K    2240           -     -             n/a
sonnet    18    0  49.8K    6405      231.1K   82%          $0.351
total     37    0  89.9K   12.6K      265.7K   81%  $0.387 partial
```

`--detail` prints more columns after `cost`; they are left out here.

- **Cost is an estimate.** routectl multiplies the recorded token counts by a price for each million tokens.
  It does this each time you look and stores no cost, so a price you correct later also changes the cost
  shown for earlier requests. Prices are used for these figures only: no routing decision reads them.
- **Where a price comes from.** For input, output, cache read and cache write separately, the first of these
  that has a figure: a `pricing` table on the model in your config, then the table that
  `routectl prices refresh` downloaded, then the table shipped with the release.
- **An unknown price is shown as unknown, never as zero.** The command prints `n/a`. The dashboard prints
  `-` and names what it left out when you point at the figure. `partial` means that the row holds usage
  with no price, and that its amounts leave that usage out.
- **A refused reply is not counted when another model answered.** When routectl cannot accept a provider's
  reply and the next model answers, the request's tokens and cost are those of the model that answered. The
  provider may still bill you for the refused reply, so its bill can be higher than the figure here.

`routectl doctor` lists the prices in effect, in USD for each million tokens, and which ones are missing:

```
[Cost pricing]
  PASS haiku: in $1.00, out $5.00, cache read $0.10, write 5m $1.25 / 1h $2.00
  PASS local: no price for input, output, cache read, cache write 5m, cache write 1h - set in [models.local.pricing]
  PASS price tables: refreshed none, shipped 2026-11-09
  PASS sonnet: in $3.00, out $15.00, cache read $0.30, write 5m $3.75 / 1h $6.00
```

`local` has no price: for an OpenAI-compatible provider the price tables are matched by the provider's
address, and an address on your own machine matches none of them.

**The credential source** is recorded with each request, and the cost column keeps an estimate for each one.
A plain `$` is the estimate at API prices for requests sent with a configured credential, such as an API
key; charges are not recorded. A subscription token pasted into the config counts as a configured credential
too, so a plain `$` does not mean that you were charged. The other sources are named and marked `~$`: `sub`
is a login that routectl manages, `client` is the client's own credential, forwarded, and `unknown` is a
request that does not record which one was used, as in older versions. With the two Claude models on a
managed login, the same usage reads:

```
model   reqs  err  input  output  cache_read  hit%                       cost
haiku     11    0  10.5K    3905       34.6K   77%          n/a (sub ~$0.036)
local      8    0  29.6K    2240           -     -                        n/a
sonnet    18    0  49.8K    6405      231.1K   82%          n/a (sub ~$0.351)
total     37    0  89.9K   12.6K      265.7K   81%  n/a (sub ~$0.387) partial
```

Here `n/a` says that there is no estimate for a configured credential. The total is `partial` because `local`
has no price. A row that mixes sources lists each one, as in `$5.00 (+sub ~$12.34, +client ~$4.00)`; the
command never adds the amounts together, and none of them says who paid.

**On the dashboard** the cost is one figure for all the usage that has a price, whichever credential served it.
It is always an estimate at API prices, so it is labeled `Estimated cost`; what you were charged may differ. Hover
the label, or move to it with the Tab key, to read this on the page. Hover a figure to see what it leaves out for
want of a price; on Now, the label's text names it too. A dollar figure that leaves something out reads `some
prices missing` on Now and Accounts, and a cost with no price at all reads `no price`.
Open a Traffic row to see its figure by credential source, under these names:

| Dashboard | `routectl usage` |
|---|---|
| Managed login | `sub` |
| Configured credential | the plain `$` amount |
| Client-provided | `client` |
| Unknown | `unknown` |

A row whose requests all used a configured credential has no such list. Group by Provider to see which provider
served client-provided requests.

## 4. See whether the cache is working

`hit%`, and the `cache hit` line under the table, is the share of prompt tokens that the provider reported as
read from its cache: `cache_read` divided by `cache_read` plus `input`, over the requests that reported a cache
read.

- A `-` means that the provider reported no cache figures for those requests. That is not the same as `0%`.
  Such requests are left out of the rate, so the `total` row above reads 81%, the rate of the two models
  that report cache figures. The same holds inside one row: a request with no cache figure does not lower the
  rate, and a request that reported zero does.
- To find where the rate is low, group by alias or by account.
- On the dashboard, Now shows Cache hit and Cache traffic for the range, and Traffic has the Cache read,
  Cache write and Cache hit columns for each row. There too, `-` means not reported and `0` means a reported
  zero. When no request in the range reported a cache read, Now says "no cache read reported".

## 5. Set a missing price, or refresh the prices

**Set a price yourself.** Add a `pricing` table to the model's entry in `~/.config/routectl/config.toml`. The
entry then reads:

```toml
[models.local]
provider = "local"
upstream = "my-local-model"

[models.local.pricing]
input_per_mtok  = 0.20
output_per_mtok = 0.60
```

The two figures are examples; take yours from your provider's price list. The keys you are most likely to set
are `input_per_mtok`, `output_per_mtok`, `cache_read_per_mtok`, `cache_write_5m_per_mtok` and
`cache_write_1h_per_mtok`, in USD for each million tokens. A key you leave out is taken from the price
tables, or stays unknown.

```bash
routectl usage --today --detail
```

```
model   reqs  err  input  output  cache_read  hit%    cost
haiku     11    0  10.5K    3905       34.6K   77%  $0.036
local      8    0  29.6K    2240           -     -  $0.007
sonnet    18    0  49.8K    6405      231.1K   82%  $0.351
total     37    0  89.9K   12.6K      265.7K   81%  $0.395
```

**Refresh the price table.**

```bash
routectl prices refresh
```

This command makes a network call: it downloads the price list of models.dev from
`https://models.dev/api.json`, checks it, and writes it as `prices.json` into the config folder. It is the
only network call routectl makes for prices. It prints one line:

```
prices refreshed: <count> models from <count> providers, table dated <date>
```

A running routectl uses the new table from the next time you look, with no restart. When the download or
the check fails, the command stops with an error and the table you had stays in place. Nothing runs this
command for you. To run it on a schedule, see "Refreshing the price table" in the
[configuration reference](CONFIGURATION.md#refreshing-the-price-table-routectl-prices-refresh).

## Check that it works

Note the `total` row, send one message from your harness or the request below, and look again:

```bash
routectl usage --today
```

```
total     37    0  89.9K   12.6K      265.7K   81%
```

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"default","messages":[{"role":"user","content":"hello"}]}'
```

```bash
routectl usage --today
```

```
total     38    0  104.2K   12.9K      265.7K   78%
```

`reqs` went up by one.

## What commonly goes wrong

**`routectl usage` says there is nothing.**

```
no usage data yet (nothing recorded at /home/user/.config/routectl/usage.db)
```

No request has been recorded in this config folder. Check that the harness reaches routectl; see
[Check that requests go through routectl](CONNECT-A-HARNESS.md#check-that-requests-go-through-routectl).

**`routectl usage` says the database predates this binary.**

```
usage db at /home/user/.config/routectl/usage.db predates this binary (schema <n>, need <n>); start the service once to migrate it
```

The command is a newer version than the routectl that last wrote the database. Restart routectl; see
[Update or uninstall routectl](UPDATE-AND-UNINSTALL.md#2-restart-routectl).

**The dashboard answers 401.**

```
{"error":{"message":"missing or invalid api key","type":"authentication_error"}}
```

Listener tokens are set, and a browser has no way to send one. `routectl usage` and `routectl doctor` keep
working.

**The cost is `n/a`.** No source has a price for that model. Set one, or refresh the price table, as in
step 5.

**Two range flags are refused.**

```
error: the argument '--today' cannot be used with '--last-24h'
```

Give one range flag at a time.

## Next

The [configuration reference](CONFIGURATION.md#reading-usage-routectl-usage) describes every column that
`--detail` adds and every form the cost column can take.
