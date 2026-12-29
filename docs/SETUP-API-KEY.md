# Set up a provider with an API key

This page adds a provider that you pay for with an API key, gives it a model name, and sends a request to
it. Use it when you hold a key from Anthropic, DeepSeek, OpenRouter or any service with an
OpenAI-compatible API. It starts from a working install with a config file; if you have neither, start with
[Getting started](GETTING-STARTED.md).

The examples add DeepSeek. For another service, change the name, the address and the variable.

## Before you start

- `routectl --version` prints a version.
- `routectl config check` ends with `ok.`

If there is no config file yet, `routectl config check` prints `error: the config file could not be read`.
Create a config that holds only the version line:

```bash
mkdir -p ~/.config/routectl
printf 'version = 5\n' > ~/.config/routectl/config.toml
```

## 1. Put the key where routectl can read it

routectl never stores a key in its config. The config holds a reference, and routectl reads the key when it
starts. The plainest reference is an environment variable:

```bash
export DEEPSEEK_API_KEY=<your-api-key>
```

The variable must be set in the terminal that runs `routectl provider add`, and again in the terminal that
runs `routectl serve`.

A key typed on a command line stays in your shell history. To avoid that, or to keep the key in a file, see
[Other places for the key](#other-places-for-the-key).

## 2. Add the provider

```bash
routectl provider add --name deepseek --format openai-chat \
  --base-url https://api.deepseek.com/v1 --api-key-env DEEPSEEK_API_KEY
```

routectl shows the entry it is about to write and asks you to confirm:

```
[providers.deepseek]
format     = "openai-chat"
base_url   = "https://api.deepseek.com/v1"
credential = "env://DEEPSEEK_API_KEY"
auth       = "bearer"

this edit changes egress-defining settings: providers.format, providers.base_url, providers.credential, providers.auth
```

After you confirm, it prints:

```
added provider `deepseek` (format = "openai-chat", auth = "bearer").
```

`--format` is the API format the service speaks: `openai-chat` for an OpenAI-compatible service,
`anthropic-messages` for the Anthropic API. With `anthropic-messages` you can leave out `--base-url`;
routectl uses `https://api.anthropic.com`. Add `--yes` to skip the confirmation, for example in a script.

## 3. Give it a model

A provider says how to reach a service. A model entry says which of the service's models to ask for, under
a name of your choosing. Open `~/.config/routectl/config.toml` and add:

```toml
[models.fast]
provider = "deepseek"
upstream = "deepseek-flash"
```

`fast` is the model name your harness asks for. `upstream` is the name the service itself uses.

Take the `upstream` value from the service's own model list and type it exactly as it is listed there. For
DeepSeek that list is [Models & Pricing](https://api-docs.deepseek.com/quick_start/pricing) (read
2026-12-08). A service changes its model ids over time, so treat an id on this page as an example and check
the list before you copy it. [Tested models](TESTED_MODELS.md) lists the ids the release run covered.

Check the file:

```bash
routectl config check
```

```
config check:
  providers: 2
  aliases:   1
  bind:      http://127.0.0.1:8787

ok.
```

The two counts depend on what your config already held. `config check` reads the file and contacts nobody.
Two more commands check the service itself. Run them in the terminal where the key variable is set. Neither
needs a running routectl. Each prints a few log lines with a timestamp before its result.

```bash
routectl provider probe deepseek
```

```
PASS deepseek: reachable
```

`provider probe` asks the service for its model list with your key and reports whether the service
answered. It sends no request to a model, and it does not print the list.

```bash
routectl test fast
```

```
[provider: deepseek, model: fast]
<the answer>

[tokens: prompt <n> + completion <n> = total <n>]
```

`test` sends one short request to the model and prints the answer and a token count. The line in brackets
names the provider entry that answered; here it must be `deepseek`. It is a real request, billed like any
other.

## 4. Send a request

Start routectl in a terminal where the key variable is set:

```bash
routectl serve
```

If routectl was already running, stop it and start it again from that terminal. A running routectl picks up
edits to the config file by itself, but it cannot see a variable you exported after it started.

From another terminal, ask for the model by name:

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"fast","messages":[{"role":"user","content":"hello"}]}'
```

The reply is a chat completion whose `model` field is `fast`.

To make this model the one that answers any model name routectl does not know, point the `default` alias at
it:

```bash
routectl config set aliases.default fast
```

```
updated `aliases.default`.
```

A running routectl applies this change to the next request. No restart is needed.

## A whole config, for reference

This is a complete config with two key-backed providers. It holds the `deepseek` provider, the `fast` model
(with `reasoning_dialect = "deepseek"` added) and the `default` alias from the steps above, plus an Anthropic
provider, a second model and a fallback alias that the steps do not add. It loads as it stands once both
variables are set. It belongs in `~/.config/routectl/config.toml`.

```toml
version = 5

[providers.anthropic-api-key]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "env://ANTHROPIC_API_KEY"
auth       = "x-api-key"

[providers.deepseek]
format     = "openai-chat"
base_url   = "https://api.deepseek.com/v1"
credential = "env://DEEPSEEK_API_KEY"
auth       = "bearer"

[models.heavy]
provider = "anthropic-api-key"
upstream = "claude-opus-5-5"

[models.fast]
provider          = "deepseek"
upstream          = "deepseek-flash"
reasoning_dialect = "deepseek"

[aliases]
big     = ["heavy", "fast"]
default = "fast"
```

- `version` is required. routectl refuses a config without it.
- `auth` says how the key is sent: `x-api-key` for the Anthropic API, `bearer` for OpenAI-compatible
  services.
- An alias with a list is a fallback chain: `big` tries `heavy` first and `fast` if that fails.
- `reasoning_dialect` tells routectl how a model on an OpenAI-compatible service reports its reasoning. Leave
  it out unless the service needs it: reasoning sent as `reasoning_content` or `reasoning` is shown without it.
  See "Which OpenAI-format models drop sampling settings" and "Reasoning on the default dialect" in the
  [configuration reference](CONFIGURATION.md).

## Other places for the key

`--api-key-env` is one of four ways to hand routectl a key. Use only one of them per provider.

| Flag | What routectl writes | Where the key lives |
|---|---|---|
| `--api-key-env VAR` | `credential = "env://VAR"` | The environment of the routectl process |
| `--api-key-stdin` | `credential = "file://..."` | A file routectl creates under `~/.config/routectl/secrets/`, readable only by you |
| `--secret-ref file:///abs/path` | `credential = "file:///abs/path"` | A file you keep; it must be readable only by you (`chmod 600`) |
| none of these, in a terminal | `credential = "file://..."` | The same kind of file as `--api-key-stdin` |

With no key flag, `routectl provider add` asks for the key and does not show it as you type:

```
API key for provider `deepseek`:
```

The key then goes into no command line and no shell history.

If you are adding a provider at the vendor's own address and that vendor's standard variable is set, routectl
first offers to use the variable instead of asking. The variables are `ANTHROPIC_API_KEY` for
`https://api.anthropic.com`, `OPENAI_API_KEY` for `https://api.openai.com`, and `GEMINI_API_KEY` for the
built-in Gemini address. For any other address, such as `https://api.deepseek.com`, routectl makes no offer and
asks for the key.

To store a key in a file without typing it on the command line, pipe it in:

```bash
printf '%s\n' "$DEEPSEEK_API_KEY" | routectl provider add --name deepseek --format openai-chat \
  --base-url https://api.deepseek.com/v1 --api-key-stdin --overwrite --yes
```

```
added provider `deepseek` (format = "openai-chat", auth = "bearer").
```

`--overwrite` replaces the `deepseek` entry from step 2. Leave it out when the name is new.

A key in a file keeps working when routectl runs as a background service, which does not see the variables
of your terminal. See [Run routectl in the background](RUN-IN-BACKGROUND.md).

## What commonly goes wrong

**`error: auth: environment variable `DEEPSEEK_API_KEY` is not set`** from `provider add`. The variable is
not set in this terminal. Export it and run the command again.

**`error: config: cannot read config ... No such file or directory`** from `provider add`. There is no
config file yet. Create one as under [Before you start](#before-you-start).

**`FAIL deepseek: provider rejected the probe credential`** from `routectl provider probe`. The service
answered and refused the key. Check the key that the variable holds.

**`FAIL deepseek: provider could not be built for probing`** from `routectl provider probe`. routectl could
not read the key. The variable is not set in this terminal.

**`WARN deepseek: endpoint answered HTTP 404; reachability not confirmed`** from `routectl provider probe`.
The service answered, but not at the address where routectl asks for the model list, which is
`<base_url>/models` for an OpenAI-compatible service. Either the service has no model list, or the
`base_url` of the entry is wrong. Run `routectl test fast` to see which.

**`aborted; nothing written.`** You declined the confirmation, or the command ran where it could not ask,
such as a script. Run it again and confirm, or pass `--yes`.

**`provider `deepseek` already exists with different settings; pass `--overwrite` to overwrite it`**. An
entry with that name exists. Pick another name, or add `--overwrite` to replace it.

**`routectl serve` exits at once** with a message like this:

```
error: config: 1 model(s) failed to build AND are referenced by routes:
  - fast: auth: env var DEEPSEEK_API_KEY not set
affected routes:
  alias `default` -> model `fast`
```

The key variable is not set in the terminal that runs `routectl serve`. `routectl config check` only warns
about this (`cannot resolve secret-ref`); `serve` refuses to start, because a route depends on that model.

**`config rejected ... missing field `provider``** (or `upstream`) from `routectl config set models...`. A
model entry needs both `provider` and `upstream`, and `config set` writes one value at a time. Add the entry
to the file as in step 3.

**`literal: secret refs are not accepted`**. routectl refuses a key written into the config or passed on the
command line. Use one of the ways above.

**The request fails with an error from the provider.** routectl reached the service and the service refused
the request, for example because the key is wrong. See [Troubleshooting](TROUBLESHOOTING.md).
