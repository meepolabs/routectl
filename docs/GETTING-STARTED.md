# Getting started

This page takes you from an installed routectl to one request answered through it, using one Anthropic API
key. If routectl is not installed yet, see [Install](../README.md#install) first.

## Before you start

- `routectl --version` prints a version.
- You have an Anthropic API key.

## 1. Put the key in the environment

```bash
export ANTHROPIC_API_KEY=<your-api-key>
```

Skip this step if the variable is already set. A key typed on a command line stays in your shell history.
To avoid that, leave this step out and run `routectl init` without any flags in step 2: it asks questions,
among them for the key at a prompt that does not show it, and stores the key in a file only you can read. The
names it writes then differ from the ones shown on this page.

Run every command in steps 2 to 4 from this same terminal.

## 2. Write the config

```bash
routectl init --yes --default-model claude-sonnet-4-6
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

## Next

- [Connect a harness](CONNECT-A-HARNESS.md) points Claude Code, Codex or another client at routectl.
- [Set up a subscription account](SETUP-SUBSCRIPTION.md) uses a Claude or ChatGPT plan instead of an API key.
