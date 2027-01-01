# Set up a subscription account

This page signs routectl in to one subscription account, a Claude or ChatGPT plan you already pay for, and
sends a request through it. Use it when you have a subscription and no API key. To use several accounts
together, finish this page first and then read [Pool several accounts](SETUP-POOL.md).

A subscription login is for your own use on your own machine. Whether a provider permits using a
subscription through a tool like routectl is set by that provider's terms. Read
[Responsible use](../README.md#responsible-use) before you start.

The examples use a Claude subscription. [A ChatGPT subscription](#a-chatgpt-subscription) lists what
differs.

## Which subscriptions

| `routectl login` name | Subscription | Status |
|---|---|---|
| `anthropic` | Claude | Covered on this page |
| `codex` | ChatGPT | Covered on this page |
| `xai` | xAI (Grok) | Under development, not ready to use |
| `antigravity` | Gemini | Under development, not ready to use |

## Before you start

- `routectl --version` prints a version.
- A config file exists: `routectl config check` ends with `ok.`

If there is no config file yet, create one that holds only the version line:

```bash
mkdir -p ~/.config/routectl
printf 'version = 5\n' > ~/.config/routectl/config.toml
```

That is the default place. If you set `ROUTECTL_CONFIG`, create the file that variable names instead. If you
set `XDG_CONFIG_HOME`, create `$XDG_CONFIG_HOME/routectl/config.toml`.

## 1. Sign in

```bash
routectl login anthropic
```

routectl opens the provider's sign-in page in your browser:

```
Opening browser for Anthropic (claude.ai) login...
If the browser does not open, paste this URL manually:
```

Approve the request in the browser. Back in the terminal, routectl confirms:

```
Logged in to Anthropic (claude.ai) as <your-email> (provider id: anthropic). Token expires in <n> seconds.
```

The login is stored in `~/.config/routectl/credentials.json`, readable only by you. It never goes into the
config file.

On a machine with no browser, such as one you reach over SSH, add `--print-url`. routectl prints the address
to open in a browser on any machine, and then asks you to paste the value the success page shows:

```bash
routectl login anthropic --print-url
```

## 2. Accept the config change

A stored login does nothing until a provider entry uses it. routectl shows the entry it would add:

```
Credential stored. This config change would route to it:

[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"

[pools.anthropic]
members = ["anthropic-default"]
accepts_new_logins = true
```

It then lists the settings the change touches and asks `apply anyway? [y/N]`. Answer `y`:

```
config updated: [providers.anthropic-default] now serves this account.
```

- `oauth://anthropic` is a reference to the stored login, not the login itself.
- `[pools.anthropic]` is a pool with one account in it. A model routes to the pool, so a second account can
  join later without any other change.

## 3. Add a model

routectl then says what is still missing:

```
No model routes to this account yet, so nothing can be requested from it. Add a model entry naming it, with the upstream id taken from the provider's own model list:

[models.<nickname>]
provider = "anthropic"
upstream = "<upstream model id>"
```

Open `~/.config/routectl/config.toml` and add that entry, with a name and a model filled in:

```toml
[models.sonnet]
provider = "anthropic"
upstream = "claude-sonnet-5-6"
```

`sonnet` is the model name your harness asks for. `upstream` is the provider's own name for the model.

Take the `upstream` value from the provider's own model list and type it exactly as it is listed there. For
Claude that list is Anthropic's [Models overview](https://platform.claude.com/docs/en/models/overview), in
the rows named `Claude API ID` (read 2027-01-01). A provider changes its model ids over time, so treat an id
on this page as an example and check the list before you copy it. [Tested models](TESTED_MODELS.md) lists
the ids the release run covered.

To send every model name routectl does not know to this model, point the `default` alias at it:

```bash
routectl config set aliases.default sonnet
```

```
updated `aliases.default`.
```

Leave this step out if you already have a `default` alias you want to keep, and ask for `sonnet` by name.

## 4. Check it

See the stored account:

```bash
routectl whoami
```

```
seat: anthropic (default)
  email:       <your-email>
  account_id:  <id>
  scopes:      <scopes>
  expires_in:  <time left>
  obtained:    <date and time>
```

routectl calls a stored account a seat here and in the config. routectl renews the login by itself before
`expires_in` runs out.

Check the config:

```bash
routectl config check
```

The output names the pool and ends with `ok.`:

```
oauth seat pools:
  pool `anthropic` has 1 member (anthropic-default=default); seat_selection sticky-least-loaded (default); accepts new logins: yes

ok.
```

Check that routectl finds a stored login for the provider entry:

```bash
routectl provider probe
```

```
PASS anthropic-default: reachable
```

For a subscription account, `provider probe` reads the stored logins and sends nothing to the provider. So
`reachable` here means that the login this entry's account uses is stored, not that the provider accepted it.

To send one short request to the model without starting routectl or a harness:

```bash
routectl test sonnet
```

It prints the name of the provider entry that answered, the answer, and a token count. It is a real
request, so it uses your plan like any other request.

Start routectl, or leave it running if it already is. A running routectl picks up the new login and the
config change by itself.

```bash
routectl serve
```

From another terminal, send a request:

```bash
curl http://127.0.0.1:8787/v1/messages \
  -H 'content-type: application/json' \
  -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"sonnet","max_tokens":1024,"messages":[{"role":"user","content":"hello"}]}'
```

The reply is a message in the Anthropic format. To point your harness at routectl, see
[Connect a harness](CONNECT-A-HARNESS.md).

## A whole config, for reference

This is a complete config for one Claude subscription account. It loads as it stands; requests succeed once
the login from step 1 is stored.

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
upstream = "claude-sonnet-5-6"

[aliases]
default = "sonnet"
```

## A ChatGPT subscription

The steps are the same, with these differences:

- Sign in with `routectl login codex`. `--print-url` is not available for this provider; the sign-in needs a
  browser on the machine that runs routectl.
- routectl adds the entry `codex-default` and the pool `codex`.
- The model entry names that pool:

```toml
[models.gpt]
provider = "codex"
upstream = "gpt-6.2-sol"
```

- Take the `upstream` value from OpenAI's [Models](https://learn.chatgpt.com/docs/models) page for Codex
  (read 2027-01-01). OpenAI retires Codex models for ChatGPT sign-in several times a year, so treat the id
  above as an example and use one that page lists for your plan. It is the id the release run covered on a
  ChatGPT account; see [Tested models](TESTED_MODELS.md).

- Send the test request from step 4 with `"model":"gpt"`. routectl translates between the API formats, so
  the same request works.

## Sign out

```bash
routectl logout anthropic
```

```
Logged out of anthropic. Credentials removed from <path>/credentials.json.
```

This removes the stored login. The provider entry stays in the config, and requests to it fail until you
sign in again.

## What commonly goes wrong

**``no config file yet, so nothing was written; run `routectl init` to create one, then add the entry below.``**
after a sign-in. The login is stored, but there was no config file to change. Create the file as under
[Before you start](#before-you-start), then run `routectl login anthropic` again to be offered the change.

**`nothing written. Add it by hand when you are ready:`** You answered no at `apply anyway?`, or the command
ran where it could not ask. The login is stored. Add the printed entry to the config yourself, or run
`routectl login anthropic --yes` to sign in again and apply the change without the question.

**A request fails with status 503 and this message:**

```
no eligible target for this request (reason: credential_unusable); run `routectl doctor` to see why
```

No account in the pool has a usable login. `routectl doctor` says which:

```
FAIL anthropic-default: not logged in
     fix: run `routectl login anthropic` to re-authenticate this provider
```

Sign in again.

**A message that contains `expired or revoked`.** The provider refused to renew the login, for example
because you signed out of all devices on its site. Sign in again with `routectl login anthropic`.

**`the managed `oauth://anthropic` credential is accepted only with format = "anthropic-messages", auth =
"bearer" and base_url on https://api.anthropic.com`**. A subscription login is sent only to the provider it
belongs to. Leave `format`, `auth` and `base_url` of the entry as routectl wrote them.

**`codex login does not support --print-url`**. Run `routectl login codex` on a machine with a browser.

**The request fails with an error from the provider.** routectl reached the provider and the provider
refused the request, for example because the plan's usage limit is reached. See
[Troubleshooting](TROUBLESHOOTING.md).
