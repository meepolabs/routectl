# Connect a harness to routectl

This page shows how to point the coding harness you already use at a running routectl. Read it after
routectl answers a request on your machine; if it does not yet, start with
[Getting started](GETTING-STARTED.md).

Each section below says how well that harness is covered:

- **TESTED** means the harness ran in routectl's release run at a named version: Claude Code 2.1.341 and
  Codex 0.177.1 for this release. [Tested models](TESTED_MODELS.md) has the result for each provider and
  model.
- **SHOULD WORK** means the client speaks one of the three API formats routectl accepts, so it is expected to
  work, but it is not part of the release run.

The [support policy](SUPPORT.md) says what each label covers.

## What every harness needs

A harness needs three things: an address, a key and a model name.

**The address depends on the API format the harness speaks.**

| API format | Address to give the harness | Route it ends up calling |
|---|---|---|
| Anthropic Messages | `http://127.0.0.1:8787` | `/v1/messages` |
| OpenAI Chat Completions | `http://127.0.0.1:8787/v1` | `/v1/chat/completions` |
| OpenAI Responses | `http://127.0.0.1:8787/v1` | `/v1/responses` |

Clients that speak the Anthropic Messages format add `/v1` themselves. Clients that speak an OpenAI format
expect it in the address.

**The key is a placeholder.** routectl holds the real credentials and adds them when it forwards a request.
Most harnesses refuse to start without a key, so give them any value that is not empty. The examples use
`routectl-local`.

This also means that any program on your machine that can reach `127.0.0.1:8787` can send requests through
your accounts. A web page open in your browser can reach that address too. Set listener tokens when other
people log in to the machine, and when routectl runs all the time, even on a machine only you use.

To set one, store a long random value in a file that only you can read:

```bash
(umask 077 && openssl rand -hex 32 > ~/.config/routectl/listener-token)
```

The parentheses keep the owner-only `umask` to that one command. If the file already exists, also run
`chmod 600 ~/.config/routectl/listener-token`.

Then name the file in `~/.config/routectl/config.toml` by its full path, which
`echo ~/.config/routectl/listener-token` prints. Put that path directly after `file://`:

```
[server.auth]
tokens = ["file://<full-path-of-the-token-file>"]
```

- Restart routectl afterwards. Tokens are read only when it starts; until then every request is still
  accepted.
- The key each harness sends must then be that value, in place of the placeholder. Never use `routectl-local`
  as a token.
- The dashboard in a browser then answers 401, because it has no way to send a token. `routectl doctor` keeps
  working.

The details are under "Listener auth + routing" in the [configuration reference](CONFIGURATION.md).

**The model name can stay what the harness sends.** A harness asks for its own model names. When your config
has a `default` alias, routectl sends every name it does not recognize to that alias. `routectl init` writes
one. To send different names to different models, add aliases; see "Model routing" in the
[configuration reference](CONFIGURATION.md).
[Use your harness with a different model](USE-ANOTHER-MODEL.md) walks through it.

## Claude Code

Status: TESTED.

1. Set the address and the placeholder key, then start Claude Code from the same terminal:

   ```bash
   export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
   export ANTHROPIC_API_KEY=routectl-local
   claude
   ```

2. The first time, Claude Code asks whether to use this API key. Choose `Yes`.

3. Run `/status` inside Claude Code. The `Anthropic base URL` line shows `http://127.0.0.1:8787`.

To keep the setting for every terminal, put both values in the `env` block of `~/.claude/settings.json`:

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:8787",
    "ANTHROPIC_API_KEY": "routectl-local"
  }
}
```

Set both values. With only the address set, Claude Code keeps using a saved claude.ai login as its
credential.

Export the placeholder in a different terminal from the one that runs `routectl serve`. After
[Getting started](GETTING-STARTED.md), routectl reads its own Anthropic key from `ANTHROPIC_API_KEY`. Started
from a terminal where that variable holds the placeholder, routectl sends the placeholder to Anthropic.

Claude Code can ask for more than one model name in a session. Besides the model you picked, it uses a Haiku
model for background work: Anthropic's documentation describes the setting `ANTHROPIC_DEFAULT_HAIKU_MODEL` as
"The model to use for `haiku`, or background functionality". The same page says that Claude Code's own short
names, such as `opus`, `sonnet` and `haiku`, "point to the recommended version for your provider and update
over time", so the full names Claude Code sends change with its version.
([Model configuration](https://code.claude.com/docs/en/model-config), read 2026-12-08.) When `default` is the
only alias in your config, routectl sends every one of those names to the same model. To send them to
different models, for example the Haiku requests to a smaller model, see
[Use your harness with a different model](USE-ANOTHER-MODEL.md).

Claude Code's Remote Control does not work while Claude Code is pointed at routectl this way. A mode that
keeps it working is under development, not ready to use.

Anthropic's documentation says, about gateways in general: "Anthropic doesn't endorse, maintain, or audit
third-party gateway products, and doesn't support routing Claude Code to non-Claude models through any
gateway." ([Other LLM gateways](https://code.claude.com/docs/en/llm-gateway), read 2026-12-05.) See
[Responsible use](../README.md#responsible-use).

## Codex

Status: TESTED.

1. Add a provider named `routectl` to `~/.codex/config.toml`:

   ```
   model_provider = "routectl"

   [model_providers.routectl]
   name = "routectl"
   base_url = "http://127.0.0.1:8787/v1"
   env_key = "ROUTECTL_LOCAL_KEY"
   wire_api = "responses"
   ```

   This block belongs in Codex's own config file, not in routectl's. `env_key` holds the name of an
   environment variable, not the key itself.

2. Set that variable to the placeholder key and start Codex:

   ```bash
   export ROUTECTL_LOCAL_KEY=routectl-local
   codex
   ```

The release run passes the same five settings to Codex on the command line, one `-c key=value` pair each,
instead of writing the file.

Codex reads provider settings only from the config file in your home folder. A `.codex/config.toml` inside a
project is ignored for these keys.

## opencode

Status: SHOULD WORK.

The opencode client is not part of the release run, and this page does not show an opencode config that was
not run. (The release run does use opencode Go as a provider, with other harnesses; that says nothing about the
opencode client.)
Add routectl as a custom provider in opencode's own config, using:

- the address `http://127.0.0.1:8787/v1` for an OpenAI-compatible provider, or `http://127.0.0.1:8787` when
  you override the address of opencode's Anthropic provider;
- any value that is not empty as the key.

The setting names are in [opencode's provider documentation](https://opencode.ai/docs/providers/).

## An SDK or another client

Status: SHOULD WORK.

One rule covers every client this page does not name: a tool that lets you set a base URL for the Anthropic
API or the OpenAI API SHOULD WORK. The setting is usually an environment variable, such as
`ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL`, or a base URL field in the tool's provider settings.

Any client that speaks one of the three API formats can use routectl. Give it the address from the table
above and a placeholder key. To see the exact request shape for a format, send one by hand.

OpenAI Chat Completions:

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"default","messages":[{"role":"user","content":"hello"}]}'
```

Anthropic Messages:

```bash
curl http://127.0.0.1:8787/v1/messages \
  -H 'content-type: application/json' \
  -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"default","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}'
```

OpenAI Responses:

```bash
curl http://127.0.0.1:8787/v1/responses \
  -H 'content-type: application/json' \
  -d '{"model":"default","input":"hello"}'
```

Each returns an answer in its own format, whichever provider served it.

## Check that requests go through routectl

Send one message from the harness, then look in either place:

- Open `http://127.0.0.1:8787/` in a browser. On the Traffic tab, the Requests figure of the model that
  answered goes up by one.
- Read the terminal where `routectl serve` runs. A request that worked ends with a log line that
  contains `request finished` and `http_status=200`. A line that contains `request refused` means that
  the request reached routectl, which refused it.

If neither shows the request, the harness is still talking to its vendor directly.

## What commonly goes wrong

**The harness gets a 404 with an empty body.** The address has the wrong shape for the API format. An
Anthropic-format client given an address that ends in `/v1` calls `/v1/v1/messages`. An OpenAI-format client
given the address without `/v1` calls `/chat/completions`. Use the address from the table above.

**The harness reports `alias` followed by a model name and `not configured`.** The full message is, for
example:

```
alias `claude-opus-4-8` not configured
```

Your config has no `default` alias, so routectl has nowhere to send a model name it does not know. Add one
that points at a model from your config:

```bash
routectl config set aliases.default <model-name>
```

`GET http://127.0.0.1:8787/v1/models` lists the model names routectl knows.

**The harness cannot connect.** routectl is not running, or it listens on another port. This command must
print `{"status":"ok", ...}`:

```bash
curl http://127.0.0.1:8787/health
```

**Claude Code still talks to Anthropic directly.** A value in `~/.claude/settings.json` wins over the same
variable exported in the terminal. Run `/status` and check the `Anthropic base URL` line. If the API key was
declined at the first prompt, Claude Code ignores it without asking again; turn it on under `/config` with
the `Use custom API key` option.

**Requests to your Anthropic provider fail with `upstream error (HTTP 401)`.** One cause: routectl was
started from a terminal where `ANTHROPIC_API_KEY` holds the placeholder, so the placeholder went to the
provider as the key. Start `routectl serve` from a terminal where the variable holds your real key.

**Every request fails with status 401 and `missing or invalid api key`.** Listener tokens are set, and the
harness sent a key that is not one of them. Give the harness a token as its key.

**A request fails with an error from the provider.** The harness reached routectl, and the provider refused
the request. See [Troubleshooting](TROUBLESHOOTING.md).
