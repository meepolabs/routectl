# Use your harness with a different model

This page makes a harness talk to a model it was not built for: Claude Code answered by a ChatGPT plan, a
Bedrock model or an OpenAI-compatible service, or Codex answered by a Claude account. Read it when routectl
already answers requests on your machine and you want to choose which of your models answers each harness.

A harness is the client program, such as Claude Code or Codex. It asks for models by its vendor's names.
routectl decides which of your models answers each name, and translates the request and the reply between
the API formats.

## Before you start

- `routectl config check` ends with `ok.`
- At least one model in your config answers when you ask for it by name. Each setup page sends that
  request as its last step: [an API key](SETUP-API-KEY.md), [a subscription account](SETUP-SUBSCRIPTION.md)
  or [Bedrock](SETUP-BEDROCK.md).
- Your harness sends its requests to routectl. [Connect a harness](CONNECT-A-HARNESS.md) shows how.

Claude Code and Codex are the harnesses with the status TESTED. [Connect a harness](CONNECT-A-HARNESS.md)
says what that label covers. It covers the harness, not every model you can send it to.

## How routectl picks a model for a name

Three words are used on this page:

- A **model name** is the name a harness asks for in a request.
- A **model entry** is one `[models.X]` table in `~/.config/routectl/config.toml`. `X` is a name of your
  choosing. The entry says which provider to ask, and for which of its models.
- An **alias** is one line in the `[aliases]` table. Its key is a model name, and its value is the model
  entry that answers that name.

For each request, routectl takes the model name and uses the first of these that applies:

1. **An exact alias.** The key is the whole name.
2. **A prefix alias.** The key ends in `*` and matches every name that starts with the part before the `*`.
   When two prefix aliases match, the one with the longer prefix wins.
3. **A model entry with that name.** The harness asked for one of your own names.
4. **The `default` alias.**
5. If none applies, routectl refuses the request with status 404.

Three rules follow from that order:

- With only a `default` alias, every name a harness asks for goes to one model entry. `routectl init` writes
  a config like that.
- An alias wins over a model entry. The prefix alias `"claude-haiku-*"` also takes a request for a model
  entry that you named `claude-haiku-local`. Give your model entries names that no alias matches.
- A key holds at most one `*`, and only at its end. Write a key that contains `*` or `.` in quotes.

A running routectl reads the config again when the file changes. An edit to `[aliases]` applies to the next
request, with no restart.

## Claude Code answered by another model

Anthropic's documentation says, about gateways in general: "Anthropic doesn't endorse, maintain, or audit
third-party gateway products, and doesn't support routing Claude Code to non-Claude models through any
gateway." ([Other LLM gateways](https://code.claude.com/docs/en/llm-gateway), read 2026-12-08.) See
[Responsible use](../README.md#responsible-use).

### 1. Know which names Claude Code asks for

Claude Code does not ask for one fixed name. Its documentation says that its own aliases `opus`, `sonnet`
and `haiku` "point to the recommended version for your provider and update over time", and it describes the
variable `ANTHROPIC_DEFAULT_HAIKU_MODEL` as "The model to use for `haiku`, or background functionality".
([Model configuration](https://code.claude.com/docs/en/model-config), read 2026-12-08.)

For your config this means two things:

- The full names change with the Claude Code version. Match them by prefix, not by full name.
- Besides the model you chose, Claude Code can ask for a Haiku model for its background work. Give all
  three families an alias.

### 2. Add the model entries and the aliases

The example uses a ChatGPT plan. [Set up a subscription account](SETUP-SUBSCRIPTION.md) signs in with
`routectl login codex` and writes the first two tables. Add the rest by hand. This is the whole file, in
`~/.config/routectl/config.toml`:

```toml
version = 5

[providers.codex-default]
format     = "openai-responses"
base_url   = "https://chatgpt.com/backend-api/codex"
credential = "oauth://codex"
auth       = "bearer"

[pools.codex]
members            = ["codex-default"]
accepts_new_logins = true

[models.gpt]
provider = "codex"
upstream = "gpt-6.2-sol"

[models.gpt-mini]
provider = "codex"
upstream = "gpt-6-luna"

[aliases]
"claude-opus-*"   = "gpt"
"claude-sonnet-*" = "gpt"
"claude-haiku-*"  = "gpt-mini"
default           = "gpt"
```

`upstream` is the provider's own id for the model. Take it from the provider's model list.
[Tested models](TESTED_MODELS.md) lists the ids the release run covered. The two ids above are examples: the
release run covered `gpt-6.2-sol` on a ChatGPT account, and not `gpt-6-luna`.

With this file:

| Name the harness asks for | What applies | Model entry that answers |
|---|---|---|
| Any name that starts with `claude-haiku-` | The prefix alias `"claude-haiku-*"` | `gpt-mini` |
| Any name that starts with `claude-opus-` or `claude-sonnet-` | The prefix alias for that family | `gpt` |
| `gpt-mini` | The model entry with that name | `gpt-mini` |
| Any other name | The `default` alias | `gpt` |

**With Bedrock**, the aliases keep their keys and the model entries change. In
`~/.config/routectl/config.toml`, these tables take the place of the `[models.sonnet-bedrock]` table and the
`[aliases]` table that [Set up a Bedrock provider](SETUP-BEDROCK.md) left there. Delete those two tables,
then add these after the `[providers.bedrock]` entry. A config that holds a table twice does not load.

```toml
[models.sonnet-bedrock]
provider = "bedrock"
upstream = "us.anthropic.claude-sonnet-4-5-20250929-v1:0"

[models.haiku-bedrock]
provider = "bedrock"
upstream = "us.anthropic.claude-haiku-4-5-20251001-v1:0"

[aliases]
"claude-opus-*"   = "sonnet-bedrock"
"claude-sonnet-*" = "sonnet-bedrock"
"claude-haiku-*"  = "haiku-bedrock"
default           = "sonnet-bedrock"
```

**With one model on an OpenAI-compatible service**, the `default` alias is enough. If the model entry from
[Set up a provider with an API key](SETUP-API-KEY.md) is named `fast`:

```bash
routectl config set aliases.default fast
```

```
updated `aliases.default`.
```

Every name Claude Code asks for then goes to `fast`.

### 3. Check the file

```bash
routectl config check
```

With the ChatGPT file above, the output starts with these lines and ends with `ok.`:

```
config check:
  providers: 1
  aliases:   4
  bind:      http://127.0.0.1:8787
```

### 4. Send one request by hand

Ask for a name that only the prefix alias can match. Any name that starts with `claude-haiku-` works:

```bash
curl http://127.0.0.1:8787/v1/messages \
  -H 'content-type: application/json' \
  -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"claude-haiku-test","max_tokens":64,"messages":[{"role":"user","content":"hello"}]}'
```

The reply is a message in the Anthropic format. Its `model` field repeats the name you asked for:

```
{"content":[{"text":"<the answer>","type":"text"}], ... ,"model":"claude-haiku-test", ...}
```

[Check which model answered](#check-which-model-answered) shows where to see that `gpt-mini` answered.

### 5. Use Claude Code and read the names it asked for

Start Claude Code as [Connect a harness](CONNECT-A-HARNESS.md) shows and send a message. Then list the
names it asked for:

```bash
routectl usage --today --by alias
```

In a test run, Claude Code 2.1.340 answered one prompt three times in print mode (`claude --print`): with
no model option, with `--model sonnet` and with `--model haiku`. routectl then printed:

```
== today ==
alias              reqs  err  input  output  cache_read  hit%
claude-haiku-5-5      1    0      9       7           -     -
claude-opus-5-5       1    0      9       7           -     -
claude-sonnet-5-5     1    0      9       7           -     -
total                 3    0     27      21           -     -
```

Your names and counts differ. Every name in the first column is one that Claude Code really sent. If a
name appears that none of your prefix aliases matches, the `default` alias answered it; add an alias for it
when it should go to another model entry.

To send one full name somewhere else than the rest of its family, add an exact alias. With
`"claude-opus-5-5" = "gpt-mini"` in the `[aliases]` table, that one name goes to `gpt-mini`, and every
other name that starts with `claude-opus-` still goes to `gpt`.

## Codex answered by a Claude account

### 1. Point the `default` alias at the Claude model

[Set up a subscription account](SETUP-SUBSCRIPTION.md) signs in with `routectl login anthropic` and ends
with this file, in `~/.config/routectl/config.toml`. It already does what this section is about:

```toml
version = 5

[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"

[pools.anthropic]
members            = ["anthropic-default"]
accepts_new_logins = true

[models.sonnet]
provider = "anthropic"
upstream = "claude-sonnet-4-6"

[aliases]
default = "sonnet"
```

Codex asks for the model that its own `model` setting names. OpenAI's documentation describes that setting
as "Model to use". ([Configuration reference](https://developers.openai.com/codex/config-reference), read
2026-12-08.) No alias in this file names a Codex model, and no model entry has such a name, so the `default`
alias answers whatever Codex asks for.

### 2. Send one request by hand

Codex speaks the OpenAI Responses format. Send a request in that format with a name that is not in your
config:

```bash
curl http://127.0.0.1:8787/v1/responses \
  -H 'content-type: application/json' \
  -d '{"model":"gpt-test","input":"hello"}'
```

The reply is a response object in the OpenAI format. Its `model` field repeats the name you asked for:

```
{ ... ,"model":"gpt-test","object":"response","output":[{"content":[{"annotations":[],"text":"<the answer>","type":"output_text"}], ... }
```

### 3. Use Codex and read the names it asked for

Start Codex as [Connect a harness](CONNECT-A-HARNESS.md) shows and send a message. Then run
`routectl usage --today --by alias`. The first column lists the names Codex sent. To send some of them to
another model entry, add an alias for each, by full name or by prefix.

## Check which model answered

The harness cannot tell you. The reply carries the name that was asked for in its `model` field, whichever
model answered, and no response header names the model or the provider. Look in one of these three places.

**`routectl usage`** prints one row per name that was asked for:

```bash
routectl usage --today --by alias
```

```
== today ==
alias              reqs  err  input  output  cache_read  hit%
claude-haiku-test     1    0      9       7           -     -
total                 1    0      9       7           -     -
```

Without `--by`, it prints one row per model entry that answered:

```bash
routectl usage --today
```

```
== today ==
model     reqs  err  input  output  cache_read  hit%
gpt-mini     1    0      9       7           -     -
total        1    0      9       7           -     -
```

Both tables are from a test run after the one request of step 4. Your counts differ.

**The log** is in the terminal where `routectl serve` runs. A request that was answered ends with one line
that contains `request finished`. On that line, `alias` is the name that was asked for, `model` is the model
entry that answered, and `upstream` is the id that went to the provider:

```
... request finished ... outcome=ok http_status=200 ... alias="claude-haiku-test" model="gpt-mini" upstream="gpt-6-luna" ...
```

**The dashboard** is at `http://127.0.0.1:8787/`.

- On the Traffic tab, under "Group by", choose "Alias". There is one row per name that was asked for. Open
  a row with the button at its left. Under "Alias chain", the row lists each model entry that answered
  that name and how many requests it took.
- With "Group by" set to "Model", there is one row per model entry that answered.
- The Config tab lists every alias beside the model entries it resolves to.

## What commonly goes wrong

**The harness reports `alias` followed by a model name and `not configured`.** The status is 404 and the
message is, for example:

```
alias `some-other-name` not configured
```

No alias matches the name, no model entry has that name, and there is no `default` alias. Add one:

```bash
routectl config set aliases.default <model-entry-name>
```

**`routectl config check` reports `invalid pattern`.** A key has a `*` that is not its last character, or
the key is `"*"` alone:

```
alias pattern `claude-*-latest` is not supported; only exact strings and trailing-asterisk prefixes (e.g. `claude-opus-*`) are accepted
```

```
alias pattern `*` matches every wire model; use `default = "..."` instead
```

Move the `*` to the end of the key, or use the `default` alias.

**`error: TOML parse error` at a line of the `[aliases]` table.** A key that contains `*` or `.` is not in
quotes. Write `"claude-haiku-*"`, with the quotes.

**`is not a known model nickname in [models] and is not an alias key`.** The full line names the alias and
the value:

```
alias `default`: target `gpt-mni` is not a known model nickname in [models] and is not an alias key
```

The value of an alias must be the name of a model entry. routectl calls that name a nickname. Correct the
spelling, or add the model entry.

**A name goes to a model entry you did not expect.** Read the order under
[How routectl picks a model for a name](#how-routectl-picks-a-model-for-a-name): an exact alias first, then
the longest prefix alias, then a model entry with that name, then `default`. The dashboard shows what a
name resolved to; see [Check which model answered](#check-which-model-answered).

**Claude Code prints `Claude Code doesn't recognize the model "gpt-mini"`.** Claude Code was started with a
model entry name from your routectl config, for example with `--model gpt-mini`. Claude Code 2.1.340
printed this in a test run:

```
Claude Code doesn't recognize the model "gpt-mini", so it assumes a context window of 1m tokens.
```

The request is still answered by that model entry. To avoid the notice, let Claude Code ask for its own
names and map them with aliases, as on this page.

**The request fails with an error from the provider.** routectl reached the provider and the provider
refused the request. See [Troubleshooting](TROUBLESHOOTING.md), and for settings that one service needs,
[Provider quirks](PROVIDER-QUIRKS.md).

## Next

[Set up fallback](SETUP-FALLBACK.md) puts a second model entry behind an alias, for when the first one
fails.
