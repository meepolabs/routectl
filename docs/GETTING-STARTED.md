# Getting started

This page takes you from an installed routectl to your own harness answering through it, using one Anthropic
API key. A harness is the client program you work in; this page uses Claude Code. If routectl is not
installed yet, see [Install](../README.md#install) first.

If you have a Claude or ChatGPT plan and no API key, this page is not your path. Start with
[Set up a subscription account](SETUP-SUBSCRIPTION.md).

## Which page do I need

| You have | Start with | First routectl command |
|---|---|---|
| An Anthropic API key | This page | `routectl init` |
| An API key for another service, such as DeepSeek, OpenRouter or any OpenAI-compatible API | [Set up a provider with an API key](SETUP-API-KEY.md) | `routectl provider add` |
| A Claude or ChatGPT plan | [Set up a subscription account](SETUP-SUBSCRIPTION.md) | `routectl login anthropic` for Claude, `routectl login codex` for ChatGPT |
| Several subscription accounts of one provider | [Pool several accounts](SETUP-POOL.md), once the first account works | `routectl login anthropic --label <label>` |
| Models on AWS Bedrock | [Set up a Bedrock provider](SETUP-BEDROCK.md) | `routectl provider add` |

Each page gives the command with its arguments.

## Before you start

- `routectl --version` prints a version.
- You have an Anthropic API key.
- Claude Code is installed: `claude --version` prints a version. Step 6 uses it. With another harness, do
  steps 1 to 5 here and then follow [Connect a harness](CONNECT-A-HARNESS.md).

## 1. Put the key in the environment

```bash
export ANTHROPIC_API_KEY=<your-api-key>
```

Skip this step if the variable is already set. A key typed on a command line stays in your shell history;
"Other places for the key" in [Set up a provider with an API key](SETUP-API-KEY.md#other-places-for-the-key)
shows how to keep it out.

Run every command in steps 2 to 4 from this same terminal.

## 2. Write the config

```bash
routectl init --yes --default-model claude-sonnet-5-6
```

routectl prints a log line with a timestamp, and then:

```
added provider `anthropic-api` (format = "anthropic-messages", auth = "x-api-key").
routing configured; default route -> `anthropic-api`.
next steps:
  1. run `routectl doctor` to verify providers, credentials, and routing
  2. start the local server:
       routectl serve
  3. send a request through it:
       curl http://127.0.0.1:8787/v1/chat/completions \
    -H 'content-type: application/json' \
    -d '{"model":"anthropic-api","messages":[{"role":"user","content":"hello"}]}'
```

The config is now in `~/.config/routectl/config.toml`. It holds a reference to the variable, not the key.

If routectl stops with this message instead, it found more than one credential on this machine, for example
the key and a stored `routectl login`:

```
error: config: more than one provider selected, but `--yes` cannot pick a default route (there is no implicit first-provider fallback); re-run without `--yes` to choose interactively, or select a single provider
```

Run `routectl init` without `--yes` and answer its questions.

## 3. Check the setup

```bash
routectl doctor
```

The report is long. Read its last line:

```
summary: PASS 14  WARN 1  FAIL 0
```

`FAIL 0` means the setup is good. The one warning says that no subscription account is logged in, which is
expected here. If the line shows a `FAIL`, see [Troubleshooting](TROUBLESHOOTING.md).

## 4. Start routectl

```bash
routectl serve
```

routectl prints log lines and keeps running. It is ready when one of them contains:

```
routectl listening on http://127.0.0.1:8787
```

Leave this terminal open.

## 5. Send a request

In a second terminal:

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"anthropic-api","messages":[{"role":"user","content":"hello"}]}'
```

The reply is a chat completion. Its text is in `choices[0].message.content`, and its `model` field is
`anthropic-api`:

```
{"choices":[{"finish_reason":"stop","index":0,"message":{"content":"<the answer>","role":"assistant"}}], ... ,"model":"anthropic-api", ...}
```

That request went from `curl` to routectl, and from routectl to Anthropic with your key.

## 6. Connect your harness

In the second terminal, set routectl's address and a placeholder key, then start Claude Code:

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_API_KEY=routectl-local
claude
```

The key is a placeholder: routectl holds your real key and adds it when it forwards a request. Type these
lines in the second terminal only. In the terminal that runs `routectl serve`, `ANTHROPIC_API_KEY` must keep
holding your real key.

The first time, Claude Code asks whether to use this API key. Choose `Yes`; in Claude Code 2.1.340 the
answer selected at first is `No`. Then send a message. Claude Code answers, and the terminal that runs
`routectl serve` prints a line like this for each request:

```
request finished ... outcome=ok http_status=200 harness=claude_code ... alias="<the model name Claude Code asked for>" model="anthropic-api" upstream="<the model id from step 2>" provider="anthropic-api" ...
```

Claude Code asked for a model name of its own, and routectl sent the request to your model through the
`default` alias: the config line, written by `routectl init`, that sends every model name routectl does not
know to your model.

A `request refused` line means that the request reached routectl, which refused it. If neither line appears,
Claude Code is still talking to Anthropic directly. See
[What commonly goes wrong](CONNECT-A-HARNESS.md#what-commonly-goes-wrong).

Lines marked `WARN` can appear next to it. One of them contains
`client self-reports a Claude Code version this build does not mint`. It changes nothing about the request;
see "Client versions" in the [support policy](SUPPORT.md#client-versions). [Logging](LOGGING.md) describes
the others.

The two `export` lines last as long as that terminal. [Connect a harness](CONNECT-A-HARNESS.md) shows how to
keep the setting.

## Next

- [Use your harness with a different model](USE-ANOTHER-MODEL.md) sends the model names your harness asks
  for to the models you choose.
- [Set up fallback](SETUP-FALLBACK.md) names the models routectl tries next when one fails.
- [See usage and cost](USAGE-AND-COST.md) shows what your requests used.
